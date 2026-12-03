//! FLV/RTMP output muxing (§5.9, §5.10, §5.14).
//!
//! This module owns the output side of the encoded pipeline:
//!
//! * build the ingest URL from the server, stream key and `BANDWIDTH_TEST`;
//! * keep the two encoded mux queues and merge them by DTS;
//! * own the reconnect/backoff state machine and the write-stall deadline;
//! * never drop an encoded packet individually while a session is up, and
//!   discard the whole backlog only when reconnecting (§5.10).
//!
//! The actual libav `AVFormatContext`/`AVIOContext` calls live behind the
//! [`RtmpSession`] seam so this module contains no `unsafe` (CONTRACT §1).
//! The libav-backed implementation is provided by the FFI wiring and must
//! create a fresh context per connection, copy `AVCodecParameters` into the
//! FLV streams, and use the supplied [`WriteDeadline`] as its
//! `interrupt_callback` opaque payload.

use core::fmt;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::av::{EncodedPacket, StreamKind};
use super::queues::BlockingQueue;

/// Initial reconnect delay (§5.10).
pub const RECONNECT_INITIAL_MS: u64 = 1_000;
/// Reconnect delay cap (§5.10).
pub const RECONNECT_CAP_MS: u64 = 30_000;
/// A connection held this long resets the backoff (§5.10).
pub const RECONNECT_STABLE_MS: u64 = 30_000;
/// Default `RTMP_WRITE_STALL_MS` (§5.10, §7).
pub const DEFAULT_RTMP_WRITE_STALL_MS: u64 = 2_000;
/// Default encoded mux queue PTS span (§4.4).
pub const DEFAULT_MUX_QUEUE_MS: u64 = 1_000;
/// Default encoded mux queue byte bound (§4.4).
pub const DEFAULT_MUX_QUEUE_BYTES: usize = 4 * 1024 * 1024;

/// `BANDWIDTH_TEST` values accepted by the v1 shell (§5.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandwidthTest {
    Enabled,
    Disabled,
}

impl BandwidthTest {
    /// `?bandwidthtest=true` when enabled, otherwise an empty string.
    pub fn query_parameter(self) -> &'static str {
        match self {
            BandwidthTest::Enabled => "?bandwidthtest=true",
            BandwidthTest::Disabled => "",
        }
    }
}

/// Parse `BANDWIDTH_TEST` exactly like `core/transcode.sh:274-285` (§5.9).
///
/// Empty or absent is a startup error; membership is case-insensitive.
pub fn parse_bandwidth_test(raw: Option<&str>) -> Result<BandwidthTest, MuxError> {
    let value = raw.map(str::trim).filter(|value| !value.is_empty());
    let Some(value) = value else {
        return Err(MuxError::MissingBandwidthTest);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Ok(BandwidthTest::Enabled),
        "0" | "false" | "no" | "n" | "off" => Ok(BandwidthTest::Disabled),
        _ => Err(MuxError::InvalidBandwidthTest(value.to_owned())),
    }
}

/// The redacted ingest URL.  The stream key is never rendered by `Debug` or
/// `Display`; only [`IngestUrl::url`] exposes it to libav itself (§5.9).
#[derive(Clone, PartialEq, Eq)]
pub struct IngestUrl {
    server: String,
    stream_key: String,
    bandwidth: BandwidthTest,
}

impl IngestUrl {
    pub fn new(server: impl Into<String>, stream_key: impl Into<String>, bandwidth: BandwidthTest) -> Self {
        Self {
            server: server.into(),
            stream_key: stream_key.into(),
            bandwidth,
        }
    }

    /// Build from the environment values, validating `BANDWIDTH_TEST`.
    pub fn from_env(
        server: impl Into<String>,
        stream_key: impl Into<String>,
        bandwidth_test: Option<&str>,
    ) -> Result<Self, MuxError> {
        Ok(Self::new(
            server,
            stream_key,
            parse_bandwidth_test(bandwidth_test)?,
        ))
    }

    /// The URL handed to libavformat.  Never log this value unredacted.
    pub fn url(&self) -> String {
        format!(
            "rtmp://{}/app/{}{}",
            self.server,
            self.stream_key,
            self.bandwidth.query_parameter()
        )
    }

    /// Safe for logs and errors (§4, §9).
    pub fn redacted(&self) -> String {
        format!(
            "rtmp://{}/app/<redacted>{}",
            self.server,
            self.bandwidth.query_parameter()
        )
    }
}

impl fmt::Debug for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestUrl")
            .field("url", &self.redacted())
            .finish()
    }
}

impl fmt::Display for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// FLV/RTMP output options reproducing the v1 command line (§5.9).
///
/// v1 passed `-avioflags direct`, but ffmpeg's muxer opens the output with
/// `AVIO_FLAG_WRITE` only (`fftools/ffmpeg_mux_init.c:3429`); `avio_flags` is
/// applied on demux, not mux (`libavformat/demux.c:180`).  The option was a
/// no-op in v1.  Direct AVIO on the RTMP output breaks FLV's onMetaData size
/// back-patch (`libavformat/aviobuf.c` requires `!direct` for an in-buffer
/// seek), so it is deliberately not part of this profile (D112).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlvOptions {
    /// `-flvflags no_duration_filesize`.
    pub no_duration_filesize: bool,
    /// `-flush_packets 1` / `AVFMT_FLAG_FLUSH_PACKETS`.
    pub flush_packets: bool,
}

impl Default for FlvOptions {
    fn default() -> Self {
        Self {
            no_duration_filesize: true,
            flush_packets: true,
        }
    }
}

/// Runtime tuning for the mux/reconnect loop.
#[derive(Clone, Copy, Debug)]
pub struct MuxConfig {
    pub flv: FlvOptions,
    pub write_stall: Duration,
    pub stable_after: Duration,
    pub queue_ms: u64,
    pub queue_bytes: usize,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            flv: FlvOptions::default(),
            write_stall: Duration::from_millis(DEFAULT_RTMP_WRITE_STALL_MS),
            stable_after: Duration::from_millis(RECONNECT_STABLE_MS),
            queue_ms: DEFAULT_MUX_QUEUE_MS,
            queue_bytes: DEFAULT_MUX_QUEUE_BYTES,
        }
    }
}

/// Output-side failures.  Variants never carry the unredacted URL or key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MuxError {
    MissingBandwidthTest,
    InvalidBandwidthTest(String),
    Connect(String),
    Header(String),
    Write(String),
    Trailer(String),
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MuxError::MissingBandwidthTest => {
                f.write_str("BANDWIDTH_TEST is required (use true/false)")
            }
            MuxError::InvalidBandwidthTest(value) => {
                write!(f, "Invalid BANDWIDTH_TEST: '{}' (use true/false)", value)
            }
            MuxError::Connect(detail) => write!(f, "RTMP connect failed: {detail}"),
            MuxError::Header(detail) => write!(f, "FLV header failed: {detail}"),
            MuxError::Write(detail) => write!(f, "RTMP write failed: {detail}"),
            MuxError::Trailer(detail) => write!(f, "FLV trailer failed: {detail}"),
        }
    }
}

impl std::error::Error for MuxError {}

/// A lock-free deadline shared with libav's interrupt callback.
///
/// Before each `av_interleaved_write_frame` the writer arms the deadline; the
/// callback calls [`WriteDeadline::interrupt`], which returns 1 once the clock
/// passes the deadline and latches `aborted` (§5.10).
pub struct WriteDeadline {
    deadline_us: AtomicI64,
    aborted: AtomicBool,
}

const DISARMED: i64 = i64::MAX;

impl WriteDeadline {
    pub fn new() -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED),
            aborted: AtomicBool::new(false),
        }
    }

    /// Arm the deadline `stall` from now.
    pub fn arm(&self, stall: Duration) {
        self.aborted.store(false, Ordering::Release);
        let deadline = now_us().saturating_add(duration_us(stall));
        self.deadline_us.store(deadline, Ordering::Release);
    }

    /// `true` while a write deadline is armed (inspection for EF5 tests).
    pub fn is_armed(&self) -> bool {
        self.deadline_us.load(Ordering::Acquire) != DISARMED
    }

    /// Disarm and clear any abort latch after a successful write.
    pub fn disarm(&self) {
        self.deadline_us.store(DISARMED, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    /// `true` when an armed deadline has passed.  Latches `aborted`.
    pub fn expired(&self) -> bool {
        let deadline = self.deadline_us.load(Ordering::Acquire);
        if deadline == DISARMED || now_us() <= deadline {
            return false;
        }
        self.aborted.store(true, Ordering::Release);
        true
    }

    /// libav interrupt callback body: 1 means abort, 0 continue.
    pub fn interrupt(&self) -> i32 {
        if self.expired() {
            1
        } else {
            0
        }
    }

    pub fn aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }
}

impl Default for WriteDeadline {
    fn default() -> Self {
        Self::new()
    }
}

/// Jittered exponential reconnect backoff (§5.10).
#[derive(Clone, Copy, Debug)]
pub struct ReconnectBackoff {
    next_ms: u64,
    cap_ms: u64,
}

impl ReconnectBackoff {
    pub fn new() -> Self {
        Self {
            next_ms: RECONNECT_INITIAL_MS,
            cap_ms: RECONNECT_CAP_MS,
        }
    }

    /// Return this attempt's delay and advance to the next doubling step.
    /// `jitter` is a unit value in `[0.0, 1.0]`; the applied factor is
    /// `0.5 + 0.5 * jitter`, i.e. `[0.5, 1.0]` (§5.10).
    pub fn next_delay(&mut self, jitter: f64) -> Duration {
        let base = self.next_ms;
        self.next_ms = self.next_ms.saturating_mul(2).min(self.cap_ms);
        let factor = 0.5 + 0.5 * jitter.clamp(0.0, 1.0);
        let micros = (base as f64 * factor * 1_000.0).round() as u64;
        Duration::from_micros(micros)
    }

    /// Reset after a connection has stayed up long enough (§5.10).
    pub fn reset(&mut self) {
        self.next_ms = RECONNECT_INITIAL_MS;
    }

    pub fn next_ms(&self) -> u64 {
        self.next_ms
    }
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Source of the unit jitter.  Production wiring supplies `fastrand`; tests
/// can inject a deterministic sequence.
pub trait JitterSource {
    fn unit(&mut self) -> f64;
}

/// Deterministic xorshift jitter, used when no entropy source is wired.
pub struct DeterministicJitter {
    state: u64,
}

impl DeterministicJitter {
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed },
        }
    }
}

impl JitterSource for DeterministicJitter {
    fn unit(&mut self) -> f64 {
        // xorshift64*: enough to decorrelate retries; not used for security.
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        let value = x.wrapping_mul(0x2545_f491_4f6c_dd1d);
        (value >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The two encoded mux queues plus the wake-up signal the writer waits on.
///
/// Encoders hold a clone of this handle and call [`MuxQueues::push`].  While
/// no RTMP session is active the packet is dropped immediately instead of
/// accumulating (§5.10); the video and audio queues stay independent so a
/// stalled video producer cannot block audio (§5.14).
#[derive(Clone)]
pub struct MuxQueues {
    inner: Arc<MuxInner>,
}

struct MuxInner {
    video: BlockingQueue<EncodedPacket>,
    audio: BlockingQueue<EncodedPacket>,
    pending_video: Mutex<Option<EncodedPacket>>,
    pending_audio: Mutex<Option<EncodedPacket>>,
    signal: Signal,
    connected: AtomicBool,
    closed: AtomicBool,
    force_idr: AtomicBool,
    video_dropped: AtomicU64,
    audio_dropped: AtomicU64,
}

impl MuxQueues {
    pub fn new(queue_ms: u64, queue_bytes: usize) -> Self {
        Self {
            inner: Arc::new(MuxInner {
                video: BlockingQueue::new(queue_ms, queue_bytes),
                audio: BlockingQueue::new(queue_ms, queue_bytes),
                pending_video: Mutex::new(None),
                pending_audio: Mutex::new(None),
                signal: Signal::new(),
                connected: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                force_idr: AtomicBool::new(true),
                video_dropped: AtomicU64::new(0),
                audio_dropped: AtomicU64::new(0),
            }),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.inner.connected.load(Ordering::Acquire)
    }

    pub fn reconnect_discarded(&self) -> (u64, u64) {
        (
            self.inner.video_dropped.load(Ordering::Relaxed),
            self.inner.audio_dropped.load(Ordering::Relaxed),
        )
    }

    /// The encoder consumes a pending IDR request (start, switch, reconnect).
    pub fn take_force_idr(&self) -> bool {
        self.inner.force_idr.swap(false, Ordering::AcqRel)
    }

    pub fn request_force_idr(&self) {
        self.inner.force_idr.store(true, Ordering::Release);
    }

    /// Enqueue one encoded packet.  Returns `false` when it was discarded
    /// because no session is connected (§5.10).
    pub fn push(&self, packet: EncodedPacket) -> bool {
        if self.inner.closed.load(Ordering::Acquire)
            || !self.inner.connected.load(Ordering::Acquire)
        {
            self.count_discard(packet.stream());
            return false;
        }
        let stream = packet.stream();
        let accepted = match stream {
            StreamKind::Video => self.inner.video.push(packet),
            StreamKind::Audio => self.inner.audio.push(packet),
        };
        self.inner.signal.notify();
        if !accepted {
            self.count_discard(stream);
        }
        accepted
    }

    /// Signal the writer that a session became active; also requests a fresh
    /// IDR because a reconnect always starts a new RTMP session (§5.10).
    pub fn set_connected(&self, connected: bool) {
        self.inner.connected.store(connected, Ordering::Release);
        if connected {
            self.inner.force_idr.store(true, Ordering::Release);
        }
        self.inner.signal.notify();
    }

    /// Stop accepting packets and wake every waiter.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.connected.store(false, Ordering::Release);
        self.inner.video.close();
        self.inner.audio.close();
        self.inner.signal.notify();
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Discard the whole encoded backlog, returning per-stream counts.  Called
    /// only on reconnect/stall; packets are never discarded individually while
    /// a session is up (§5.10, §5.14).
    pub fn drop_backlog(&self) -> (u64, u64) {
        let mut video = 0u64;
        let mut audio = 0u64;

        if take_pending(&self.inner.pending_video).is_some() {
            video += 1;
        }
        if take_pending(&self.inner.pending_audio).is_some() {
            audio += 1;
        }
        while self.inner.video.try_pop().is_some() {
            video += 1;
        }
        while self.inner.audio.try_pop().is_some() {
            audio += 1;
        }
        self.inner
            .video_dropped
            .fetch_add(video, Ordering::Relaxed);
        self.inner
            .audio_dropped
            .fetch_add(audio, Ordering::Relaxed);
        (video, audio)
    }

    /// Return the next packet by DTS order.  The writer calls this repeatedly.
    /// Returns `None` when the queues are empty and the writer should stop
    /// (closed, or `stop` set after producers have drained).
    pub fn next_packet(&self, stop: &AtomicBool) -> Option<EncodedPacket> {
        loop {
            let video = self.take_or_pop(StreamKind::Video);
            let audio = self.take_or_pop(StreamKind::Audio);
            match (video, audio) {
                (Some(video), Some(audio)) => {
                    if choose_stream(video.dts(), audio.dts()) == StreamKind::Video {
                        *lock(&self.inner.pending_audio) = Some(audio);
                        return Some(video);
                    } else {
                        *lock(&self.inner.pending_video) = Some(video);
                        return Some(audio);
                    }
                }
                (Some(video), None) => return Some(video),
                (None, Some(audio)) => return Some(audio),
                (None, None) => {
                    let drained = self.inner.video.is_empty() && self.inner.audio.is_empty();
                    if stop.load(Ordering::Acquire) || (self.is_closed() && drained) {
                        return None;
                    }
                    // A producer may have pushed between the poll and this
                    // wait; the pending flag is set before notify, so the wait
                    // returns immediately in that case.
                    self.inner.signal.wait(Duration::from_millis(100));
                }
            }
        }
    }

    fn take_or_pop(&self, stream: StreamKind) -> Option<EncodedPacket> {
        let pending = match stream {
            StreamKind::Video => &self.inner.pending_video,
            StreamKind::Audio => &self.inner.pending_audio,
        };
        if let Some(packet) = lock(pending).take() {
            return Some(packet);
        }
        match stream {
            StreamKind::Video => self.inner.video.try_pop(),
            StreamKind::Audio => self.inner.audio.try_pop(),
        }
    }

    fn count_discard(&self, stream: StreamKind) {
        match stream {
            StreamKind::Video => {
                self.inner.video_dropped.fetch_add(1, Ordering::Relaxed);
            }
            StreamKind::Audio => {
                self.inner.audio_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// DTS-merge rule: the smaller DTS wins; on an exact tie video is written
/// first so the stream order is deterministic.
pub fn choose_stream(video_dts: i64, audio_dts: i64) -> StreamKind {
    if video_dts <= audio_dts {
        StreamKind::Video
    } else {
        StreamKind::Audio
    }
}

fn take_pending<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    lock(slot).take()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Signal {
    pending: Mutex<bool>,
    condvar: Condvar,
}

impl Signal {
    fn new() -> Self {
        Self {
            pending: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn notify(&self) {
        *lock(&self.pending) = true;
        self.condvar.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let mut pending = lock(&self.pending);
        if !*pending {
            let (guard, _) = self
                .condvar
                .wait_timeout(pending, timeout)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending = guard;
        }
        *pending = false;
    }
}

/// The libav-backed connection abstraction.  A session owns one
/// `AVFormatContext`/`AVIOContext` and must drop it when returned.
pub trait RtmpSession {
    /// Write the FLV header and start the RTMP session.
    fn write_header(&mut self) -> Result<(), MuxError>;
    /// Write one packet (the backend sets `stream_index` and rescales
    /// timestamps to the stream time base).
    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError>;
    /// Write the FLV trailer/END on graceful stop only.
    fn write_trailer(&mut self) -> Result<(), MuxError>;
}

/// Creates a fresh session per connection (§5.10).
pub trait RtmpConnector {
    type Session: RtmpSession;

    fn connect(
        &mut self,
        url: &str,
        deadline: Arc<WriteDeadline>,
    ) -> Result<Self::Session, MuxError>;
}

/// Drives one RTMP session at a time: connect, drain by DTS, abort on stall,
/// drop the whole backlog and retry with jittered exponential backoff.
pub struct MuxWriter<C: RtmpConnector, J: JitterSource> {
    queues: MuxQueues,
    connector: C,
    jitter: J,
    url: IngestUrl,
    config: MuxConfig,
    backoff: ReconnectBackoff,
    deadline: Arc<WriteDeadline>,
}

impl<C: RtmpConnector, J: JitterSource> MuxWriter<C, J> {
    pub fn new(
        queues: MuxQueues,
        connector: C,
        jitter: J,
        url: IngestUrl,
        config: MuxConfig,
    ) -> Self {
        Self {
            queues,
            connector,
            jitter,
            url,
            config,
            backoff: ReconnectBackoff::new(),
            deadline: Arc::new(WriteDeadline::new()),
        }
    }

    pub fn deadline(&self) -> &Arc<WriteDeadline> {
        &self.deadline
    }

    pub fn queues(&self) -> &MuxQueues {
        &self.queues
    }

    /// Run until `stop` is set, then write the trailer on a live session.
    ///
    /// A write error or an expired stall deadline drops the session and the
    /// whole encoded backlog, forces an IDR, and retries forever while egress
    /// is still desired (§5.10).
    pub fn run(&mut self, stop: &AtomicBool) -> Result<(), MuxError> {
        let mut session: Option<C::Session> = None;
        let mut connected_at_ms: u64 = 0;

        loop {
            // A stop with no live session has nothing to drain or trailer.
            if stop.load(Ordering::Acquire) && session.is_none() {
                return Ok(());
            }

            if session.is_none() {
                match self.connector.connect(&self.url.url(), self.deadline.clone()) {
                    Ok(mut connected) => {
                        // D7/EF5: the FLV header is a network write on the
                        // freshly connected socket, so it runs under the same
                        // RTMP_WRITE_STALL_MS deadline as steady-state packets.
                        self.deadline.arm(self.config.write_stall);
                        let header_result = connected.write_header();
                        self.deadline.disarm();
                        if let Err(_error) = header_result {
                            // A header failure is a failed session: drop it,
                            // force a fresh IDR, and reconnect with backoff.
                            self.queues.set_connected(false);
                            self.queues.drop_backlog();
                            self.queues.request_force_idr();
                            let delay = self.backoff.next_delay(self.jitter.unit());
                            if interruptible_sleep(delay, stop) {
                                return Ok(());
                            }
                            continue;
                        }
                        self.queues.set_connected(true);
                        self.backoff.reset();
                        connected_at_ms = now_ms();
                        session = Some(connected);
                    }
                    Err(_error) => {
                        self.queues.set_connected(false);
                        let delay = self.backoff.next_delay(self.jitter.unit());
                        if interruptible_sleep(delay, stop) {
                            return Ok(());
                        }
                        continue;
                    }
                }
            }

            let Some(mut packet) = self.queues.next_packet(stop) else {
                if let Some(mut live) = session.take() {
                    // D7/EF5: bound the trailer write by the same deadline.
                    // A trailer failure during stop is non-fatal: the stream is
                    // ending anyway, and the session is already torn down.
                    self.deadline.arm(self.config.write_stall);
                    let trailer_result = live.write_trailer();
                    self.deadline.disarm();
                    self.queues.set_connected(false);
                    if trailer_result.is_err() {
                        log::warn!(
                            target: "mux-rtmp",
                            "RTMP trailer write failed during stop; continuing shutdown"
                        );
                    }
                }
                return Ok(());
            };

            self.deadline.arm(self.config.write_stall);
            let write_result = session
                .as_mut()
                .expect("session established above")
                .write_packet(&mut packet);

            match write_result {
                Ok(()) => {
                    self.deadline.disarm();
                    if now_ms().saturating_sub(connected_at_ms) >= duration_ms(self.config.stable_after)
                    {
                        self.backoff.reset();
                    }
                }
                Err(_error) => {
                    // A partially written FLV tag is never retried; drop the
                    // whole session and backlog, request an IDR, and reconnect.
                    self.deadline.disarm();
                    session = None;
                    self.queues.set_connected(false);
                    self.queues.drop_backlog();
                    self.queues.request_force_idr();
                    let delay = self.backoff.next_delay(self.jitter.unit());
                    if interruptible_sleep(delay, stop) {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// Sleep in bounded slices so a stop request interrupts a backoff wait
/// immediately (§5.10).  Returns `true` when stopped.
pub fn interruptible_sleep(duration: Duration, stop: &AtomicBool) -> bool {
    const SLICE: Duration = Duration::from_millis(50);
    let mut remaining = duration;
    while !remaining.is_zero() {
        if stop.load(Ordering::Acquire) {
            return true;
        }
        let step = remaining.min(SLICE);
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    stop.load(Ordering::Acquire)
}

fn now_us() -> i64 {
    monotonic_origin()
        .elapsed()
        .as_micros()
        .min(i64::MAX as u128) as i64
}

fn now_ms() -> u64 {
    monotonic_origin()
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Process-local monotonic origin.  Deadline arithmetic must not use the wall
/// clock: an NTP step would otherwise extend or shorten a bounded wait (D72).
fn monotonic_origin() -> &'static Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now)
}

fn duration_us(duration: Duration) -> i64 {
    duration.as_micros().min(i64::MAX as u128) as i64
}

fn duration_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn write_deadline_uses_a_monotonic_clock() {
        // D72: the deadline is computed from a monotonic origin; arming then
        // waiting past it must expire, and disarming must clear the latch.
        let deadline = WriteDeadline::new();
        assert!(!deadline.is_armed());
        deadline.arm(Duration::from_millis(50));
        assert!(deadline.is_armed());
        assert!(!deadline.expired());
        std::thread::sleep(Duration::from_millis(120));
        assert!(deadline.expired());
        assert_eq!(deadline.interrupt(), 1);
        assert!(deadline.aborted());
        deadline.disarm();
        assert!(!deadline.is_armed());
        assert_eq!(deadline.interrupt(), 0);
    }

    #[test]
    fn zero_stall_never_arms_a_wait_beyond_the_interval() {
        let deadline = WriteDeadline::new();
        deadline.arm(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        assert!(deadline.expired());
        deadline.disarm();
    }
}
