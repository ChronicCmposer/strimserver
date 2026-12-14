use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::media::pacing::{
    PaceResult, PacerSleeper, PacingController, SystemClock, ThreadSleeper, VideoSource,
};

pub trait Pacer {
    fn pace(&mut self, output_90k: i64, cancelled: &AtomicBool) -> PaceResult;

    fn request_reanchor(&mut self) {}

    fn reset(&mut self) {}

    fn sleeps(&self) -> u64 {
        0
    }

    fn total_slept(&self) -> Duration {
        Duration::ZERO
    }

    fn behind_count(&self) -> u64 {
        0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct IdentityPacer;

impl Pacer for IdentityPacer {
    fn pace(&mut self, _output_90k: i64, _cancelled: &AtomicBool) -> PaceResult {
        PaceResult::NotPaced
    }
}

pub struct RealTimePacer<C = SystemClock, S = ThreadSleeper>
where
    C: crate::media::pacing::MonotonicClock + Send,
    S: PacerSleeper + Send,
{
    controller: PacingController<C, S>,
}

impl RealTimePacer<SystemClock, ThreadSleeper> {
    pub fn production() -> Self {
        Self::new(SystemClock::start(), ThreadSleeper)
    }
}

impl<C, S> RealTimePacer<C, S>
where
    C: crate::media::pacing::MonotonicClock + Send,
    S: PacerSleeper + Send,
{
    pub fn new(clock: C, sleeper: S) -> Self {
        Self {
            controller: PacingController::new(clock, sleeper),
        }
    }

    pub fn request_reanchor(&mut self) {
        self.controller.request_reanchor();
    }

    pub fn reset(&mut self) {
        self.controller.reset();
    }

    pub fn total_slept(&self) -> std::time::Duration {
        self.controller.total_slept()
    }

    pub fn sleeps(&self) -> u64 {
        self.controller.sleeps()
    }
}

impl Default for RealTimePacer<SystemClock, ThreadSleeper> {
    fn default() -> Self {
        Self::production()
    }
}

impl<C, S> Pacer for RealTimePacer<C, S>
where
    C: crate::media::pacing::MonotonicClock + Send,
    S: PacerSleeper + Send,
{
    fn pace(&mut self, output_90k: i64, cancelled: &AtomicBool) -> PaceResult {
        self.controller
            .pace(VideoSource::Offline, output_90k, cancelled)
    }

    fn request_reanchor(&mut self) {
        self.controller.request_reanchor();
    }

    fn reset(&mut self) {
        self.controller.reset();
    }

    fn sleeps(&self) -> u64 {
        self.controller.sleeps()
    }

    fn total_slept(&self) -> Duration {
        self.controller.total_slept()
    }

    fn behind_count(&self) -> u64 {
        self.controller.behind_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::pacing::MonotonicClock;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn identity_pacer_never_sleeps() {
        let mut pacer = IdentityPacer;
        let cancelled = AtomicBool::new(false);
        for index in 0..180 {
            assert_eq!(
                pacer.pace(index * 1_500, &cancelled),
                PaceResult::NotPaced
            );
        }
    }

    #[derive(Clone)]
    struct FakeClock(Arc<Mutex<Duration>>);

    impl MonotonicClock for FakeClock {
        fn now(&self) -> Duration {
            *self.0.lock().expect("clock lock")
        }
    }

    struct FakeSleeper {
        clock: Arc<Mutex<Duration>>,
        slept: Arc<Mutex<Duration>>,
    }

    impl PacerSleeper for FakeSleeper {
        fn sleep(&mut self, duration: Duration) {
            *self.clock.lock().expect("clock lock") += duration;
            *self.slept.lock().expect("slept lock") += duration;
        }
    }

    #[test]
    fn realtime_pacer_paces_offline_output() {
        let clock = Arc::new(Mutex::new(Duration::ZERO));
        let slept = Arc::new(Mutex::new(Duration::ZERO));
        let mut pacer = RealTimePacer::new(
            FakeClock(Arc::clone(&clock)),
            FakeSleeper {
                clock: Arc::clone(&clock),
                slept: Arc::clone(&slept),
            },
        );
        let cancelled = AtomicBool::new(false);

        assert_eq!(pacer.pace(0, &cancelled), PaceResult::Anchored);
        let mut last = PaceResult::NotPaced;
        for tick in 1..=90_000 {
            last = pacer.pace(tick, &cancelled);
        }
        assert!(
            matches!(last, PaceResult::Slept(_) | PaceResult::OnTime),
            "a continuous offline timeline must be paced, got {last:?}"
        );
        let slept = *slept.lock().expect("slept lock");
        assert!(
            slept >= Duration::from_millis(450),
            "offline output should sleep away most of the second, got {slept:?}"
        );
        assert!(pacer.sleeps() > 0);
    }

    #[test]
    fn realtime_pacer_observes_cancellation() {
        let clock = Arc::new(Mutex::new(Duration::ZERO));
        let slept = Arc::new(Mutex::new(Duration::ZERO));
        let mut pacer = RealTimePacer::new(
            FakeClock(Arc::clone(&clock)),
            FakeSleeper {
                clock: Arc::clone(&clock),
                slept,
            },
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        assert_eq!(pacer.pace(0, &cancelled), PaceResult::Anchored);
        cancelled.store(true, Ordering::Release);
        let result = pacer.pace(90_000, &cancelled);
        assert!(
            matches!(result, PaceResult::Cancelled { .. }),
            "a set flag must interrupt the wait, got {result:?}"
        );
    }
}
