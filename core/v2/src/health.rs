//! Health domain: readiness status, the fixed reason enum, and the snapshot
//! embedded in `GET /healthz` and `GET /status.health`.
//!
//! Binding semantics are design §3.6 (canonical), §3.2 (the `/status.health`
//! object), and §12.3:
//!
//! - `status ∈ {starting, ok, degraded, failed}`;
//! - `/healthz` is `200 ok\n` only when every readiness gate passed; otherwise
//!   `503` with `{"status","reason","detail"}`;
//! - `degraded` means the pipeline is restarting/backing off, RTMP is
//!   disconnected, or drops are sustained while the server still serves;
//! - `detail` is redacted before it is stored or serialized.

use std::fmt;

use serde::Serialize;

/// The canonical health status domain (design §3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Starting,
    Ok,
    Degraded,
    Failed,
}

impl HealthStatus {
    /// Wire string for the status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }

}

impl fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The eight canonical health reasons (design §3.6, R31).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthReason {
    Starting,
    ControlNotListening,
    GpuInitFailed,
    NvencInitFailed,
    CuvidInitFailed,
    SrtBindFailed,
    SupervisorFailed,
    ShuttingDown,
}

impl HealthReason {
    /// Wire string for the reason.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::ControlNotListening => "control_not_listening",
            Self::GpuInitFailed => "gpu_init_failed",
            Self::NvencInitFailed => "nvenc_init_failed",
            Self::CuvidInitFailed => "cuvid_init_failed",
            Self::SrtBindFailed => "srt_bind_failed",
            Self::SupervisorFailed => "supervisor_failed",
            Self::ShuttingDown => "shutting_down",
        }
    }

}

impl fmt::Display for HealthReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `health.supervisor` domain (design §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SupervisorHealth {
    Starting,
    Healthy,
    Degraded,
    Failed,
}

impl SupervisorHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for SupervisorHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Project the supervisor's authoritative state onto the public health domain.
///
/// Keeping this a total mapping (rather than testing only for `Failed` at the
/// control seam) means a `Degraded`/`Starting` supervisor can never be reported
/// as `ok`.
impl From<crate::supervisor::task::SupervisorState> for SupervisorHealth {
    fn from(state: crate::supervisor::task::SupervisorState) -> Self {
        use crate::supervisor::task::SupervisorState;
        match state {
            SupervisorState::Starting => Self::Starting,
            SupervisorState::Healthy => Self::Healthy,
            SupervisorState::Degraded => Self::Degraded,
            SupervisorState::Failed => Self::Failed,
        }
    }
}

/// `health.gpu` domain (design §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuHealth {
    Ok,
    Software,
    Failed,
}

impl GpuHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Software => "software",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for GpuHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `health.srt` domain (design §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SrtHealth {
    Listening,
    Failed,
}

impl SrtHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for SrtHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `health.control` domain (design §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ControlHealth {
    Listening,
    Failed,
}

impl ControlHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for ControlHealth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One immutable readiness snapshot.
///
/// `detail` is private so an error string cannot enter the snapshot without
/// passing [`crate::logging::redact_error`]; both serializers re-apply the
/// redactor as defense in depth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthSnapshot {
    pub status: HealthStatus,
    pub supervisor: SupervisorHealth,
    pub gpu: GpuHealth,
    pub srt: SrtHealth,
    pub control: ControlHealth,
    pub reason: Option<HealthReason>,
    #[serde(skip)]
    detail: Option<String>,
}

impl HealthSnapshot {
    /// Initial state: nothing is ready, so `/healthz` is 503 `starting`.
    pub fn starting() -> Self {
        Self {
            status: HealthStatus::Starting,
            supervisor: SupervisorHealth::Starting,
            gpu: GpuHealth::Ok,
            srt: SrtHealth::Listening,
            control: ControlHealth::Listening,
            reason: Some(HealthReason::Starting),
            detail: None,
        }
    }

    /// Ready state: every probe/listener gate passed.
    pub fn ok(gpu: GpuHealth, srt: SrtHealth, control: ControlHealth) -> Self {
        Self {
            status: HealthStatus::Ok,
            supervisor: SupervisorHealth::Healthy,
            gpu,
            srt,
            control,
            reason: None,
            detail: None,
        }
    }

    /// Degraded while still serving (design §12.3): pipeline restart/backoff,
    /// RTMP disconnected, or sustained drops. The caller can refine component
    /// states through the public fields.
    pub fn degraded(reason: HealthReason, detail: impl Into<String>) -> Self {
        Self {
            status: HealthStatus::Degraded,
            supervisor: SupervisorHealth::Degraded,
            gpu: GpuHealth::Ok,
            srt: SrtHealth::Listening,
            control: ControlHealth::Listening,
            reason: Some(reason),
            detail: Some(crate::logging::redact_error(&detail.into())),
        }
    }

    /// Failed readiness, with the component that caused the failure marked.
    pub fn failed(reason: HealthReason, detail: impl Into<String>) -> Self {
        let gpu = match reason {
            HealthReason::GpuInitFailed
            | HealthReason::NvencInitFailed
            | HealthReason::CuvidInitFailed => GpuHealth::Failed,
            _ => GpuHealth::Ok,
        };
        let srt = match reason {
            HealthReason::SrtBindFailed => SrtHealth::Failed,
            _ => SrtHealth::Listening,
        };
        let control = match reason {
            HealthReason::ControlNotListening => ControlHealth::Failed,
            _ => ControlHealth::Listening,
        };
        Self {
            status: HealthStatus::Failed,
            supervisor: SupervisorHealth::Failed,
            gpu,
            srt,
            control,
            reason: Some(reason),
            detail: Some(crate::logging::redact_error(&detail.into())),
        }
    }

    /// Replace all component states.
    pub fn with_components(
        mut self,
        supervisor: SupervisorHealth,
        gpu: GpuHealth,
        srt: SrtHealth,
        control: ControlHealth,
    ) -> Self {
        self.supervisor = supervisor;
        self.gpu = gpu;
        self.srt = srt;
        self.control = control;
        self
    }

    /// Redacted failure detail, if any.
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// True only when `/healthz` should return 200 (`status == ok`).
    pub fn is_ready(&self) -> bool {
        self.status == HealthStatus::Ok
    }

    /// HTTP status for the readiness endpoint: 200 for `ok`, else 503.
    pub fn http_status(&self) -> u16 {
        if self.is_ready() { 200 } else { 503 }
    }

    /// `/healthz` response body: literal `ok\n` or the §3.6 JSON object.
    pub fn healthz_body(&self) -> String {
        if self.is_ready() {
            "ok\n".to_owned()
        } else {
            self.to_healthz_json()
        }
    }

    /// `/healthz` 503 body: `{"status","reason","detail"}` (design §3.6).
    pub fn to_healthz_json(&self) -> String {
        format!(
            "{{\"status\":\"{}\",\"reason\":{},\"detail\":{}}}",
            self.status.as_str(),
            reason_json(self.reason),
            detail_json(self.detail.as_deref()),
        )
    }

}

impl Default for HealthSnapshot {
    fn default() -> Self {
        Self::starting()
    }
}

fn reason_json(reason: Option<HealthReason>) -> String {
    match reason {
        Some(reason) => format!("\"{}\"", reason.as_str()),
        None => "null".to_owned(),
    }
}

fn detail_json(detail: Option<&str>) -> String {
    match detail {
        Some(detail) => {
            let redacted = crate::logging::redact_error(detail);
            format!("\"{}\"", json_escape(&redacted))
        }
        None => "null".to_owned(),
    }
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character <= '\u{1f}' => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::task::SupervisorState;

    #[test]
    fn supervisor_state_maps_to_every_health_variant() {
        // The control seam projects every authoritative supervisor state, not
        // just `Failed`; a degraded/starting supervisor must never be `ok`.
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Starting),
            SupervisorHealth::Starting
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Healthy),
            SupervisorHealth::Healthy
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Degraded),
            SupervisorHealth::Degraded
        );
        assert_eq!(
            SupervisorHealth::from(SupervisorState::Failed),
            SupervisorHealth::Failed
        );
    }
}
