use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const OUTPUT_TICKS_PER_SECOND: i64 = 90_000;

pub const INITIAL_LEAD: Duration = Duration::from_millis(500);

pub const WAIT_SLICE: Duration = Duration::from_millis(20);

pub const MAX_SINGLE_WAIT: Duration = Duration::from_secs(2);

pub const LAG_WARNING_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSource {
    Offline,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceResult {
    NotPaced,
    OnTime,
    Anchored,
    Slept(Duration),
    Behind { lag: Duration, warned: bool },
    Reanchored { requested: Duration },
    Cancelled { slept: Duration },
}

pub trait MonotonicClock {
    fn now(&self) -> Duration;
}

pub trait PacerSleeper {
    fn sleep(&mut self, duration: Duration);
}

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

#[derive(Clone, Copy, Debug, Default)]
pub struct ThreadSleeper;

impl PacerSleeper for ThreadSleeper {
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RealtimePacer {
    anchor_output_pts: Option<i64>,
    anchor_at: Duration,
    total_slept: Duration,
    sleeps: u64,
    behind_count: u64,
    anchors: u64,
    last_lag_warning: Option<Duration>,
}

impl RealtimePacer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn reanchor(&mut self, output_pts_90k: i64, now: Duration) {
        self.anchor_output_pts = Some(output_pts_90k);
        self.anchor_at = now;
        self.anchors += 1;
    }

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

    pub fn anchors(&self) -> u64 {
        self.anchors
    }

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

pub struct PacingController<C: MonotonicClock, S: PacerSleeper> {
    pacer: RealtimePacer,
    clock: C,
    sleeper: S,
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

    pub fn reset(&mut self) {
        self.pacer.reset();
        self.last_source = None;
    }

    pub fn request_reanchor(&mut self) {
        self.pacer.request_reanchor();
    }

    pub fn pace(
        &mut self,
        source: VideoSource,
        output_pts_90k: i64,
        cancelled: &AtomicBool,
    ) -> PaceResult {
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

    pub fn anchor_count(&self) -> u64 {
        self.pacer.anchors()
    }
}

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
        const FRAMES: i64 = 180;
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
        let before = controller.total_slept();
        let result = controller.pace(VideoSource::Offline, 10_000_000, &cancel);
        assert_eq!(result, PaceResult::Anchored);
        assert_eq!(controller.total_slept(), before);
    }

    #[test]
    fn d93_sanity_bound_reanchors_instead_of_sleeping() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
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
