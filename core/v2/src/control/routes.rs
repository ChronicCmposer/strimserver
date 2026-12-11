//! Route resolution and request-body decoding (design §3.1–§3.6, §6.2).
//!
//! The wire semantics live here so [`super::http`] stays a transport loop:
//! method/path routing, the frozen `/control` and `/event` bodies, and the
//! `(component, action)` dispatch table (design §3.3).

use serde::Deserialize;

use super::{CommandError, ControlAction};

/// The six known routes (design §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Status,
    Control,
    Event,
    Subscribe,
    Healthz,
    Metrics,
    Telemetry,
}

/// Result of matching a method+path pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Route(Route),
    MethodNotAllowed,
    NotFound,
}

/// Resolve an exact path; a known path with the wrong method is 405 (not 404).
pub fn resolve(method: &str, path: &str) -> Resolution {
    let (route, expected) = match path {
        "/status" => (Route::Status, "GET"),
        "/control" => (Route::Control, "POST"),
        "/event" => (Route::Event, "POST"),
        "/subscribe" => (Route::Subscribe, "GET"),
        "/healthz" => (Route::Healthz, "GET"),
        "/metrics" => (Route::Metrics, "GET"),
        "/telemetry" => (Route::Telemetry, "GET"),
        _ => return Resolution::NotFound,
    };
    if method == expected {
        Resolution::Route(route)
    } else {
        Resolution::MethodNotAllowed
    }
}

/// `POST /control` body (design §3.3). `durationSec` is optional and never part
/// of the route key.
#[derive(Debug, Clone, Deserialize)]
pub struct ControlRequest {
    pub component: String,
    pub action: String,
    #[serde(default, rename = "durationSec")]
    pub duration_secs: Option<i64>,
}

/// `POST /event` body (design §3.5).
#[derive(Debug, Clone, Deserialize)]
pub struct EventRequest {
    pub path: String,
    pub status: String,
}

/// Decode `/control` and translate `(component, action)` into a command.
pub fn decode_control(body: &[u8]) -> Result<ControlAction, CommandError> {
    let request: ControlRequest = decode_json(body)?;
    match (request.component.as_str(), request.action.as_str()) {
        ("egress", "start") => Ok(ControlAction::EgressStart {
            duration_secs: request.duration_secs,
        }),
        ("egress", "stop") => Ok(ControlAction::EgressStop),
        ("timer", "arm") => Ok(ControlAction::TimerArm {
            // A missing duration is 0, which the timer rejects as out of range
            // with the v1 400 text (design §3.3).
            duration_secs: request.duration_secs.unwrap_or(0),
        }),
        ("timer", "clear") => Ok(ControlAction::TimerClear),
        (component, action) => Err(CommandError::NotImplemented(format!(
            "control not implemented: {component}.{action}"
        ))),
    }
}

/// Decode `/event` and validate its domain without mutating anything.
///
/// Invalid values map to 500 (design §3.5), matching v1 `handlePathEvent`.
pub fn decode_event(body: &[u8]) -> Result<EventRequest, CommandError> {
    let request: EventRequest = decode_json(body)?;
    match request.path.as_str() {
        "ingress0" | "normalized" => {}
        other => {
            return Err(CommandError::Internal(format!(
                "invalid path: {other}"
            )))
        }
    }
    match request.status.as_str() {
        "unknown" | "ready" | "not-ready" => {}
        other => {
            return Err(CommandError::Internal(format!(
                "invalid status: {other}"
            )))
        }
    }
    Ok(request)
}

fn decode_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, CommandError> {
    serde_json::from_slice(body).map_err(|error| {
        CommandError::BadRequest(format!(
            "bad json: {}",
            crate::logging::redact_error(&error.to_string())
        ))
    })
}
