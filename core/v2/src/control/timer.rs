//! Timer state machine — a port of the v1 controller's timer onto **media
//! time**.
//!
//! The authoritative transition table is design Appendix C. This module keeps
//! *only* the timer; desired-egress state lives in
//! [`super::state::ControllerState`] and is driven by the results returned
//! here.
//!
//! The countdown is measured in output media time, never wall time: the media
//! thread publishes the latest video PTS and the latched anchor/deadline into
//! a [`MediaTimerClock`], and [`TimerModel::remaining_sec`] derives the
//! displayed value from that shared state. A timer that has not yet latched an
//! anchor (media not flowing yet) shows the full target; when media stops the
//! published PTS stops advancing, so the remaining value freezes.

use std::fmt;
use std::time::Duration;

use serde::ser::{SerializeStruct, Serializer};
use serde::Serialize;

use crate::media::timer_clock::{MediaTimerClock, TIMER_TICKS_PER_SECOND};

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

/// The timer model. Owned by the single control thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerModel {
    pub state: TimerState,
    /// Target in 90 kHz media ticks.
    pub target_ticks: i64,
    pub default_target_ticks: i64,
    pub default_suppressed: bool,
    /// The program generation the control thread last published. The media
    /// anchor is authoritative only when its generation matches this.
    pub generation: u64,
}

impl TimerModel {
    /// Seed from `STREAM_TARGET_DURATION` (design §3.7, §4.6): a positive
    /// default starts `armed`, otherwise `idle`.
    pub fn new(default_target: Duration) -> Self {
        let default_ticks = duration_ticks(default_target);
        let (state, target_ticks) = if default_ticks == 0 {
            (TimerState::Idle, 0)
        } else {
            (TimerState::Armed, default_ticks)
        };
        Self {
            state,
            target_ticks,
            default_target_ticks: default_ticks,
            default_suppressed: false,
            generation: 0,
        }
    }

    /// Visible status fields used to decide whether a snapshot must be pushed.
    fn visible(&self) -> (TimerState, i64) {
        (self.state, self.target_ticks)
    }

    fn reset_idle(&mut self, suppressed: bool) {
        self.state = TimerState::Idle;
        self.target_ticks = 0;
        self.default_suppressed = suppressed;
    }

    fn set_armed(&mut self, target_ticks: i64) {
        self.state = TimerState::Armed;
        self.target_ticks = target_ticks;
    }

    fn set_running(&mut self, target_ticks: i64) {
        self.state = TimerState::Running;
        self.target_ticks = target_ticks;
    }

    /// `armTimer`/`handleTimerArm` (design Appendix C `arm(d)` rows).
    pub fn arm(&mut self, duration_secs: i64, actual_running: bool) -> Result<bool, TimerError> {
        let target_ticks = checked_target(duration_secs)?;
        let before = self.visible();
        match self.state {
            TimerState::Idle | TimerState::Armed => {
                if actual_running {
                    self.set_running(target_ticks);
                } else {
                    self.set_armed(target_ticks);
                }
            }
            TimerState::Running => self.set_running(target_ticks),
            TimerState::Expired => {
                if actual_running {
                    // Cancel the committed stop and restart the countdown.
                    self.set_running(target_ticks);
                } else {
                    self.reset_idle(false);
                    self.set_armed(target_ticks);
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
    ) -> Result<bool, TimerError> {
        match duration_secs {
            Some(d) if d < 0 => Err(TimerError::Negative(d)),
            Some(0) | None => Ok(self.start_without_duration(actual_running)),
            Some(d) => self.arm(d, actual_running),
        }
    }

    fn start_without_duration(&mut self, actual_running: bool) -> bool {
        let before = self.visible();
        // An explicit start always clears default suppression.
        self.default_suppressed = false;
        match self.state {
            TimerState::Idle => {
                if actual_running && self.default_target_ticks != 0 {
                    self.set_running(self.default_target_ticks);
                }
            }
            TimerState::Armed => {
                if actual_running {
                    self.set_running(self.target_ticks);
                }
            }
            TimerState::Running => {}
            TimerState::Expired => {
                // Step 2 of start resets expired to idle; then the default rule.
                self.reset_idle(false);
                if actual_running && self.default_target_ticks != 0 {
                    self.set_running(self.default_target_ticks);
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
    pub fn on_actual_running(&mut self) -> bool {
        let before = self.visible();
        match self.state {
            TimerState::Idle => {
                if self.default_target_ticks != 0 && !self.default_suppressed {
                    self.set_running(self.default_target_ticks);
                }
            }
            TimerState::Armed => {
                let target = self.target_ticks;
                self.set_running(target);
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

    /// Commit a media-time expiry for `generation`.
    ///
    /// This is called **only** from the scheduler's terminal `TimerExpired`
    /// event, never from a periodic tick: the media thread is the single
    /// expiry authority. A stale generation is ignored so a late event cannot
    /// expire a newer timer.
    pub fn expire(&mut self, generation: u64) -> bool {
        if self.state != TimerState::Running || generation != self.generation {
            return false;
        }
        self.state = TimerState::Expired;
        true
    }

    /// `targetSec` for the wire (design §3.7).
    pub fn target_sec(&self) -> i64 {
        match self.state {
            TimerState::Idle => 0,
            TimerState::Armed | TimerState::Running | TimerState::Expired => {
                self.target_ticks / TIMER_TICKS_PER_SECOND
            }
        }
    }

    /// `remainingSec` for the wire, derived from published media ticks.
    ///
    /// A running timer that has not latched an anchor yet (media not flowing)
    /// shows the full target. Once the media thread latches, the value is the
    /// published deadline minus the published PTS, floored to whole seconds.
    pub fn remaining_sec(&self, clock: &MediaTimerClock) -> i64 {
        match self.state {
            TimerState::Idle | TimerState::Expired => 0,
            TimerState::Armed => self.target_sec(),
            TimerState::Running => {
                let media = clock.state_snapshot();
                let anchored = self.generation != 0
                    && media.anchor_generation == self.generation
                    && media.deadline_pts > media.anchor_pts;
                if !anchored {
                    return self.target_sec();
                }
                (media.deadline_pts - media.media_pts).max(0) / TIMER_TICKS_PER_SECOND
            }
        }
    }

    /// Capture the wire timer with its `remainingSec` computed once.
    pub fn snapshot(&self, clock: &MediaTimerClock) -> TimerSnapshot {
        TimerSnapshot {
            state: self.state,
            target_sec: self.target_sec(),
            remaining_sec: self.remaining_sec(clock),
        }
    }
}

/// A point-in-time timer snapshot. `remainingSec` is computed by the control
/// thread from the shared media clock and stored, so serialization never reads
/// a wall clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerSnapshot {
    pub state: TimerState,
    pub target_sec: i64,
    pub remaining_sec: i64,
}

impl Serialize for TimerSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut status = serializer.serialize_struct("timer", 3)?;
        status.serialize_field("state", &self.state)?;
        status.serialize_field("targetSec", &self.target_sec)?;
        status.serialize_field("remainingSec", &self.remaining_sec)?;
        status.end()
    }
}

/// Convert a duration to whole 90 kHz ticks.
fn duration_ticks(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis())
        .unwrap_or(i64::MAX)
        .saturating_mul(TIMER_TICKS_PER_SECOND / 1_000)
}

/// Validate an explicit whole-second arm target and convert to ticks.
fn checked_target(duration_secs: i64) -> Result<i64, TimerError> {
    if !(MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&duration_secs) {
        return Err(TimerError::OutOfRange(duration_secs));
    }
    Ok(duration_secs.saturating_mul(TIMER_TICKS_PER_SECOND))
}
