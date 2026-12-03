//! Real-time pacing for the offline fallback (D93).
//!
//! The offline clip is read, decoded, encoded and re-seeked in a tight loop.
//! Without a presentation-time throttle that loop runs as fast as the
//! encoder/mux allow (the canary delivered ~11.8 s of media in ~3.67 s).  v1
//! replayed the same asset in real time through mediamtx `alwaysAvailable`, so
//! v2 must pace the offline source to its output timeline.
//!
//! Pacing is deliberately expressed over the rebased 90 kHz **video** PTS that
//! is about to be submitted to the encoder, not over the file's own PTS.  The
//! rebaser clock is continuous across offline loops and source switches, so a
//! single anchor paces every loop at 1.0x real time.
//!
//! The clock is monotonic ([`std::time::Instant`]-backed) and the sleeper is
//! injected, so tests can drive a fake clock without touching the wall clock
//! (D72).  A wait is sliced and cancelled at every slice boundary (EF5).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Output time base (FLV/90 kHz).
pub const OUTPUT_TICKS_PER_SECOND: i64 = 90_000;

/// Initial burst allowance, matching ffmpeg's `-readrate_initial_burst`.
///
/// The first 0.5 s of media may be emitted as fast as the pipeline can produce
/// it.  From then on each frame is released no earlier than its presentation
/// time.  This lets the encoder reach steady state and avoids an artificial
/// stall at the very first frame.
pub const INITIAL_LEAD: Duration = Duration::from_millis(500);

/// Maximum uninterrupted sleep slice.  A shutdown request is noticed within
/// one slice; in steady state the per-frame wait is one 60 fps frame (~17 ms),
/// which is shorter than this slice.
pub const WAIT_SLICE: Duration = Duration::from_millis(20);

/// A computed wait longer than this means the timeline/clock jumped (a source
/// switch that was not re-anchored, or a wall-clock style jump).  Re-anchor
/// instead of sleeping for an implausible time.
pub const MAX_SINGLE_WAIT: Duration = Duration::from_secs(2);

/// Minimum spacing between behind-real-time warnings.
pub const LAG_WARNING_INTERVAL: Duration = Duration::from_secs(5);

/// Which source produced a video frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSource {
    /// The local offline/BRB clip.  Paced to real time.
    Offline,
    /// A live SRT publisher.  The publisher already paced the stream; never
    /// add a delay on this path.
    Live,
}

/// The result of one pacing decision, for logging and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceResult {
    /// A live frame: pacing was not consulted.
    NotPaced,
    /// The frame is due now (inside the initial lead or already on time).
    OnTime,
    /// No anchor existed; this frame established one and was not delayed.
    Anchored,
    /// Slept for the returned duration before releasing the frame.
    Slept(Duration),
    /// The pipeline is behind real time; it deliberately did not sleep.
    Behind { lag: Duration, warned: bool },
    /// The requested wait exceeded [`MAX_SINGLE_WAIT`]; the pacer re-anchored
    /// on this frame instead of sleeping.
    Reanchored { requested: Duration },
    /// Shutdown was observed while waiting.  `slept` is the bounded amount
    /// already slept.
    Cancelled { slept: Duration },
}

/// Injectable monotonic clock.  Production uses [`SystemClock`]; tests use a
/// fake that advances with the injected sleeper.
pub trait MonotonicClock {
    /// Time elapsed since the clock's monotonic origin.
    fn now(&self) -> Duration;
}

/// Injectable sleeper so tests can advance their fake clock deterministically.
pub trait PacerSleeper {
    fn sleep(&mut self, duration: Duration);
}

/// [`Instant`]-backed monotonic clock.  Never [`std::time::SystemTime`] (D72).
#[derive(Clone, Copy, Debug)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn start() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::start()
    }
}

impl MonotonicClock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Production sleeper: a real thread sleep.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThreadSleeper;

impl PacerSleeper for ThreadSleeper {
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Pure pacing state: one anchor plus counters.  No I/O and no logging.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealtimePacer {
    anchor_output_pts: Option<i64>,
    anchor_at: Duration,
    total_slept: Duration,
    sleeps: u64,
    behind_count: u64,
    /// Number of times an anchor was established (including the implicit
    /// re-anchor inside `wait`).  Read-only, for tests that pin "no re-anchor
    /// at an offline EOF loop" (D105).
    anchors: u64,
    last_lag_warning: Option<Duration>,
}

impl RealtimePacer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop the anchor and all per-run counters.  Run start only.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Anchor the output PTS to `now`.
    pub fn reanchor(&mut self, output_pts_90k: i64, now: Duration) {
        self.anchor_output_pts = Some(output_pts_90k);
        self.anchor_at = now;
        self.anchors += 1;
    }

    /// Ask the next pace call to establish a fresh anchor at the current
    /// output PTS.  Used at every transition into the offline source.
    pub fn request_reanchor(&mut self) {
        self.anchor_output_pts = None;
    }

    pub fn is_anchored(&self) -> bool {
        self.anchor_output_pts.is_some()
    }

    pub fn total_slept(&self) -> Duration {
        self.total_slept
    }

    pub fn sleeps(&self) -> u64 {
        self.sleeps
    }

    pub fn behind_count(&self) -> u64 {
        self.behind_count
    }

    /// Total number of anchors established since the last reset.  A clean
    /// offline run that never changes source has exactly one anchor; growing
    /// this across an offline EOF loop means the loop re-anchored (D105).
    pub fn anchors(&self) -> u64 {
        self.anchors
    }

    /// Release an offline frame no earlier than its presentation time.
    ///
    /// `output_pts_90k` is the rebased 90 kHz PTS about to be submitted to the
    /// encoder.  The first call after a reset/re-anchor establishes the anchor
    /// and never sleeps; thereafter the frame may run at most [`INITIAL_LEAD`]
    /// ahead of its presentation time.
    pub fn wait<C: MonotonicClock, S: PacerSleeper>(
        &mut self,
        output_pts_90k: i64,
        clock: &C,
        sleeper: &mut S,
        cancelled: &AtomicBool,
    ) -> PaceResult {
        let now = clock.now();
        let Some(anchor_pts) = self.anchor_output_pts else {
            self.reanchor(output_pts_90k, now);
            return PaceResult::Anchored;
        };

        let media_elapsed = ticks_between(anchor_pts, output_pts_90k);
        let media_time = self.anchor_at.saturating_add(media_elapsed);
        let release_at = media_time.saturating_sub(INITIAL_LEAD);

        if release_at <= now {
            let lag = now.saturating_sub(media_time);
            if lag.is_zero() {
                return PaceResult::OnTime;
            }
            self.behind_count += 1;
            return PaceResult::Behind {
                lag,
                warned: self.take_lag_warning(now),
            };
        }

        let requested = release_at - now;
        if requested > MAX_SINGLE_WAIT {
            self.reanchor(output_pts_90k, now);
            return PaceResult::Reanchored { requested };
        }

        let mut slept = Duration::ZERO;
        while slept < requested {
            if cancelled.load(Ordering::Acquire) {
                self.total_slept = self.total_slept.saturating_add(slept);
                return PaceResult::Cancelled { slept };
            }
            let step = (requested - slept).min(WAIT_SLICE);
            sleeper.sleep(step);
            slept = slept.saturating_add(step);
        }
        self.total_slept = self.total_slept.saturating_add(slept);
        self.sleeps += 1;
        PaceResult::Slept(slept)
    }

    /// Rate-limit behind-real-time warnings.
    fn take_lag_warning(&mut self, now: Duration) -> bool {
        let due = self
            .last_lag_warning
            .map_or(true, |last| now.saturating_sub(last) >= LAG_WARNING_INTERVAL);
        if due {
            self.last_lag_warning = Some(now);
        }
        due
    }
}

/// The production seam: owns the pacer, clock and sleeper and decides per
/// source whether to pace.  Only [`VideoSource::Offline`] is delayed.
pub struct PacingController<C: MonotonicClock, S: PacerSleeper> {
    pacer: RealtimePacer,
    clock: C,
    sleeper: S,
    /// The source of the last paced frame.  A live→offline transition must
    /// re-anchor: the live publisher's PTS timeline is unrelated to the
    /// offline clip's, so without it the first offline frame after a live
    /// stream would ask the pacer to sleep for all the media time that
    /// elapsed during the live session (a catch-up stall).  Re-anchoring on
    /// the transition makes the first offline frame establish the new anchor
    /// instead of sleeping.
    last_source: Option<VideoSource>,
}

impl<C: MonotonicClock, S: PacerSleeper> PacingController<C, S> {
    pub fn new(clock: C, sleeper: S) -> Self {
        Self {
            pacer: RealtimePacer::new(),
            clock,
            sleeper,
            last_source: None,
        }
    }

    /// Run-start reset: fresh anchor and counters.
    pub fn reset(&mut self) {
        self.pacer.reset();
        self.last_source = None;
    }

    /// A source switch is about to feed offline frames: the next offline frame
    /// establishes a fresh anchor so there is neither a catch-up burst nor a
    /// long stall.
    pub fn request_reanchor(&mut self) {
        self.pacer.request_reanchor();
    }

    pub fn pace(
        &mut self,
        source: VideoSource,
        output_pts_90k: i64,
        cancelled: &AtomicBool,
    ) -> PaceResult {
        // Re-anchor the one transition that changes pacing domains: a live
        // publisher hands back to the offline clip.  See `last_source`.
        if source == VideoSource::Offline && self.last_source == Some(VideoSource::Live) {
            self.pacer.request_reanchor();
        }
        self.last_source = Some(source);

        if source == VideoSource::Live {
            return PaceResult::NotPaced;
        }
        self.pacer
            .wait(output_pts_90k, &self.clock, &mut self.sleeper, cancelled)
    }

    pub fn total_slept(&self) -> Duration {
        self.pacer.total_slept()
    }

    pub fn sleeps(&self) -> u64 {
        self.pacer.sleeps()
    }

    pub fn behind_count(&self) -> u64 {
        self.pacer.behind_count()
    }

    /// Number of anchors established since [`PacingController::reset`].  Used
    /// by the offline-loop outcome test to assert the EOF loop did not
    /// re-anchor (D105).
    pub fn anchor_count(&self) -> u64 {
        self.pacer.anchors()
    }
}

/// Convert an output-PTS delta to a duration.  Non-positive deltas are zero.
fn ticks_between(from_pts: i64, to_pts: i64) -> Duration {
    if to_pts <= from_pts {
        return Duration::ZERO;
    }
    let ticks = (to_pts - from_pts) as u128;
    let nanos = ticks.saturating_mul(1_000_000_000) / OUTPUT_TICKS_PER_SECOND as u128;
    Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    const FRAME_90K: i64 = OUTPUT_TICKS_PER_SECOND / 60;

    #[derive(Clone)]
    struct FakeClock(Rc<Cell<Duration>>);

    impl MonotonicClock for FakeClock {
        fn now(&self) -> Duration {
            self.0.get()
        }
    }

    struct FakeSleeper {
        clock: Rc<Cell<Duration>>,
        sleeps: Rc<Cell<u64>>,
        cancel_after_first: Option<Arc<AtomicBool>>,
    }

    impl PacerSleeper for FakeSleeper {
        fn sleep(&mut self, duration: Duration) {
            self.clock.set(self.clock.get() + duration);
            self.sleeps.set(self.sleeps.get() + 1);
            if let Some(flag) = &self.cancel_after_first {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    fn controller() -> (
        PacingController<FakeClock, FakeSleeper>,
        Rc<Cell<Duration>>,
        Rc<Cell<u64>>,
        Arc<AtomicBool>,
    ) {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let sleeps = Rc::new(Cell::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let controller = PacingController::new(
            FakeClock(Rc::clone(&clock)),
            FakeSleeper {
                clock: Rc::clone(&clock),
                sleeps: Rc::clone(&sleeps),
                cancel_after_first: None,
            },
        );
        (controller, clock, sleeps, cancel)
    }

    #[test]
    fn d93_steady_60fps_sleep_totals_match_media_duration_minus_lead() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        const FRAMES: i64 = 180; // 3.0 s of media
        for index in 0..FRAMES {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        let media = Duration::from_secs(3);
        let expected = media - INITIAL_LEAD;
        let actual = controller.total_slept();
        let tolerance = Duration::from_millis(40);
        assert!(
            actual >= expected - tolerance && actual <= expected + tolerance,
            "paced sleep {actual:?} must track media-minus-lead {expected:?}"
        );
    }

    #[test]
    fn d93_initial_lead_is_burst_without_sleep() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        // 0.5 s of media at 60 fps is exactly the lead.
        for index in 0..=30 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        assert_eq!(
            controller.sleeps(),
            0,
            "the initial lead must not be delayed"
        );
    }

    #[test]
    fn d93_pacing_continues_across_a_loop_without_reanchoring() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        // Two 1 s loops on one continuous output timeline.  The EOF loop must
        // not re-anchor, so the second loop keeps sleeping.
        for index in 0..120 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        let expected = Duration::from_secs(2) - INITIAL_LEAD;
        let actual = controller.total_slept();
        let tolerance = Duration::from_millis(40);
        assert!(
            actual >= expected - tolerance && actual <= expected + tolerance,
            "a continuous loop must keep pacing: {actual:?} vs {expected:?}"
        );
    }

    #[test]
    fn d93_reanchor_at_a_source_switch_removes_the_catch_up_burst_or_stall() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        for index in 0..60 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        controller.request_reanchor();
        // A wild output PTS jump at the switch must not produce a long sleep.
        let before = controller.total_slept();
        let result = controller.pace(VideoSource::Offline, 10_000_000, &cancel);
        assert_eq!(result, PaceResult::Anchored);
        assert_eq!(controller.total_slept(), before);
    }

    #[test]
    fn d93_sanity_bound_reanchors_instead_of_sleeping() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        // A 10 s timeline jump would be a > 2 s wait: re-anchor, do not sleep.
        let result = controller.pace(VideoSource::Offline, 10 * OUTPUT_TICKS_PER_SECOND, &cancel);
        match result {
            PaceResult::Reanchored { requested } => {
                assert!(requested > MAX_SINGLE_WAIT, "{requested:?}");
            }
            other => panic!("expected a sanity re-anchor, got {other:?}"),
        }
        assert_eq!(controller.sleeps(), 0);
        assert_eq!(controller.total_slept(), Duration::ZERO);
    }

    #[test]
    fn d93_behind_real_time_never_sleeps() {
        let (mut controller, clock, _sleeps, cancel) = controller();
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        // The pipeline is already 1 s behind this frame's presentation time.
        clock.set(Duration::from_secs(1));
        let result = controller.pace(VideoSource::Offline, FRAME_90K, &cancel);
        match result {
            PaceResult::Behind { lag, warned } => {
                assert!(lag >= Duration::from_millis(900), "{lag:?}");
                assert!(warned, "the first behind-real-time frame warns");
            }
            other => panic!("expected behind-real-time, got {other:?}"),
        }
        assert_eq!(controller.sleeps(), 0);
        assert_eq!(controller.total_slept(), Duration::ZERO);
    }

    #[test]
    fn d93_cancellation_interrupts_a_wait_within_one_slice() {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let sleeps = Rc::new(Cell::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut controller = PacingController::new(
            FakeClock(Rc::clone(&clock)),
            FakeSleeper {
                clock: Rc::clone(&clock),
                sleeps: Rc::clone(&sleeps),
                cancel_after_first: Some(Arc::clone(&cancel)),
            },
        );
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        // 1 s of media asks for a 0.5 s wait after the lead.
        let result = controller.pace(VideoSource::Offline, OUTPUT_TICKS_PER_SECOND, &cancel);
        match result {
            PaceResult::Cancelled { slept } => {
                assert_eq!(slept, WAIT_SLICE, "one slice, then cancellation");
            }
            other => panic!("expected cancellation, got {other:?}"),
        }
        assert_eq!(sleeps.get(), 1);
    }

    #[test]
    fn d93_live_source_is_never_delayed() {
        let (mut controller, _clock, sleeps, cancel) = controller();
        for index in 0..180 {
            let result = controller.pace(VideoSource::Live, index * FRAME_90K, &cancel);
            assert_eq!(result, PaceResult::NotPaced);
        }
        assert_eq!(sleeps.get(), 0, "live publisher pacing is authoritative");
        assert_eq!(controller.sleeps(), 0);
    }
}
