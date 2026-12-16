pub mod auth;
pub mod http;
pub mod idle;
pub mod metrics;
pub mod routes;
pub mod server;
pub mod state;
pub mod telemetry;
pub mod timer;
pub mod ws;

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};

use crate::ffi::epoll::EventFd;
use crate::health as runtime_health;

use self::state::{ControllerState, StatusSnapshot};
use self::timer::TimerError;

pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

pub const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(5);

pub const CONTROLLER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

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
}

#[derive(Debug)]
pub enum ControlCommand {
    Apply {
        action: ControlAction,
        reply: Sender<CommandResult>,
    },
}

pub type CommandResult = Result<(), CommandError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesiredEgress {
    Start,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedCommand {
    pub result: CommandResult,
    pub desired_egress: Option<DesiredEgress>,
}

pub fn timer_error(error: TimerError) -> CommandError {
    match error {
        TimerError::Negative(got) => {
            CommandError::BadRequest(format!("durationSec must not be negative, got {got}"))
        }
        TimerError::OutOfRange(got) => {
            CommandError::BadRequest(format!("durationSec must be in [1,604800], got {got}"))
        }
    }
}

pub fn apply_command(
    state: &mut ControllerState,
    command: ControlCommand,
) -> AppliedCommand {
    let ControlCommand::Apply { action, reply } = command;
    let (result, desired_egress) = match action {
        ControlAction::EgressStart { duration_secs } => {
            match state.start_egress(duration_secs) {
                Ok(()) => (Ok(()), Some(DesiredEgress::Start)),
                Err(error) => (Err(timer_error(error)), None),
            }
        }
        ControlAction::EgressStop => {
            state.stop_egress();
            (Ok(()), Some(DesiredEgress::Stop))
        }
        ControlAction::TimerArm { duration_secs } => {
            (state.arm_timer(duration_secs).map_err(timer_error), None)
        }
        ControlAction::TimerClear => {
            state.clear_timer();
            (Ok(()), None)
        }
    };
    let _ = reply.send(result.clone());
    AppliedCommand {
        result,
        desired_egress,
    }
}

#[derive(Clone)]
pub struct ControlHandle {
    commands: Sender<ControlCommand>,
    bus: Arc<StatusBus>,
}

impl ControlHandle {
    pub fn new(commands: Sender<ControlCommand>, bus: Arc<StatusBus>) -> Self {
        Self { commands, bus }
    }

    pub fn status_snapshot(&self) -> StatusSnapshot {
        self.bus.current()
    }

    pub fn set_status_notifier(&self, notifier: Arc<EventFd>) {
        self.bus.set_notifier(notifier);
    }

    pub fn try_submit(
        &self,
        action: ControlAction,
    ) -> Result<Receiver<CommandResult>, CommandError> {
        let (reply, answer) = bounded(1);
        match self.commands.try_send(ControlCommand::Apply { action, reply }) {
            Ok(()) => Ok(answer),
            Err(TrySendError::Full(_)) => Err(CommandError::Unavailable(
                "control queue full".to_owned(),
            )),
            Err(TrySendError::Disconnected(_)) => Err(CommandError::Unavailable(
                "control thread unavailable".to_owned(),
            )),
        }
    }
}

pub struct StatusBus {
    snapshot: RwLock<StatusSnapshot>,
    notifier: Mutex<Option<Arc<EventFd>>>,
}

impl StatusBus {
    pub fn new(initial: StatusSnapshot) -> Self {
        Self {
            snapshot: RwLock::new(initial),
            notifier: Mutex::new(None),
        }
    }

    pub fn set_notifier(&self, notifier: Arc<EventFd>) {
        *self
            .notifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(notifier);
    }

    pub fn current(&self) -> StatusSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn publish(&self, snapshot: StatusSnapshot) {
        {
            let mut slot = self
                .snapshot
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = snapshot;
        }
        if let Some(notifier) = self
            .notifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            notifier.notify();
        }
    }
}

pub struct ControlContext {
    pub control: ControlHandle,
    pub auth: Arc<auth::Auth>,
    pub metrics: Arc<metrics::Metrics>,
    pub health: Arc<RwLock<runtime_health::HealthSnapshot>>,
    pub telemetry: Arc<telemetry::TelemetryBus>,
    pub version: String,
    pub commit: String,
}

impl ControlContext {
    pub fn project_health(&self) -> state::HealthSnapshot {
        self.health
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}
