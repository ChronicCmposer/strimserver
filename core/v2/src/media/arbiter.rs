//! Live/offline source arbitration (§5.12).
//!
//! The arbiter is the single owner of the active-source decision.  It never
//! touches a libav context: every source switch is published as a
//! [`PipelineCommand`] to the *owning* filter and encoder threads, which is the
//! only place graph/encoder state is reset (§5.12 rule 7).
//!
//! Offline frames are kept in a pair of one-slot hot caches.  The offline
//! decoder overwrites the slot continuously while egress is running, so when a
//! live publisher is lost the next frame is already decoded and the switch to
//! BRB does not wait for a seek (§5.11, §5.12 rule 5).
//!
//! Frame tagging: every produced frame carries the arbiter generation that was
//! current when it was decoded.  [`Arbiter::admit_video`] /
//! [`Arbiter::admit_audio`] discard a frame carrying an older generation, so a
//! frame queued before a switch can never leak into the new epoch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::av::{AudioFrame, SourceId, VideoFrame};

/// How long a live publisher may take to deliver its first decodable IDR
/// before egress continues with offline content (§5.12 rule 1).
pub const LIVE_JOIN_TIMEOUT_MS: u64 = 2_000;

/// The source currently feeding the filter/encoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveSource {
    Offline,
    Live { generation: u64 },
}

/// State of an in-progress attempt to join a live publisher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveJoin {
    NotJoining,
    Waiting { deadline: Instant },
    Failed,
}

/// Commands the arbiter sends to the filter and encoder threads (§5.12).
///
/// The arbiter only enqueues these; the owning thread performs the flush and
/// graph/encoder rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineCommand {
    /// Source switch / discontinuity.  `epoch` is the new generation;
    /// `force_idr` marks the next input frame for the encoder.
    Reset { epoch: u64, force_idr: bool },
    /// Shutdown/drain.  Idempotent on the receiving thread.
    Eos,
}

/// The command channel endpoints owned by the arbiter.
///
/// Implemented by the real crossbeam senders and by test recorders.
pub trait PipelineSink {
    /// Enqueue one command. A disconnected sink returns the command back so
    /// the caller can account for the lost `Reset`/`Eos` instead of silently
    /// dropping it (D9).
    fn send(&self, command: PipelineCommand) -> Result<(), PipelineCommand>;
}

impl PipelineSink for crossbeam_channel::Sender<PipelineCommand> {
    fn send(&self, command: PipelineCommand) -> Result<(), PipelineCommand> {
        crossbeam_channel::Sender::send(self, command).map_err(|error| error.into_inner())
    }
}

/// A single-slot cache.  Storing overwrites (and drops) the previous value,
/// which is exactly the "hot slot, capacity 1" contract.
pub struct HotSlot<T> {
    value: Mutex<Option<T>>,
}

impl<T> HotSlot<T> {
    pub fn new() -> Self {
        Self {
            value: Mutex::new(None),
        }
    }

    pub fn store(&self, value: T) {
        // Recover from a poisoned lock: the only mutation is replacing an
        // Option, which cannot leave a torn value.
        *lock(&self.value) = Some(value);
    }

    pub fn take(&self) -> Option<T> {
        lock(&self.value).take()
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.value).is_none()
    }

    pub fn clear(&self) {
        // Dropping the cached frame here releases its AVFrame exactly once.
        *lock(&self.value) = None;
    }
}

impl<T> Default for HotSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The offline decoder's latest decoded video and audio frames (§5.11).
pub struct OfflineSlots {
    video: HotSlot<VideoFrame>,
    audio: HotSlot<AudioFrame>,
}

impl OfflineSlots {
    pub fn new() -> Self {
        Self {
            video: HotSlot::new(),
            audio: HotSlot::new(),
        }
    }

    pub fn publish_video(&self, frame: VideoFrame) {
        self.video.store(frame);
    }

    pub fn publish_audio(&self, frame: AudioFrame) {
        self.audio.store(frame);
    }

    pub fn take_video(&self) -> Option<VideoFrame> {
        self.video.take()
    }

    pub fn take_audio(&self) -> Option<AudioFrame> {
        self.audio.take()
    }

    pub fn video_available(&self) -> bool {
        !self.video.is_empty()
    }

    pub fn audio_available(&self) -> bool {
        !self.audio.is_empty()
    }

    pub fn clear(&self) {
        self.video.clear();
        self.audio.clear();
    }
}

impl Default for OfflineSlots {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure arbiter state, mirroring design §5.12.
#[derive(Clone, Copy, Debug)]
pub struct ArbiterState {
    pub active: ActiveSource,
    pub generation: u64,
    pub live_join: LiveJoin,
    pub last_live_key_pts_us: Option<i64>,
    pub have_live_keyframe: bool,
}

/// The arbiter plus its command sinks.
///
/// A concrete implementation is constructed with the filter and encoder
/// senders; the state machine itself has no I/O.
pub struct Arbiter<F: PipelineSink, E: PipelineSink> {
    state: ArbiterState,
    slots: Arc<OfflineSlots>,
    clock: GenerationClock,
    filter: F,
    encode: E,
    eos_sent: bool,
    delivery_failures: u64,
}

impl<F: PipelineSink, E: PipelineSink> Arbiter<F, E> {
    pub fn new(filter: F, encode: E, slots: Arc<OfflineSlots>) -> Self {
        Self {
            state: ArbiterState {
                active: ActiveSource::Offline,
                generation: 0,
                live_join: LiveJoin::NotJoining,
                last_live_key_pts_us: None,
                have_live_keyframe: false,
            },
            slots,
            clock: GenerationClock::new(),
            filter,
            encode,
            eos_sent: false,
            delivery_failures: 0,
        }
    }

    /// The generation clock shared with the decoders.  Every switch/bump is
    /// published here so newly produced frames carry the current epoch.
    pub fn clock(&self) -> GenerationClock {
        self.clock.clone()
    }

    pub fn state(&self) -> ArbiterState {
        self.state
    }

    pub fn active(&self) -> ActiveSource {
        self.state.active
    }

    pub fn generation(&self) -> u64 {
        self.state.generation
    }

    pub fn live_join(&self) -> LiveJoin {
        self.state.live_join
    }

    pub fn have_live_keyframe(&self) -> bool {
        self.state.have_live_keyframe
    }

    pub fn last_live_key_pts_us(&self) -> Option<i64> {
        self.state.last_live_key_pts_us
    }

    pub fn slots(&self) -> &Arc<OfflineSlots> {
        &self.slots
    }

    /// Number of `Reset`/`Eos` deliveries that failed because a sink was
    /// disconnected. Surfaced to the supervisor/metrics so a stale graph or a
    /// missing EOS is observable rather than silent (D9).
    pub fn delivery_failures(&self) -> u64 {
        self.delivery_failures
    }

    /// Egress start (§5.12 rule 1).  Offline is active immediately; when a
    /// validated publisher is already present we give it the join window while
    /// continuing to stream BRB.
    pub fn on_egress_start(&mut self, live_publisher_present: bool, now: Instant) {
        self.state.active = ActiveSource::Offline;
        self.state.have_live_keyframe = false;
        self.state.last_live_key_pts_us = None;
        if live_publisher_present {
            self.begin_join(now);
        } else {
            self.state.live_join = LiveJoin::NotJoining;
        }
    }

    /// A validated live publisher appeared while offline is active
    /// (§5.12 rule 2).  A publisher already live is handled as a replacement.
    pub fn on_live_publisher(&mut self, now: Instant) {
        if matches!(self.state.active, ActiveSource::Live { .. }) {
            self.on_live_replaced(now);
            return;
        }
        self.begin_join(now);
    }

    /// A decodable live frame arrived.  Only a keyframe may complete the join,
    /// and a non-key frame while offline is discarded.
    ///
    /// Returns `true` when the frame is accepted for the live epoch.
    pub fn on_live_video(&mut self, pts_us: i64, is_keyframe: bool, now: Instant) -> bool {
        if !is_keyframe {
            return matches!(self.state.active, ActiveSource::Live { .. });
        }

        self.state.have_live_keyframe = true;
        self.state.last_live_key_pts_us = Some(pts_us);

        if matches!(self.state.active, ActiveSource::Live { .. }) {
            return true;
        }

        // An IDR before or after the join deadline switches immediately; the
        // join timeout only decides whether we stop *waiting* (§5.12 rules 1/2).
        self.switch_to_live(now);
        true
    }

    /// Periodic tick: expire the join window.  Egress keeps streaming offline
    /// and a later IDR still switches immediately.
    pub fn tick(&mut self, now: Instant) {
        if let LiveJoin::Waiting { deadline } = self.state.live_join {
            if now >= deadline {
                self.state.live_join = LiveJoin::Failed;
            }
        }
    }

    /// Live publisher lost: switch to offline immediately and keep the output
    /// epoch monotonic by re-anchoring through a `Reset` (§5.12 rule 3).
    pub fn on_live_lost(&mut self, _now: Instant) {
        let was_live = matches!(self.state.active, ActiveSource::Live { .. });
        let was_joining = self.state.live_join != LiveJoin::NotJoining;
        self.state.active = ActiveSource::Offline;
        self.state.live_join = LiveJoin::NotJoining;
        self.state.have_live_keyframe = false;
        self.state.last_live_key_pts_us = None;
        if was_live || was_joining {
            self.bump_generation_and_reset();
        }
    }

    /// Live publisher replaced (override / new stream on the same socket):
    /// a discontinuity with a new epoch, then re-run the join rule
    /// (§5.12 rules 4/7).
    pub fn on_live_replaced(&mut self, now: Instant) {
        self.state.active = ActiveSource::Offline;
        self.state.have_live_keyframe = false;
        self.state.last_live_key_pts_us = None;
        self.bump_generation_and_reset();
        self.begin_join(now);
    }

    /// PTS discontinuity inside the active source: flush and start a new
    /// epoch (§5.13).  Decoder/filter/encoder flushing happens in the owning
    /// threads after they receive the `Reset`.
    pub fn on_discontinuity(&mut self, _now: Instant) {
        self.bump_generation_and_reset();
        if let ActiveSource::Live { .. } = self.state.active {
            self.state.active = ActiveSource::Live {
                generation: self.state.generation,
            };
        }
    }

    /// Returns `true` if `pts_us` jumps more than `backward_ms` backwards or
    /// `forward_ms` forwards from the last live keyframe.  The caller forwards
    /// a positive verdict to [`Arbiter::on_discontinuity`].
    pub fn live_pts_jump(&self, pts_us: i64, backward_ms: u64, forward_ms: u64) -> bool {
        let Some(previous) = self.state.last_live_key_pts_us else {
            return false;
        };
        let delta = pts_us.saturating_sub(previous);
        delta < -(backward_ms as i64) * 1_000 || delta > (forward_ms as i64) * 1_000
    }

    /// Admit a decoded video frame only if it belongs to the active source and
    /// current generation (§5.12 rule 6).
    pub fn admit_video(&self, frame: VideoFrame) -> Option<VideoFrame> {
        if self.admits(frame.source(), frame.generation()) {
            Some(frame)
        } else {
            None
        }
    }

    /// Audio counterpart of [`Arbiter::admit_video`].
    pub fn admit_audio(&self, frame: AudioFrame) -> Option<AudioFrame> {
        if self.admits(frame.source(), frame.generation()) {
            Some(frame)
        } else {
            None
        }
    }

    fn admits(&self, source: SourceId, generation: u64) -> bool {
        match self.state.active {
            ActiveSource::Offline => {
                source == SourceId::Offline && generation == self.state.generation
            }
            ActiveSource::Live { generation: live } => {
                source == SourceId::Live && generation == live
            }
        }
    }

    /// Shutdown: deliver exactly one `Eos` to each owning thread (§4.7).
    pub fn on_eos(&mut self) {
        if self.eos_sent {
            return;
        }
        self.eos_sent = true;
        self.send_both(PipelineCommand::Eos);
    }

    fn begin_join(&mut self, now: Instant) {
        self.state.live_join = LiveJoin::Waiting {
            deadline: now + Duration::from_millis(LIVE_JOIN_TIMEOUT_MS),
        };
        self.state.have_live_keyframe = false;
        self.state.last_live_key_pts_us = None;
    }

    fn switch_to_live(&mut self, _now: Instant) {
        self.state.generation = self.clock.bump();
        self.state.active = ActiveSource::Live {
            generation: self.state.generation,
        };
        self.state.live_join = LiveJoin::NotJoining;
        self.broadcast_reset();
    }

    fn bump_generation_and_reset(&mut self) {
        self.state.generation = self.clock.bump();
        self.broadcast_reset();
    }

    fn broadcast_reset(&mut self) {
        let command = PipelineCommand::Reset {
            epoch: self.state.generation,
            force_idr: true,
        };
        self.send_both(command);
    }

    /// Deliver to both owning threads and count a partial/total failure once.
    fn send_both(&mut self, command: PipelineCommand) {
        let filter_ok = self.filter.send(command).is_ok();
        let encode_ok = self.encode.send(command).is_ok();
        if !filter_ok || !encode_ok {
            self.delivery_failures = self.delivery_failures.saturating_add(1);
        }
    }
}

/// Monotonic generation shared with the decoders so every produced frame is
/// tagged with the epoch current at decode time.
#[derive(Clone, Debug, Default)]
pub struct GenerationClock(Arc<AtomicU64>);

impl GenerationClock {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(0)))
    }

    pub fn load(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    pub fn store(&self, value: u64) {
        self.0.store(value, Ordering::Release);
    }

    pub fn bump(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel) + 1
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
