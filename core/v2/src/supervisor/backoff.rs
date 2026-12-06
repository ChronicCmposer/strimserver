//! Restart backoff: **5 attempts / 60 s** per task, nominal delays
//! `jitter(250 ms, 500 ms, 1 s, 2 s, 4 s)` capped at 5 s, reset after a task
//! has stayed healthy for 60 s (§8.1, §8.2).
//!
//! The jitter source is a seeded SplitMix64 generator rather than a global RNG
//! so tests are deterministic (§13.1) and two supervisors never share state.
//! Jitter is additive: a retry waits `base + uniform[0, base]`, then the result
//! is capped at [`MAX_DELAY`](MAX_DELAY). The nominal sum (7.75 s) plus jitter
//! stays far below the 60 s window, so the window bound is what limits retries;
//! the cap only ever applies to the 4 s rung.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum restart attempts in one rolling window.
pub const MAX_ATTEMPTS: usize = 5;
/// Rolling window that bounds attempts.
pub const WINDOW: Duration = Duration::from_secs(60);
/// Hard cap on one computed delay.
pub const MAX_DELAY: Duration = Duration::from_secs(5);
/// A task must run this long before its window resets.
pub const HEALTHY_RESET: Duration = Duration::from_secs(60);

/// Nominal delay for a 1-indexed attempt.
pub const BASE_DELAYS: [Duration; MAX_ATTEMPTS] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// What the supervisor should do after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackoffOutcome {
    /// Restart after `delay`; this was attempt `attempt` in the window.
    Retry { attempt: u32, delay: Duration },
    /// The rolling window already held [`MAX_ATTEMPTS`] attempts.
    Exhausted { attempts: u32 },
}

/// Deterministic SplitMix64 jitter source.
#[derive(Debug, Clone)]
pub struct Jitter {
    state: u64,
}

impl Jitter {
    /// Seedable constructor for reproducible tests.
    pub fn seeded(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Non-deterministic seed for production use (wall clock nanos mixed with
    /// the address of a stack slot, which is unique per supervisor instance).
    pub fn from_entropy() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let local = 0u8;
        let addr = &local as *const u8 as u64;
        Self::seeded(nanos ^ addr.rotate_left(32) ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u64(&mut self) -> u64 {
        // SplitMix64 (public-domain constants).
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform integer in `[0, exclusive_upper)`; `0` when the bound is zero.
    fn below(&mut self, exclusive_upper: u64) -> u64 {
        if exclusive_upper == 0 {
            0
        } else {
            self.next_u64() % exclusive_upper
        }
    }

    /// `base + uniform[0, base]`, capped at [`MAX_DELAY`].
    pub fn delay_for(&mut self, base: Duration) -> Duration {
        let base_nanos = base.as_nanos().min(u64::MAX as u128) as u64;
        let extra_nanos = self.below(base_nanos.saturating_add(1));
        let total_nanos = base_nanos.saturating_add(extra_nanos);
        Duration::from_nanos(total_nanos).min(MAX_DELAY)
    }
}

/// Per-task rolling-window backoff bookkeeping.
#[derive(Debug, Clone)]
pub struct Backoff {
    jitter: Jitter,
    attempts: VecDeque<Instant>,
    healthy_since: Option<Instant>,
}

impl Backoff {
    /// Seeded constructor for deterministic tests.
    pub fn seeded(seed: u64) -> Self {
        Self {
            jitter: Jitter::seeded(seed),
            attempts: VecDeque::with_capacity(MAX_ATTEMPTS),
            healthy_since: None,
        }
    }

    /// Production constructor with a per-instance entropy seed.
    pub fn new() -> Self {
        Self {
            jitter: Jitter::from_entropy(),
            attempts: VecDeque::with_capacity(MAX_ATTEMPTS),
            healthy_since: None,
        }
    }

    /// Record a recoverable failure at `now`.
    ///
    /// A task that has already stayed healthy for [`HEALTHY_RESET`] has its
    /// window cleared first. Attempts older than [`WINDOW`] are dropped before
    /// the new attempt is counted.
    pub fn record_failure(&mut self, now: Instant) -> BackoffOutcome {
        self.reset_if_healthy(now);
        self.prune(now);
        if self.attempts.len() >= MAX_ATTEMPTS {
            self.healthy_since = None;
            return BackoffOutcome::Exhausted {
                attempts: self.attempts.len() as u32,
            };
        }
        self.attempts.push_back(now);
        self.healthy_since = None;
        let attempt = self.attempts.len() as u32;
        let base = BASE_DELAYS[(attempt - 1) as usize];
        let delay = self.jitter.delay_for(base);
        BackoffOutcome::Retry { attempt, delay }
    }

    /// Drop the whole restart window (an explicit operator restart grants a
    /// fresh 5-attempt budget and clears the healthy clock).
    pub fn reset(&mut self) {
        self.attempts.clear();
        self.healthy_since = None;
    }

    /// Mark the task running at `now`; the 60 s healthy clock starts on the
    /// first call and is preserved across later running observations.
    pub fn note_running(&mut self, now: Instant) {
        if self.healthy_since.is_none() {
            self.healthy_since = Some(now);
        }
    }

    /// Clear the window if the task has been continuously healthy for 60 s.
    /// Returns `true` when a reset happened.
    pub fn reset_if_healthy(&mut self, now: Instant) -> bool {
        let Some(since) = self.healthy_since else {
            return false;
        };
        if now.saturating_duration_since(since) >= HEALTHY_RESET {
            self.attempts.clear();
            self.healthy_since = None;
            true
        } else {
            false
        }
    }

    /// Number of attempts still counted in the window at `now` (after pruning).
    pub fn attempts_in_window(&self, now: Instant) -> u32 {
        self.prune_count(now) as u32
    }

    fn prune(&mut self, now: Instant) {
        while let Some(front) = self.attempts.front().copied() {
            if now.saturating_duration_since(front) >= WINDOW {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
    }

    fn prune_count(&self, now: Instant) -> usize {
        self.attempts
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < WINDOW)
            .count()
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn five_attempts_then_exhausted() {
        let base = t0();
        let mut backoff = Backoff::seeded(7);
        for attempt in 1..=MAX_ATTEMPTS {
            match backoff.record_failure(base) {
                BackoffOutcome::Retry { attempt: got, delay } => {
                    assert_eq!(got, attempt as u32);
                    assert!(delay >= BASE_DELAYS[attempt - 1]);
                    assert!(delay <= MAX_DELAY);
                }
                BackoffOutcome::Exhausted { .. } => panic!("premature exhaustion"),
            }
        }
        assert_eq!(
            backoff.record_failure(base),
            BackoffOutcome::Exhausted { attempts: 5 }
        );
    }

    #[test]
    fn window_is_rolling_60s() {
        let base = t0();
        let mut backoff = Backoff::seeded(1);
        for _ in 0..MAX_ATTEMPTS {
            let _ = backoff.record_failure(base);
        }
        // Every old attempt is now outside the window, so this is attempt 1.
        match backoff.record_failure(base + WINDOW) {
            BackoffOutcome::Retry { attempt, .. } => assert_eq!(attempt, 1),
            other => panic!("expected retry, got {other:?}"),
        }
    }

    #[test]
    fn healthy_60s_resets_window() {
        let base = t0();
        let mut backoff = Backoff::seeded(3);
        for _ in 0..MAX_ATTEMPTS {
            let _ = backoff.record_failure(base);
        }
        backoff.note_running(base + Duration::from_secs(1));
        assert!(!backoff.reset_if_healthy(base + Duration::from_secs(30)));
        assert!(backoff.reset_if_healthy(base + Duration::from_secs(61)));
        assert_eq!(
            backoff.attempts_in_window(base + Duration::from_secs(61)),
            0
        );
        match backoff.record_failure(base + Duration::from_secs(62)) {
            BackoffOutcome::Retry { attempt, .. } => assert_eq!(attempt, 1),
            other => panic!("expected retry, got {other:?}"),
        }
    }

    #[test]
    fn deterministic_for_same_seed() {
        let base = t0();
        let mut a = Backoff::seeded(42);
        let mut b = Backoff::seeded(42);
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(a.record_failure(base), b.record_failure(base));
        }
    }

    #[test]
    fn delay_capped_at_five_seconds() {
        let mut jitter = Jitter::seeded(9);
        for _ in 0..100 {
            assert!(jitter.delay_for(Duration::from_secs(4)) <= MAX_DELAY);
        }
    }
}
