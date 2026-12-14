use std::fmt;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Starting,
    Ok,
    Degraded,
    Failed,
}

impl HealthStatus {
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

    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    pub fn is_ready(&self) -> bool {
        self.status == HealthStatus::Ok
    }

    pub fn http_status(&self) -> u16 {
        if self.is_ready() { 200 } else { 503 }
    }

    pub fn healthz_body(&self) -> String {
        if self.is_ready() {
            "ok\n".to_owned()
        } else {
            self.to_healthz_json()
        }
    }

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
