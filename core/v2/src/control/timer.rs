//! Timer state machine — a direct port of the v1 controller's timer.
//!
//! The authoritative transition table is design Appendix C. This module keeps
//! *only* the timer; desired-egress state lives in [`super::state::ControllerState`]
//! and is driven by the `stop_egress` / explicit-method results returned here.
//!
//! `remainingSec` is never stored: [`TimerModel::remaining_sec`] derives it from
//! the monotonic `started_at` instant, and [`TimerSnapshot`] recomputes it from
//! `Instant::now()` at serialization time (design §3.7, R6).

use std::fmt;
use std::time::{Duration, Instant};

use serde::ser::{SerializeStruct, Serializer};
use serde::Serialize;

/// Whole-second bounds for an explicit arm/start target (design §3.3, §3.7).
pub const MIN_TIMER_SECS: i64 = 1;
/// Seven days.
pub const MAX_TIMER_SECS: i64 = 604_800;

/// Wire timer state (design §3.2, §3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimerState {
    Idle,
    Armed,
    Running,
    Expired,
}

/// Error from an invalid explicit `durationSec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerError {
    /// A negative `durationSec` on `egress.start` (§3.3).
    Negative(i64),
    /// A duration outside `[1, 604800]` seconds (§3.3, §3.7).
    OutOfRange(i64),
}

impl fmt::Display for TimerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimerError::Negative(got) => {
                write!(f, "durationSec must not be negative, got {got}")
            }
            TimerError::OutOfRange(got) => {
                write!(f, "durationSec must be in [1,604800], got {got}")
            }
        }
    }
}

impl std::error::Error for TimerError {}

/// Outcome of a reconcile tick (design Appendix C `tick` rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TickOutcome {
    /// The visible timer status changed.
    pub changed: bool,
    /// `running -> expired` happened on this tick.
    pub expired: bool,
    /// Desired egress must be stopped (expiry is sticky until actual stops).
    pub stop_egress: bool,
    /// The expired state closed to `idle` because actual is already stopped.
    pub settled_idle: bool,
}

/// The timer model. Owned by the single control thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerModel {
    pub state: TimerState,
    pub target: Duration,
    pub started_at: Option<Instant>,
    pub default_target: Duration,
    pub default_suppressed: bool,
}

impl TimerModel {
    /// Seed from `STREAM_TARGET_DURATION` (design §3.7, §4.6): a positive
    /// default starts `armed`, otherwise `idle`.
    pub fn new(default_target: Duration) -> Self {
        let (state, target) = if default_target.is_zero() {
            (TimerState::Idle, Duration::ZERO)
        } else {
            (TimerState::Armed, default_target)
        };
        Self {
            state,
            target,
            started_at: None,
            default_target,
            default_suppressed: false,
        }
    }

    /// Visible status fields used to decide whether a snapshot must be pushed.
    fn visible(&self) -> (TimerState, Duration, Option<Instant>) {
        (self.state, self.target, self.started_at)
    }

    fn reset_idle(&mut self, suppressed: bool) {
        self.state = TimerState::Idle;
        self.target = Duration::ZERO;
        self.started_at = None;
        self.default_suppressed = suppressed;
    }

    fn set_armed(&mut self, target: Duration) {
        self.state = TimerState::Armed;
        self.target = target;
        self.started_at = None;
    }

    fn set_running(&mut self, target: Duration, now: Instant) {
        self.state = TimerState::Running;
        self.target = target;
        self.started_at = Some(now);
    }

    /// `armTimer`/`handleTimerArm` (design Appendix C `arm(d)` rows).
    pub fn arm(
        &mut self,
        duration_secs: i64,
        actual_running: bool,
        now: Instant,
    ) -> Result<bool, TimerError> {
        let target = checked_target(duration_secs)?;
        let before = self.visible();
        match self.state {
            TimerState::Idle => {
                if actual_running {
                    self.set_running(target, now);
                } else {
                    self.set_armed(target);
                }
            }
            TimerState::Armed => {
                if actual_running {
                    self.set_running(target, now);
                } else {
                    self.set_armed(target);
                }
            }
            TimerState::Running => self.set_running(target, now),
            TimerState::Expired => {
                if actual_running {
                    // Cancel the committed stop and restart the countdown.
                    self.set_running(target, now);
                } else {
                    self.reset_idle(false);
                    self.set_armed(target);
                }
            }
        }
        self.default_suppressed = false;
        Ok(self.visible() != before)
    }

    /// `clearTimer` via `timer.clear` (design Appendix C `clear` rows).
    ///
    /// Always sets `default_suppressed = true`; returns whether the visible
    /// status changed (R33: notify only on a visible change).
    pub fn clear(&mut self) -> bool {
        let before = self.visible();
        self.reset_idle(true);
        self.visible() != before
    }

    /// `egress.start` timer handling (design Appendix C `start(...)` rows).
    ///
    /// `duration_secs`: `Some(0)`/`None` means no explicit duration. A negative
    /// value is rejected before any transition; a positive value must be in
    /// `[1,604800]`. When an explicit duration is supplied it is applied with
    /// `arm` semantics *first*, then the caller sets desired running.
    pub fn start(
        &mut self,
        duration_secs: Option<i64>,
        actual_running: bool,
        now: Instant,
    ) -> Result<bool, TimerError> {
        match duration_secs {
            Some(d) if d < 0 => Err(TimerError::Negative(d)),
            Some(0) | None => Ok(self.start_without_duration(actual_running, now)),
            Some(d) => self.arm(d, actual_running, now),
        }
    }

    fn start_without_duration(&mut self, actual_running: bool, now: Instant) -> bool {
        let before = self.visible();
        // An explicit start always clears default suppression.
        self.default_suppressed = false;
        match self.state {
            TimerState::Idle => {
                if actual_running && !self.default_target.is_zero() {
                    let target = self.default_target;
                    self.set_running(target, now);
                }
            }
            TimerState::Armed => {
                if actual_running {
                    let target = self.target;
                    self.set_running(target, now);
                }
            }
            TimerState::Running => {}
            TimerState::Expired => {
                // Step 2 of start resets expired to idle; then the default rule.
                self.reset_idle(false);
                if actual_running && !self.default_target.is_zero() {
                    let target = self.default_target;
                    self.set_running(target, now);
                }
            }
        }
        self.visible() != before
    }

    /// `egress.stop` / `clearTimer` semantics (design Appendix C `stop` rows).
    pub fn stop(&mut self) -> bool {
        let before = self.visible();
        self.reset_idle(false);
        self.visible() != before
    }

    /// `onActual(actual=running)` (design Appendix C `actual=running` rows).
    pub fn on_actual_running(&mut self, now: Instant) -> bool {
        let before = self.visible();
        match self.state {
            TimerState::Idle => {
                if !self.default_target.is_zero() && !self.default_suppressed {
                    let target = self.default_target;
                    self.set_running(target, now);
                }
            }
            TimerState::Armed => {
                let target = self.target;
                self.set_running(target, now);
            }
            // Running is already running; Expired stays sticky by design.
            TimerState::Running | TimerState::Expired => {}
        }
        self.visible() != before
    }

    /// `onActual(actual=stopped)` (design Appendix C `actual=stopped` rows).
    ///
    /// `running`/`armed`/`idle` do not change automatically; only `expired`
    /// closes to `idle`.
    pub fn on_actual_stopped(&mut self) -> bool {
        let before = self.visible();
        if self.state == TimerState::Expired {
            self.reset_idle(false);
        }
        self.visible() != before
    }

    /// Reconcile tick, evaluated at the top of each pass (design §3.7, §6.4).
    pub fn tick(&mut self, actual_running: bool, now: Instant) -> TickOutcome {
        match self.state {
            TimerState::Running => {
                let started = match self.started_at {
                    Some(started) => started,
                    None => {
                        // Defensive: an unstarted running timer cannot be
                        // trusted; expire immediately and request a stop.
                        self.state = TimerState::Expired;
                        return self.expire_outcome(actual_running, false);
                    }
                };
                let elapsed = now.saturating_duration_since(started);
                if elapsed >= self.target {
                    self.state = TimerState::Expired;
                    let changed = true;
                    let settled_idle = if actual_running {
                        false
                    } else {
                        self.reset_idle(false);
                        true
                    };
                    TickOutcome {
                        changed,
                        expired: true,
                        stop_egress: true,
                        settled_idle,
                    }
                } else {
                    TickOutcome::default()
                }
            }
            TimerState::Expired => self.expire_outcome(actual_running, false),
            TimerState::Idle | TimerState::Armed => TickOutcome::default(),
        }
    }

    /// Expired is sticky while actual is running; it closes to idle once actual
    /// has stopped. Always requests desired stop.
    fn expire_outcome(&mut self, actual_running: bool, changed: bool) -> TickOutcome {
        let settled_idle = if actual_running {
            false
        } else {
            self.reset_idle(false);
            true
        };
        TickOutcome {
            changed: changed || settled_idle,
            expired: changed,
            stop_egress: true,
            settled_idle,
        }
    }

    /// `targetSec` for the wire (design §3.7).
    pub fn target_sec(&self) -> i64 {
        match self.state {
            TimerState::Idle => 0,
            TimerState::Armed | TimerState::Running | TimerState::Expired => {
                self.target.as_secs() as i64
            }
        }
    }

    /// `remainingSec` for the wire, recomputed from the monotonic clock.
    pub fn remaining_sec(&self, now: Instant) -> i64 {
        match self.state {
            TimerState::Idle | TimerState::Expired => 0,
            TimerState::Armed => self.target.as_secs() as i64,
            TimerState::Running => match self.started_at {
                None => 0,
                Some(started) => {
                    let target_ms = self.target.as_millis() as i128;
                    let elapsed_ms = now.saturating_duration_since(started).as_millis() as i128;
                    let remaining_ms = (target_ms - elapsed_ms).max(0);
                    (remaining_ms / 1000) as i64
                }
            },
        }
    }

    /// Capture the fields needed to serialize the wire timer later.
    pub fn snapshot(&self) -> TimerSnapshot {
        TimerSnapshot {
            state: self.state,
            target: self.target,
            started_at: self.started_at,
        }
    }
}

/// A point-in-time timer snapshot whose `remainingSec` is computed at
/// serialization, never stored (design §3.2, R6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerSnapshot {
    pub state: TimerState,
    pub target: Duration,
    pub started_at: Option<Instant>,
}

impl TimerSnapshot {
    /// Deterministic `remainingSec` for tests and callers that already have a
    /// monotonic instant.
    pub fn remaining_sec(&self, now: Instant) -> i64 {
        match self.state {
            TimerState::Idle | TimerState::Expired => 0,
            TimerState::Armed => self.target.as_secs() as i64,
            TimerState::Running => match self.started_at {
                None => 0,
                Some(started) => {
                    let target_ms = self.target.as_millis() as i128;
                    let elapsed_ms = now.saturating_duration_since(started).as_millis() as i128;
                    ((target_ms - elapsed_ms).max(0) / 1000) as i64
                }
            },
        }
    }

    pub fn target_sec(&self) -> i64 {
        match self.state {
            TimerState::Idle => 0,
            TimerState::Armed | TimerState::Running | TimerState::Expired => {
                self.target.as_secs() as i64
            }
        }
    }
}

impl Serialize for TimerSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut status = serializer.serialize_struct("timer", 3)?;
        status.serialize_field("state", &self.state)?;
        status.serialize_field("targetSec", &self.target_sec())?;
        let remaining = self.remaining_sec(Instant::now());
        status.serialize_field("remainingSec", &remaining)?;
        status.end()
    }
}

/// Validate an explicit whole-second arm target.
fn checked_target(duration_secs: i64) -> Result<Duration, TimerError> {
    if !(MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&duration_secs) {
        return Err(TimerError::OutOfRange(duration_secs));
    }
    Ok(Duration::from_secs(duration_secs as u64))
}
