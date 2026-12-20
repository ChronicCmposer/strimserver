use serde_json::{Map, Value, json};
use strimserver_control_types::{ControlRequest, MAX_TIMER_SECS, MIN_TIMER_SECS};
use strimserver_status_types::{StageState, StatusSnapshot, TimerState as SharedTimerState};

use super::{Tool, ToolResult, require_object};
use crate::curl::TransportKind;
use crate::strimserver::{ClientError, ErrorClass, StrimserverClient};

const STATUS_TOOL: &str = "strimserver_status";
const ARM_TOOL: &str = "strimserver_timer_arm";
const CLEAR_TOOL: &str = "strimserver_timer_clear";
const EGRESS_START_TOOL: &str = "strimserver_egress_start";
const TERMINATE_TOOL: &str = "strimserver_terminate";

const INVALID_STATUS_PREFIX: &str = "controller returned an invalid status response: ";

const STATUS_DESCRIPTION: &str = "Read the strimserver controller's /status response and return it as JSON, including paths, stages, timer, health, and instanceIdle. The controller is authoritative: never estimate or guess the countdown from wall-clock time; always call this tool for the current value. A transport failure means the controller is unreachable; an HTTP, decode, or response-shape failure is a controller error, not an unreachable host. This tool never throws.";

const ARM_DESCRIPTION: &str = "Set the timer target to durationSec seconds (1..604800). Arming does NOT start a stopped stream — it only sets the target; the timer counts down only once egress is running. Arming while a timer is running restarts the countdown from the new target. If the timer is expired but egress is still running, arming cancels the committed stop and counts down from now. If egress is stopped, arming just sets the target and waits. To stream for N seconds starting from a stopped stream, use strimserver_egress_start with durationSec instead. The controller enforces the deadline.";

const CLEAR_DESCRIPTION: &str = "Clear the timer target. Idempotent: clearing when no timer is set is a no-op success. Clearing does not resume egress and does not cancel an already-committed stop. Because this is an explicit clear, it suppresses the environment-default auto-arm until an explicit arm, an explicit egress start, or an egress stop from another client.";

const EGRESS_START_DESCRIPTION: &str = "Start egress. With durationSec, first GET /status as a preflight, and only when the timer carries a string state send a single atomic POST /control that arms and starts egress — do not also call strimserver_timer_arm. An absent timer means the controller predates the timer wire (version mismatch): use a plain start or upgrade the controller. A present-but-malformed timer is reported as a malformed-timer error. Without durationSec it is a plain start with no preflight. Starting egress is consequential because there is no stop tool.";

const TERMINATE_DESCRIPTION: &str = "Request termination of this strimserver EC2 instance. This is irreversible: it stops all streaming and terminates the instance using the same self-termination path as idle auto-termination. Use only when the user explicitly requests instance termination.";

const EGRESS_STAGE_NAMES: [&str; 2] = ["scale_and_egress", "single_stage_egress"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerStateView {
    Idle,
    Armed,
    Running,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawTimerKind {
    Absent,
    Invalid,
    Missing,
    NonString,
    String,
}

impl RawTimerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Invalid => "invalid",
            Self::Missing => "missing",
            Self::NonString => "non-string",
            Self::String => "string",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTimerState {
    pub kind: RawTimerKind,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTimer {
    pub state: TimerStateView,
    pub target_sec: i64,
    pub remaining_sec: i64,
    pub present: bool,
    pub raw_state: RawTimerState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressState {
    Running,
    Starting,
    Stopping,
    Stopped,
    Unknown,
}

impl EgressState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Running => 0,
            Self::Starting => 1,
            Self::Stopping => 2,
            Self::Stopped => 3,
            Self::Unknown => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSummary {
    pub text: String,
    pub timer: NormalizedTimer,
}

pub fn normalize_timer(status: &Value) -> NormalizedTimer {
    let Some(object) = status.as_object() else {
        return absent_timer();
    };
    let Some(raw_value) = object.get("timer") else {
        return absent_timer();
    };
    let Some(raw) = raw_value.as_object() else {
        return NormalizedTimer {
            state: TimerStateView::Unknown,
            target_sec: 0,
            remaining_sec: 0,
            present: true,
            raw_state: RawTimerState {
                kind: RawTimerKind::Invalid,
                value: None,
            },
        };
    };

    let (raw_state, state) = read_raw_timer_state(raw);
    let target_sec = to_sec(raw.get("targetSec"));
    let remaining_sec = clamp_remaining(state, to_sec(raw.get("remainingSec")), target_sec);

    NormalizedTimer {
        state,
        target_sec,
        remaining_sec,
        present: true,
        raw_state,
    }
}

fn absent_timer() -> NormalizedTimer {
    NormalizedTimer {
        state: TimerStateView::Idle,
        target_sec: 0,
        remaining_sec: 0,
        present: false,
        raw_state: RawTimerState {
            kind: RawTimerKind::Absent,
            value: None,
        },
    }
}

fn read_raw_timer_state(raw: &Map<String, Value>) -> (RawTimerState, TimerStateView) {
    let Some(value) = raw.get("state") else {
        return (
            RawTimerState {
                kind: RawTimerKind::Missing,
                value: None,
            },
            TimerStateView::Unknown,
        );
    };
    let Some(text) = value.as_str() else {
        return (
            RawTimerState {
                kind: RawTimerKind::NonString,
                value: None,
            },
            TimerStateView::Unknown,
        );
    };
    let state = match parse_known_state(text) {
        Some(SharedTimerState::Idle) => TimerStateView::Idle,
        Some(SharedTimerState::Armed) => TimerStateView::Armed,
        Some(SharedTimerState::Running) => TimerStateView::Running,
        Some(SharedTimerState::Expired) => TimerStateView::Expired,
        None => TimerStateView::Unknown,
    };
    (
        RawTimerState {
            kind: RawTimerKind::String,
            value: Some(text.to_owned()),
        },
        state,
    )
}

fn parse_known_state(value: &str) -> Option<SharedTimerState> {
    match value {
        "idle" => Some(SharedTimerState::Idle),
        "armed" => Some(SharedTimerState::Armed),
        "running" => Some(SharedTimerState::Running),
        "expired" => Some(SharedTimerState::Expired),
        _ => None,
    }
}

fn to_sec(value: Option<&Value>) -> i64 {
    let Some(value) = value else {
        return 0;
    };
    let Some(number) = value.as_f64() else {
        return 0;
    };
    if number.is_finite() && number >= 0.0 {
        number.trunc() as i64
    } else {
        0
    }
}

fn clamp_remaining(state: TimerStateView, remaining: i64, target: i64) -> i64 {
    match state {
        TimerStateView::Running | TimerStateView::Armed => remaining.clamp(0, target.max(0)),
        TimerStateView::Idle | TimerStateView::Expired => 0,
        TimerStateView::Unknown => remaining.max(0).min(target.max(0)),
    }
}

pub fn format_target(sec: i64) -> String {
    if sec <= 0 {
        return "0m".to_owned();
    }
    let hours = sec / 3600;
    let minutes = (sec % 3600) / 60;
    let seconds = sec % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
        parts.push(format!("{minutes:02}m"));
    } else if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 {
        if hours > 0 || minutes > 0 {
            parts.push(format!("{seconds:02}s"));
        } else {
            parts.push(format!("{seconds}s"));
        }
    }
    parts.join(" ")
}

pub fn format_countdown(sec: i64) -> String {
    let total = sec.max(0);
    if total >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            total / 3600,
            (total % 3600) / 60,
            total % 60
        )
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

pub fn sanitize_state(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for character in raw.chars() {
        match character {
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            value if (value as u32) < 0x20 => {
                escaped.push_str(&format!("\\x{:02X}", value as u32));
            }
            value => escaped.push(value),
        }
    }
    let mut units = 0usize;
    let mut truncated = String::new();
    let mut exceeded = false;
    for character in escaped.chars() {
        units += character.len_utf16();
        if units > 64 {
            exceeded = true;
            break;
        }
        truncated.push(character);
    }
    if exceeded {
        truncated.push('…');
    }
    truncated
}

fn parse_stage_state(value: &str) -> Option<StageState> {
    match value {
        "running" => Some(StageState::Running),
        "stopped" => Some(StageState::Stopped),
        _ => None,
    }
}

fn stage_egress_state(stage: Option<&Value>) -> EgressState {
    let Some(stage) = stage.and_then(Value::as_object) else {
        return EgressState::Unknown;
    };
    let (Some(desired_value), Some(actual_value)) = (stage.get("desired"), stage.get("actual"))
    else {
        return EgressState::Unknown;
    };
    let desired = desired_value.as_str().and_then(parse_stage_state);
    let actual = actual_value.as_str().and_then(parse_stage_state);
    let (Some(desired), Some(actual)) = (desired, actual) else {
        return EgressState::Unknown;
    };
    match (desired, actual) {
        (StageState::Running, StageState::Running) => EgressState::Running,
        (StageState::Running, StageState::Stopped) => EgressState::Starting,
        (StageState::Stopped, StageState::Running) => EgressState::Stopping,
        (StageState::Stopped, StageState::Stopped) => EgressState::Stopped,
    }
}

pub fn aggregate_egress(status: &Map<String, Value>) -> EgressState {
    let stages = status.get("stages").and_then(Value::as_object);
    let mut worst = EgressState::Unknown;
    for name in EGRESS_STAGE_NAMES {
        let candidate = stage_egress_state(stages.and_then(|map| map.get(name)));
        if candidate.priority() < worst.priority() {
            worst = candidate;
        }
    }
    worst
}

pub fn render_timer_line(timer: &NormalizedTimer) -> String {
    if timer.raw_state.kind == RawTimerKind::Absent {
        return "timer: idle (controller reports no timer)".to_owned();
    }
    match timer.state {
        TimerStateView::Idle => "timer: idle".to_owned(),
        TimerStateView::Armed => format!(
            "timer: armed, target {} (not counting until egress runs)",
            format_target(timer.target_sec)
        ),
        TimerStateView::Running => format!(
            "timer: running, {} remaining of {}",
            format_countdown(timer.remaining_sec),
            format_target(timer.target_sec)
        ),
        TimerStateView::Expired => format!(
            "timer: expired, stop committed (0:00 of {}); start egress to resume",
            format_target(timer.target_sec)
        ),
        TimerStateView::Unknown => render_unknown_timer_line(timer),
    }
}

fn render_unknown_timer_line(timer: &NormalizedTimer) -> String {
    let target = format!("target {}", format_target(timer.target_sec));
    match timer.raw_state.kind {
        RawTimerKind::String => format!(
            "timer: unknown (state=\"{}\"), {target}",
            sanitize_state(timer.raw_state.value.as_deref().unwrap_or(""))
        ),
        RawTimerKind::Missing => format!("timer: unknown (state=<missing>), {target}"),
        RawTimerKind::NonString => format!("timer: unknown (state=<non-string>), {target}"),
        _ => "timer: unknown (state=<invalid>)".to_owned(),
    }
}

pub fn render_status(status: &Value) -> Result<StatusSummary, String> {
    let Some(object) = status.as_object() else {
        return Err("status is not a JSON object".to_owned());
    };
    let Some(paths) = object.get("paths").and_then(Value::as_object) else {
        return Err("paths is not an object".to_owned());
    };
    let Some(stages) = object.get("stages").and_then(Value::as_object) else {
        return Err("stages is not an object".to_owned());
    };

    for (key, value) in paths {
        if !value.is_string() {
            return Err(format!("paths.{key} is not a string"));
        }
    }
    for (key, stage_value) in stages {
        let Some(stage) = stage_value.as_object() else {
            return Err(format!("stages.{key} is not an object"));
        };
        if !stage.get("actual").is_some_and(Value::is_string) {
            return Err(format!("stages.{key}.actual is not a string"));
        }
    }

    let timer = normalize_timer(status);
    let text = format!(
        "egress: {}\n{}",
        aggregate_egress(object).as_str(),
        render_timer_line(&timer)
    );
    Ok(StatusSummary { text, timer })
}

fn duration_schema() -> Value {
    json!({
        "type": "integer",
        "minimum": MIN_TIMER_SECS,
        "maximum": MAX_TIMER_SECS
    })
}

fn duration_parameters(required: bool) -> Value {
    if required {
        json!({
            "type": "object",
            "properties": {"durationSec": duration_schema()},
            "required": ["durationSec"]
        })
    } else {
        json!({
            "type": "object",
            "properties": {"durationSec": duration_schema()}
        })
    }
}

fn parse_duration_value(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if !number.is_finite()
        || number.fract() != 0.0
        || number < MIN_TIMER_SECS as f64
        || number > MAX_TIMER_SECS as f64
    {
        return None;
    }
    Some(number as i64)
}

fn required_duration(tool: &str, arguments: &Map<String, Value>) -> Result<i64, ToolResult> {
    let Some(value) = arguments.get("durationSec") else {
        return Err(ToolResult::error(
            tool,
            format!("{tool}: missing required argument durationSec"),
        ));
    };
    parse_duration_value(value).ok_or_else(|| {
        ToolResult::error(
            tool,
            format!("{tool}: durationSec must be an integer in [1, 604800]"),
        )
    })
}

fn optional_duration(
    tool: &str,
    arguments: &Map<String, Value>,
) -> Result<Option<i64>, ToolResult> {
    match arguments.get("durationSec") {
        None => Ok(None),
        Some(value) => match parse_duration_value(value) {
            Some(duration) => Ok(Some(duration)),
            None => Err(ToolResult::error(
                tool,
                format!("{tool}: durationSec must be an integer in [1, 604800]"),
            )),
        },
    }
}

fn fetch_status_with_retry(client: &StrimserverClient) -> Result<StatusSnapshot, ClientError> {
    match client.status() {
        Ok(snapshot) => Ok(snapshot),
        Err(error) => {
            let retryable = error.class == ErrorClass::Transport
                && matches!(
                    error.transport_kind,
                    Some(TransportKind::Timeout) | Some(TransportKind::Reset)
                );
            if retryable {
                client.status()
            } else {
                Err(error)
            }
        }
    }
}

fn error_result(tool: &str, message: &str) -> ToolResult {
    ToolResult::error(tool, format!("{tool}: {message}"))
}

pub struct StrimserverStatusTool {
    client: StrimserverClient,
}

impl StrimserverStatusTool {
    pub fn new(client: StrimserverClient) -> Self {
        Self { client }
    }
}

impl Tool for StrimserverStatusTool {
    fn name(&self) -> &'static str {
        STATUS_TOOL
    }

    fn description(&self) -> &'static str {
        STATUS_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        if let Err(result) = require_object(self.name(), arguments) {
            return result;
        }
        match fetch_status_with_retry(&self.client) {
            Ok(snapshot) => {
                let serialized = match serde_json::to_string(&snapshot) {
                    Ok(serialized) => serialized,
                    Err(error) => {
                        return error_result(
                            self.name(),
                            &format!("encode status response: {error}"),
                        );
                    }
                };
                let status_truncated = serialized.len() > 65_536;
                let metadata = json!({
                    "reachable": true,
                    "ok": true,
                    "timerPresent": true,
                    "status": if status_truncated {
                        Value::Null
                    } else {
                        serde_json::to_value(&snapshot).unwrap_or(Value::Null)
                    },
                    "statusTruncated": status_truncated
                });
                ToolResult::new(self.name(), serialized).with_metadata(metadata)
            }
            Err(error) => {
                if error.class == ErrorClass::Transport {
                    let output = format!(
                        "{STATUS_TOOL}: {}. No timer data available.",
                        error.message
                    );
                    ToolResult::new(self.name(), output)
                        .with_metadata(json!({
                            "reachable": false,
                            "ok": false,
                            "error": error.message
                        }))
                        .with_error()
                } else {
                    ToolResult::new(self.name(), format!("{STATUS_TOOL}: {}", error.message))
                        .with_metadata(json!({
                            "reachable": true,
                            "ok": false,
                            "error": error.message
                        }))
                        .with_error()
                }
            }
        }
    }
}

pub struct StrimserverTimerArmTool {
    client: StrimserverClient,
}

impl StrimserverTimerArmTool {
    pub fn new(client: StrimserverClient) -> Self {
        Self { client }
    }
}

impl Tool for StrimserverTimerArmTool {
    fn name(&self) -> &'static str {
        ARM_TOOL
    }

    fn description(&self) -> &'static str {
        ARM_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        duration_parameters(true)
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        let object = match require_object(self.name(), arguments) {
            Ok(object) => object,
            Err(result) => return result,
        };
        let duration = match required_duration(self.name(), object) {
            Ok(duration) => duration,
            Err(result) => return result,
        };
        let request = ControlRequest {
            component: "timer".to_owned(),
            action: "arm".to_owned(),
            duration_secs: Some(duration),
        };
        match self.client.control(&request) {
            Ok(()) => ToolResult::new(
                self.name(),
                format!(
                    "Timer armed for {} ({}s). It will count down only once egress is running; it does not start egress.",
                    format_target(duration),
                    duration
                ),
            ),
            Err(error) => error_result(self.name(), &error.message),
        }
    }
}

pub struct StrimserverTimerClearTool {
    client: StrimserverClient,
}

impl StrimserverTimerClearTool {
    pub fn new(client: StrimserverClient) -> Self {
        Self { client }
    }
}

impl Tool for StrimserverTimerClearTool {
    fn name(&self) -> &'static str {
        CLEAR_TOOL
    }

    fn description(&self) -> &'static str {
        CLEAR_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        if let Err(result) = require_object(self.name(), arguments) {
            return result;
        }
        let request = ControlRequest {
            component: "timer".to_owned(),
            action: "clear".to_owned(),
            duration_secs: None,
        };
        match self.client.control(&request) {
            Ok(()) => ToolResult::new(self.name(), "Timer cleared. Egress was not changed."),
            Err(error) => error_result(self.name(), &error.message),
        }
    }
}

pub struct StrimserverEgressStartTool {
    client: StrimserverClient,
}

impl StrimserverEgressStartTool {
    pub fn new(client: StrimserverClient) -> Self {
        Self { client }
    }
}

impl Tool for StrimserverEgressStartTool {
    fn name(&self) -> &'static str {
        EGRESS_START_TOOL
    }

    fn description(&self) -> &'static str {
        EGRESS_START_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        duration_parameters(false)
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        let object = match require_object(self.name(), arguments) {
            Ok(object) => object,
            Err(result) => return result,
        };
        let duration = match optional_duration(self.name(), object) {
            Ok(duration) => duration,
            Err(result) => return result,
        };

        let Some(duration) = duration else {
            let request = ControlRequest {
                component: "egress".to_owned(),
                action: "start".to_owned(),
                duration_secs: None,
            };
            return match self.client.control(&request) {
                Ok(()) => ToolResult::new(self.name(), "Egress start requested."),
                Err(error) => error_result(self.name(), &error.message),
            };
        };

        let preflight = match self.client.status_json() {
            Ok(value) => value,
            Err(error) => return error_result(self.name(), &error.message),
        };
        let summary = match render_status(&preflight) {
            Ok(summary) => summary,
            Err(detail) => {
                return error_result(self.name(), &format!("{INVALID_STATUS_PREFIX}{detail}"));
            }
        };
        match summary.timer.raw_state.kind {
            RawTimerKind::Absent => {
                return error_result(
                    self.name(),
                    "controller predates the timer wire (no timer in /status); the duration start was not sent. Use a plain egress start or upgrade the controller.",
                );
            }
            RawTimerKind::String => {}
            kind => {
                return error_result(
                    self.name(),
                    &format!(
                        "controller timer is present but malformed ({}); the duration start was not sent.",
                        kind.as_str()
                    ),
                );
            }
        }

        let request = ControlRequest {
            component: "egress".to_owned(),
            action: "start".to_owned(),
            duration_secs: Some(duration),
        };
        match self.client.control(&request) {
            Ok(()) => ToolResult::new(
                self.name(),
                format!(
                    "Egress start requested with a {} timer.",
                    format_target(duration)
                ),
            ),
            Err(error) => error_result(self.name(), &error.message),
        }
    }
}

pub struct StrimserverTerminateTool {
    client: StrimserverClient,
}

impl StrimserverTerminateTool {
    pub fn new(client: StrimserverClient) -> Self {
        Self { client }
    }
}

impl Tool for StrimserverTerminateTool {
    fn name(&self) -> &'static str {
        TERMINATE_TOOL
    }

    fn description(&self) -> &'static str {
        TERMINATE_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        if let Err(result) = require_object(self.name(), arguments) {
            return result;
        }
        let request = ControlRequest {
            component: "instance".to_owned(),
            action: "terminate".to_owned(),
            duration_secs: None,
        };
        match self.client.control(&request) {
            Ok(()) => ToolResult::new(self.name(), "Instance termination requested."),
            Err(error) => error_result(self.name(), &error.message),
        }
    }
}
