use std::fmt;
use std::time::Duration;

use serde::ser::{SerializeStruct, Serializer};
use serde::Serialize;

use crate::media::timer_clock::{MediaTimerClock, TIMER_TICKS_PER_SECOND};

pub const MIN_TIMER_SECS: i64 = 1;
pub const MAX_TIMER_SECS: i64 = 604_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimerState {
    Idle,
    Armed,
    Running,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerError {
    Negative(i64),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerModel {
    pub state: TimerState,
    pub target_ticks: i64,
    pub default_target_ticks: i64,
    pub default_suppressed: bool,
    pub generation: u64,
}

impl TimerModel {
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

    pub fn clear(&mut self) -> bool {
        let before = self.visible();
        self.reset_idle(true);
        self.visible() != before
    }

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
                self.reset_idle(false);
                if actual_running && self.default_target_ticks != 0 {
                    self.set_running(self.default_target_ticks);
                }
            }
        }
        self.visible() != before
    }

    pub fn stop(&mut self) -> bool {
        let before = self.visible();
        self.reset_idle(false);
        self.visible() != before
    }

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
            TimerState::Running | TimerState::Expired => {}
        }
        self.visible() != before
    }

    pub fn on_actual_stopped(&mut self) -> bool {
        let before = self.visible();
        if self.state == TimerState::Expired {
            self.reset_idle(false);
        }
        self.visible() != before
    }

    pub fn expire(&mut self, generation: u64) -> bool {
        if self.state != TimerState::Running || generation != self.generation {
            return false;
        }
        self.state = TimerState::Expired;
        true
    }

    pub fn target_sec(&self) -> i64 {
        match self.state {
            TimerState::Idle => 0,
            TimerState::Armed | TimerState::Running | TimerState::Expired => {
                self.target_ticks / TIMER_TICKS_PER_SECOND
            }
        }
    }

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

    pub fn snapshot(&self, clock: &MediaTimerClock) -> TimerSnapshot {
        TimerSnapshot {
            state: self.state,
            target_sec: self.target_sec(),
            remaining_sec: self.remaining_sec(clock),
        }
    }
}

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

fn duration_ticks(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis())
        .unwrap_or(i64::MAX)
        .saturating_mul(TIMER_TICKS_PER_SECOND / 1_000)
}

fn checked_target(duration_secs: i64) -> Result<i64, TimerError> {
    if !(MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&duration_secs) {
        return Err(TimerError::OutOfRange(duration_secs));
    }
    Ok(duration_secs.saturating_mul(TIMER_TICKS_PER_SECOND))
}
