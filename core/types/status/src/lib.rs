use std::fmt;

use serde::{Deserialize, Serialize};
use strimserver_path_types::PathsStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StageState {
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct StageStatus {
    pub desired: StageState,
    pub actual: StageState,
}

impl StageStatus {
    pub const STOPPED: StageStatus = StageStatus {
        desired: StageState::Stopped,
        actual: StageState::Stopped,
    };

    pub fn from_bools(desired_running: bool, actual_running: bool) -> Self {
        Self {
            desired: stage_state(desired_running),
            actual: stage_state(actual_running),
        }
    }
}

fn stage_state(running: bool) -> StageState {
    if running {
        StageState::Running
    } else {
        StageState::Stopped
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EgressStageStatus {
    pub desired: StageState,
    pub actual: StageState,
    #[serde(rename = "restartCount")]
    pub restart_count: i64,
    #[serde(rename = "lastError")]
    pub last_error: Option<String>,
    #[serde(rename = "lastExit")]
    pub last_exit: Option<String>,
    #[serde(rename = "droppedFrames")]
    pub dropped_frames: i64,
    #[serde(rename = "reconnectCount")]
    pub reconnect_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct StagesStatus {
    pub mediamtx: StageStatus,
    pub normalize: StageStatus,
    pub scale_and_egress: StageStatus,
    pub single_stage_egress: EgressStageStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct StatusSnapshot {
    pub paths: PathsStatus,
    pub stages: StagesStatus,
    pub timer: TimerSnapshot,
    pub health: HealthSnapshot,
    #[serde(rename = "instanceIdle")]
    pub instance_idle: InstanceIdleSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimerState {
    Idle,
    Armed,
    Running,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSnapshot {
    pub state: TimerState,
    pub target_sec: i64,
    pub remaining_sec: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceIdleSnapshot {
    pub state: IdleState,
    pub remaining_sec: i64,
    pub idle_sec: i64,
    pub grace_remaining_sec: i64,
    pub warn_after_sec: i64,
    pub terminate_after_sec: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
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
            detail: Some(detail.into()),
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
            detail: Some(detail.into()),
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
        Some(detail) => format!("\"{}\"", json_escape(detail)),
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
