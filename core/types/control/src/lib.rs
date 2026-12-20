use std::fmt;

use serde::{Deserialize, Serialize};

pub const MIN_TIMER_SECS: i64 = 1;
pub const MAX_TIMER_SECS: i64 = 604_800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    BadRequest(String),
    NotImplemented(String),
    Internal(String),
    Unavailable(String),
}

impl CommandError {
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::NotImplemented(_) | Self::Internal(_) => 500,
            Self::Unavailable(_) => 503,
        }
    }

    pub fn body(&self) -> String {
        let message = match self {
            Self::BadRequest(message)
            | Self::NotImplemented(message)
            | Self::Internal(message)
            | Self::Unavailable(message) => message,
        };
        format!("{message}\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlAction {
    EgressStart { duration_secs: Option<i64> },
    EgressStop,
    TimerArm { duration_secs: i64 },
    TimerClear,
    Terminate,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ControlRequest {
    pub component: String,
    pub action: String,
    #[serde(
        default,
        rename = "durationSec",
        skip_serializing_if = "Option::is_none"
    )]
    pub duration_secs: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EventRequest {
    pub path: String,
    pub status: String,
}
