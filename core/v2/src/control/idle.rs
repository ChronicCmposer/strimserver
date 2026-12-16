//! Pure, deterministic idle-instance state machine.
//!
//! All time comes from an injected `Instant` (`now` arguments and the tracker's
//! process start instant), so tests never sleep. The controller owns one
//! `IdleTracker` per process; a process restart creates a fresh tracker and
//! therefore restarts boot grace (process restart is the operator "snooze").

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Config;

/// Effective idle thresholds. `terminate == 0` disables auto-termination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleConfig {
    pub grace: Duration,
    pub warn: Duration,
    pub terminate: Duration,
    pub termination_grace: Duration,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            grace: crate::config::DEFAULT_INSTANCE_IDLE_GRACE,
            warn: crate::config::DEFAULT_INSTANCE_IDLE_WARN,
            terminate: crate::config::DEFAULT_INSTANCE_IDLE_TERMINATE,
            termination_grace: crate::config::DEFAULT_INSTANCE_IDLE_TERMINATION_GRACE,
        }
    }
}

impl IdleConfig {
    pub fn from_config(config: &Config) -> Self {
        Self {
            grace: config.instance_idle_grace,
            warn: config.instance_idle_warn,
            terminate: config.instance_idle_terminate,
            termination_grace: config.instance_idle_termination_grace,
        }
    }

    pub fn enabled(&self) -> bool {
        !self.terminate.is_zero()
    }
}

/// Wire state names are the exact snake_case strings serialized below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleState {
    AutoTerminateDisabled,
    EgressRunning,
    BootGrace,
    IdleBelowWarning,
    IdleWarning,
    TerminationPending,
}

impl IdleState {
    pub const ALL: [IdleState; 6] = [
        IdleState::AutoTerminateDisabled,
        IdleState::EgressRunning,
        IdleState::BootGrace,
        IdleState::IdleBelowWarning,
        IdleState::IdleWarning,
        IdleState::TerminationPending,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            IdleState::AutoTerminateDisabled => "auto_terminate_disabled",
            IdleState::EgressRunning => "egress_running",
            IdleState::BootGrace => "boot_grace",
            IdleState::IdleBelowWarning => "idle_below_warning",
            IdleState::IdleWarning => "idle_warning",
            IdleState::TerminationPending => "termination_pending",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceIdleSnapshot {
    pub state: IdleState,
    pub remaining_sec: i64,
    pub idle_sec: i64,
    pub grace_remaining_sec: i64,
    pub warn_after_sec: i64,
    pub terminate_after_sec: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleUpdate {
    pub snapshot: InstanceIdleSnapshot,
    pub previous_state: IdleState,
    pub changed: bool,
    /// True exactly once when the final grace expires and a termination attempt
    /// should start. Repeated ticks while pending never re-fire.
    pub start_termination: bool,
}

#[derive(Debug, Clone)]
pub struct IdleTracker {
    config: IdleConfig,
    started_at: Instant,
    idle_since: Option<Instant>,
    termination_started: bool,
    last: InstanceIdleSnapshot,
}

impl IdleTracker {
    pub fn new(config: IdleConfig, started_at: Instant) -> Self {
        let warn_after_sec = i64::try_from(config.warn.as_secs()).unwrap_or(i64::MAX);
        let mutate = if config.enabled() {
            i64::try_from(config.terminate.as_secs()).unwrap_or(i64::MAX)
        } else {
            0
        };
        let initial = InstanceIdleSnapshot {
            state: if config.enabled() {
                IdleState::BootGrace
            } else {
                IdleState::AutoTerminateDisabled
            },
            remaining_sec: 0,
            idle_sec: 0,
            grace_remaining_sec: 0,
            warn_after_sec,
            terminate_after_sec: mutate,
        };
        let mut tracker = Self {
            config,
            started_at,
            idle_since: None,
            termination_started: false,
            last: initial,
        };
        let update = tracker.observe(started_at, false, false);
        tracker.last = update.snapshot;
        tracker
    }

    pub fn config(&self) -> IdleConfig {
        self.config
    }

    pub fn snapshot(&self) -> InstanceIdleSnapshot {
        self.last
    }

    pub fn state(&self) -> IdleState {
        self.last.state
    }

    pub fn observe(
        &mut self,
        now: Instant,
        egress_desired: bool,
        egress_actual: bool,
    ) -> IdleUpdate {
        let previous_state = self.last.state;
        let now = if now < self.started_at {
            self.started_at
        } else {
            now
        };
        let warn_secs = i64::try_from(self.config.warn.as_secs()).unwrap_or(i64::MAX);
        let terminate_secs = if self.config.enabled() {
            i64::try_from(self.config.terminate.as_secs()).unwrap_or(i64::MAX)
        } else {
            0
        };
        let mut start_termination = false;

        if !self.config.enabled() {
            self.idle_since = None;
            self.termination_started = false;
            let snapshot = InstanceIdleSnapshot {
                state: IdleState::AutoTerminateDisabled,
                remaining_sec: 0,
                idle_sec: 0,
                grace_remaining_sec: 0,
                warn_after_sec: warn_secs,
                terminate_after_sec: 0,
            };
            return self.finish(previous_state, snapshot, start_termination);
        }

        if egress_desired || egress_actual {
            self.idle_since = None;
            self.termination_started = false;
            let snapshot = InstanceIdleSnapshot {
                state: IdleState::EgressRunning,
                remaining_sec: 0,
                idle_sec: 0,
                grace_remaining_sec: 0,
                warn_after_sec: warn_secs,
                terminate_after_sec: terminate_secs,
            };
            return self.finish(previous_state, snapshot, start_termination);
        }

        // Strict idle from here on: both desired and actual egress are stopped.
        let boot_end = self.started_at + self.config.grace;
        if now < boot_end {
            // Accrual is paused during boot grace; a later strict-idle window
            // starts accruing at boot_end unless egress resets it first.
            self.idle_since = Some(boot_end);
            self.termination_started = false;
            let grace_remaining = ceil_secs(boot_end - now);
            let attempt_at = boot_end + self.config.terminate + self.config.termination_grace;
            let remaining = ceil_secs(attempt_at.saturating_duration_since(now));
            let snapshot = InstanceIdleSnapshot {
                state: IdleState::BootGrace,
                remaining_sec: remaining,
                idle_sec: 0,
                grace_remaining_sec: grace_remaining,
                warn_after_sec: warn_secs,
                terminate_after_sec: terminate_secs,
            };
            return self.finish(previous_state, snapshot, start_termination);
        }

        let idle_since = match self.idle_since {
            Some(since) => since,
            None => {
                let since = now;
                self.idle_since = Some(since);
                self.termination_started = false;
                since
            }
        };
        let idle_elapsed = now.saturating_duration_since(idle_since);
        let idle_sec = i64::try_from(idle_elapsed.as_secs()).unwrap_or(i64::MAX);
        let pending_at = idle_since + self.config.terminate;
        let attempt_at = pending_at + self.config.termination_grace;

        let (state, remaining_sec) = if idle_sec < warn_secs {
            (
                IdleState::IdleBelowWarning,
                ceil_secs(attempt_at.saturating_duration_since(now)),
            )
        } else if idle_sec < terminate_secs {
            (
                IdleState::IdleWarning,
                ceil_secs(attempt_at.saturating_duration_since(now)),
            )
        } else {
            if !self.termination_started && now >= attempt_at {
                self.termination_started = true;
                start_termination = true;
            }
            let remaining = if self.termination_started {
                0
            } else {
                ceil_secs(attempt_at.saturating_duration_since(now))
            };
            (IdleState::TerminationPending, remaining)
        };

        let snapshot = InstanceIdleSnapshot {
            state,
            remaining_sec,
            idle_sec,
            grace_remaining_sec: 0,
            warn_after_sec: warn_secs,
            terminate_after_sec: terminate_secs,
        };
        self.finish(previous_state, snapshot, start_termination)
    }

    fn finish(
        &mut self,
        previous_state: IdleState,
        snapshot: InstanceIdleSnapshot,
        start_termination: bool,
    ) -> IdleUpdate {
        self.last = snapshot;
        IdleUpdate {
            snapshot,
            previous_state,
            changed: previous_state != snapshot.state,
            start_termination,
        }
    }

    /// Mark that a termination attempt cycle has started/ended without changing
    /// the pending state. Used by the control loop to force remainingSec to 0
    /// as soon as a worker is launched.
    pub fn mark_termination_started(&mut self) {
        if self.last.state == IdleState::TerminationPending {
            self.termination_started = true;
            self.last.remaining_sec = 0;
        }
    }
}

fn ceil_secs(duration: Duration) -> i64 {
    let secs = duration.as_secs();
    let extra = u64::from(duration.subsec_nanos() > 0);
    i64::try_from(secs.saturating_add(extra)).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(grace: u64, warn: u64, terminate: u64, final_grace: u64) -> IdleConfig {
        IdleConfig {
            grace: Duration::from_secs(grace),
            warn: Duration::from_secs(warn),
            terminate: Duration::from_secs(terminate),
            termination_grace: Duration::from_secs(final_grace),
        }
    }

    fn at(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn default_config_values_match_contract() {
        let c = IdleConfig::default();
        assert_eq!(c.grace, Duration::from_secs(600));
        assert_eq!(c.warn, Duration::from_secs(1200));
        assert_eq!(c.terminate, Duration::from_secs(1800));
        assert_eq!(c.termination_grace, Duration::from_secs(60));
        assert!(c.enabled());
    }

    #[test]
    fn state_strings_are_exact() {
        assert_eq!(IdleState::AutoTerminateDisabled.as_str(), "auto_terminate_disabled");
        assert_eq!(IdleState::EgressRunning.as_str(), "egress_running");
        assert_eq!(IdleState::BootGrace.as_str(), "boot_grace");
        assert_eq!(IdleState::IdleBelowWarning.as_str(), "idle_below_warning");
        assert_eq!(IdleState::IdleWarning.as_str(), "idle_warning");
        assert_eq!(IdleState::TerminationPending.as_str(), "termination_pending");
    }

    #[test]
    fn disabled_mode_never_starts_termination_and_zeroes_remaining() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(1, 2, 0, 1), start);
        let u = t.observe(at(start, 10_000), false, false);
        assert_eq!(u.snapshot.state, IdleState::AutoTerminateDisabled);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert_eq!(u.snapshot.terminate_after_sec, 0);
        assert_eq!(u.snapshot.warn_after_sec, 2);
        assert_eq!(u.snapshot.grace_remaining_sec, 0);
        assert!(!u.start_termination);
        let u = t.observe(at(start, 20_000), true, true);
        assert_eq!(u.snapshot.state, IdleState::AutoTerminateDisabled);
        assert!(!u.start_termination);
    }

    #[test]
    fn egress_desired_or_actual_wins_and_resets_idle() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        let u = t.observe(at(start, 15), true, false);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.grace_remaining_sec, 0);

        let u = t.observe(at(start, 16), false, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);

        // Idle accrual restarts from zero when egress is observed stopped.
        let u = t.observe(at(start, 30), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5);
        let u = t.observe(at(start, 40), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 10);
    }

    #[test]
    fn boot_grace_pauses_accrual_and_counts_down() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(600, 1200, 1800, 60), start);
        let u = t.observe(at(start, 0), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 600);
        assert_eq!(u.snapshot.idle_sec, 0);
        // Boot grace + terminate + final grace.
        assert_eq!(u.snapshot.remaining_sec, 600 + 1800 + 60);
        assert_eq!(u.snapshot.warn_after_sec, 1200);
        assert_eq!(u.snapshot.terminate_after_sec, 1800);

        let u = t.observe(at(start, 599), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 1);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 1 + 1800 + 60);
    }

    #[test]
    fn boundaries_between_below_warning_warning_and_pending() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        // idle_since == start (grace 0)
        let u = t.observe(at(start, 9), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 9);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5 - 9);

        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 10);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5 - 10);

        let u = t.observe(at(start, 19), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 19);
        assert_eq!(u.snapshot.remaining_sec, 5 + 1);

        // At idle == terminate, final grace begins (not yet due).
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.idle_sec, 20);
        assert_eq!(u.snapshot.remaining_sec, 5);
        assert!(!u.start_termination);

        // Final grace expires: one-shot start signal and countdown 0.
        let u = t.observe(at(start, 25), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(u.start_termination);

        // Repeated ticks never re-fire.
        let u = t.observe(at(start, 26), false, false);
        assert!(u.snapshot.state == IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(!u.start_termination);
    }

    #[test]
    fn warn_equal_terminate_goes_straight_to_pending() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 10, 0), start);
        let u = t.observe(at(start, 9), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        // termination grace 0 means the attempt starts immediately at threshold.
        assert!(u.start_termination);
        assert_eq!(u.snapshot.remaining_sec, 0);
    }

    #[test]
    fn zero_final_grace_starts_attempt_immediately() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 5, 10, 0), start);
        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert!(u.start_termination);
        assert_eq!(u.snapshot.remaining_sec, 0);
    }

    #[test]
    fn egress_during_final_grace_cancels_pending_and_resets() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 30), start);
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 30);

        // Desired egress alone cancels pending even while actual is stopped.
        let u = t.observe(at(start, 40), true, false);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(!u.start_termination);

        // Stopping egress starts a fresh idle window from now.
        let u = t.observe(at(start, 50), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 20 + 30);
    }

    #[test]
    fn egress_after_attempt_started_resets_and_cancels_window() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 5, 10, 0), start);
        let u = t.observe(at(start, 10), false, false);
        assert!(u.start_termination);
        // Egress restarts while the attempt is in flight: state returns to
        // egress_running immediately; a later pending cycle can re-arm.
        let u = t.observe(at(start, 11), true, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert!(!u.start_termination);
        let u = t.observe(at(start, 21), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        let u = t.observe(at(start, 31), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert!(u.start_termination);
    }

    #[test]
    fn process_restart_restarts_boot_grace() {
        let first_start = Instant::now();
        let mut first = IdleTracker::new(cfg(600, 1200, 1800, 60), first_start);
        let u = first.observe(at(first_start, 700), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);

        // A new process (new tracker) always starts in boot grace.
        let restarted_at = at(first_start, 701);
        let mut second = IdleTracker::new(cfg(600, 1200, 1800, 60), restarted_at);
        let u = second.observe(at(restarted_at, 1), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 599);
    }

    #[test]
    fn boot_grace_egress_then_stop_after_grace_starts_accrual_at_stop() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(10, 5, 20, 0), start);
        // Egress runs across boot grace, then stops at t=15.
        let u = t.observe(at(start, 5), true, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        let u = t.observe(at(start, 15), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 5);
    }

    #[test]
    fn snapshot_serializes_exact_camel_case_fields() {
        let start = Instant::now();
        let t = IdleTracker::new(cfg(10, 20, 30, 5), start);
        let json = serde_json::to_value(t.snapshot()).expect("serialize");
        assert_eq!(json["state"], "boot_grace");
        for key in [
            "remainingSec",
            "idleSec",
            "graceRemainingSec",
            "warnAfterSec",
            "terminateAfterSec",
        ] {
            assert!(json.get(key).is_some(), "missing {key}: {json}");
            assert!(json[key].is_i64(), "{key} must be integer seconds: {json}");
        }
        assert!(json.get("state").is_some());
        assert!(json.get("instanceIdle").is_none());
    }

    #[test]
    fn transition_flag_fires_only_on_state_changes() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        let u = t.observe(at(start, 1), false, false);
        assert!(!u.changed);
        assert_eq!(u.previous_state, IdleState::IdleBelowWarning);
        let u = t.observe(at(start, 10), false, false);
        assert!(u.changed);
        assert_eq!(u.previous_state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
    }
}
