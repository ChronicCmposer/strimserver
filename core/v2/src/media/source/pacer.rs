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
#[path = "pacer_test.rs"]
mod tests;
