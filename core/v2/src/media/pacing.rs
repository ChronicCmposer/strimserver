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
#[path = "pacing_test.rs"]
mod tests;
