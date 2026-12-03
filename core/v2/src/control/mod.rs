//! Control plane: the threaded HTTP/WS server, the frozen status snapshot, and
//! the single-writer command core.
//!
//! The authoritative state lives in one `control` thread ([`ControllerState`]).
//! HTTP connection threads never touch it directly: each route submits a
//! [`ControlCommand`] over a bounded channel and waits for a synchronous
//! [`CommandResult`] reply (design §4.1, §6.1). Reads go through the published
//! [`StatusBus`] snapshot, which keeps the timer's monotonic `started_at` so
//! `remainingSec` is recomputed at serialization (design §3.2, R6).
//!
//! This module owns the D4 bridge: the runtime [`crate::health`] snapshot is
//! projected into [`state::HealthSnapshot`] instead of keeping a second,
//! divergent health model. [`crate::health`] remains the source of truth for
//! `/healthz`; [`state`] is the frozen wire projection for `/status`.

pub mod auth;
pub mod http;
pub mod metrics;
pub mod routes;
pub mod server;
pub mod state;
pub mod timer;
pub mod ws;

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{
    bounded, Receiver, RecvTimeoutError, SendTimeoutError, Sender, TryRecvError,
    TrySendError,
};

use crate::health as runtime_health;

use self::state::{ControllerState, StatusSnapshot};
use self::timer::{TimerError, TimerState};

/// How long an HTTP connection thread waits for the control thread to accept
/// and apply one command (design §4.4: producer blocks briefly).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Bound on every blocking HTTP/WS read and write (EF5).
pub const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Bound on the whole control-server shutdown join (design §4.7).
pub const CONTROLLER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// WebSocket read poll interval: a bounded wait so queued snapshots are
/// flushed promptly while still answering client ping/close frames.
pub const WEBSOCKET_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A command refused by the control core, carrying the HTTP mapping inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// Validation failure (`errBadRequest`): 400 with the message.
    BadRequest(String),
    /// Unknown component/action: 500 `control not implemented: ...`.
    NotImplemented(String),
    /// Internal state/reconcile failure: 500 with a redacted message.
    Internal(String),
}

impl CommandError {
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::NotImplemented(_) | Self::Internal(_) => 500,
        }
    }

    /// Plain-text body matching v1 `http.Error` (trailing newline included).
    pub fn body(&self) -> String {
        let message = match self {
            Self::BadRequest(message)
            | Self::NotImplemented(message)
            | Self::Internal(message) => message,
        };
        format!("{message}\n")
    }
}

/// The validated request body of `POST /control` after route decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlAction {
    EgressStart { duration_secs: Option<i64> },
    EgressStop,
    TimerArm { duration_secs: i64 },
    TimerClear,
}

/// One command submitted to the single control thread.
#[derive(Debug)]
pub enum ControlCommand {
    Apply {
        action: ControlAction,
        reply: Sender<CommandResult>,
    },
}

/// The synchronous result of applying one [`ControlAction`].
pub type CommandResult = Result<(), CommandError>;

/// The desired-egress change a successful command asks the supervisor for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesiredEgress {
    Start,
    Stop,
}

/// What [`apply_command`] did: the reply sent and the supervisor intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedCommand {
    pub result: CommandResult,
    pub desired_egress: Option<DesiredEgress>,
}

/// Map a timer validation error onto the v1 `errBadRequest` text (design §3.3).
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

/// Apply one command to the authoritative state and answer the waiting route.
///
/// Pure apart from the reply send; the control thread calls this on its own
/// `ControllerState` and then publishes the new snapshot and forwards
/// `desired_egress` to the supervisor (design §6.4, R5).
pub fn apply_command(
    state: &mut ControllerState,
    command: ControlCommand,
    now: Instant,
) -> AppliedCommand {
    let ControlCommand::Apply { action, reply } = command;
    let (result, desired_egress) = match action {
        ControlAction::EgressStart { duration_secs } => {
            match state.start_egress(duration_secs, now) {
                Ok(()) => (Ok(()), Some(DesiredEgress::Start)),
                Err(error) => (Err(timer_error(error)), None),
            }
        }
        ControlAction::EgressStop => {
            state.stop_egress();
            (Ok(()), Some(DesiredEgress::Stop))
        }
        ControlAction::TimerArm { duration_secs } => {
            (state.arm_timer(duration_secs, now).map_err(timer_error), None)
        }
        ControlAction::TimerClear => {
            state.clear_timer();
            (Ok(()), None)
        }
    };
    // A dropped receiver means the HTTP client vanished; that never fails the
    // state transition.
    let _ = reply.send(result.clone());
    AppliedCommand {
        result,
        desired_egress,
    }
}

/// A cloneable handle for route threads: command submission plus read-only
/// snapshot access.
#[derive(Clone)]
pub struct ControlHandle {
    commands: Sender<ControlCommand>,
    bus: Arc<StatusBus>,
}

impl ControlHandle {
    pub fn new(commands: Sender<ControlCommand>, bus: Arc<StatusBus>) -> Self {
        Self { commands, bus }
    }

    /// Submit one action and wait for the control thread's reply, bounded by
    /// [`COMMAND_TIMEOUT`].
    pub fn execute(&self, action: ControlAction) -> CommandResult {
        let (reply, answer) = bounded(1);
        match self
            .commands
            .send_timeout(ControlCommand::Apply { action, reply }, COMMAND_TIMEOUT)
        {
            Ok(()) => {}
            Err(SendTimeoutError::Timeout(_)) => {
                return Err(CommandError::Internal(
                    "control command timed out".to_owned(),
                ))
            }
            Err(SendTimeoutError::Disconnected(_)) => {
                return Err(CommandError::Internal(
                    "control thread unavailable".to_owned(),
                ))
            }
        }
        match answer.recv_timeout(COMMAND_TIMEOUT) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(CommandError::Internal(
                "control reply timed out".to_owned(),
            )),
            Err(RecvTimeoutError::Disconnected) => Err(CommandError::Internal(
                "control reply channel closed".to_owned(),
            )),
        }
    }

    /// The latest immutable snapshot for `/status` and WS connects.
    pub fn status_snapshot(&self) -> StatusSnapshot {
        self.bus.current()
    }

    /// Register a subscriber: returns the current snapshot plus a keep-latest
    /// subscription (design §3.4).
    pub fn subscribe(&self) -> (StatusSnapshot, Subscription) {
        self.bus.subscribe()
    }

    /// Close every subscriber so WS threads send 1001 and drop (design §4.7).
    pub fn close_subscribers(&self) {
        self.bus.close();
    }
}

/// One push observed by a WebSocket subscriber.
#[derive(Debug)]
pub enum Update {
    Snapshot(Arc<StatusSnapshot>),
    Empty,
    /// The bus closed the subscriber (server shutdown); send 1001.
    Closed,
}

/// A keep-latest subscription: a slot holding the newest unread snapshot and a
/// one-slot wake channel. A slow consumer overwrites instead of queueing.
pub struct Subscription {
    slot: Arc<Mutex<Option<Arc<StatusSnapshot>>>>,
    wake: Receiver<()>,
}

impl Subscription {
    /// Take the newest snapshot, or report empty/closed. Callers poll this on
    /// their bounded read timeout.
    pub fn try_next(&mut self) -> Update {
        if let Some(snapshot) = self.take_slot() {
            return Update::Snapshot(snapshot);
        }
        match self.wake.try_recv() {
            Ok(()) => match self.take_slot() {
                Some(snapshot) => Update::Snapshot(snapshot),
                None => Update::Empty,
            },
            Err(TryRecvError::Empty) => Update::Empty,
            Err(TryRecvError::Disconnected) => Update::Closed,
        }
    }

    fn take_slot(&self) -> Option<Arc<StatusSnapshot>> {
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

struct Subscriber {
    slot: Arc<Mutex<Option<Arc<StatusSnapshot>>>>,
    wake: Sender<()>,
}

/// The kept-latest status fan-out used by `/status` readers and `/subscribe`.
///
/// One `RwLock` holds the canonical snapshot; each subscriber has an overwrite
/// slot plus a capacity-1 wake channel, so a slow subscriber never queues
/// stale frames (design §3.4).
pub struct StatusBus {
    snapshot: RwLock<StatusSnapshot>,
    subscribers: Mutex<Vec<Subscriber>>,
}

impl StatusBus {
    pub fn new(initial: StatusSnapshot) -> Self {
        Self {
            snapshot: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
        }
    }

    /// Clone the current snapshot. `timer.remainingSec` is recomputed when the
    /// caller serializes it (R6).
    pub fn current(&self) -> StatusSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Publish a new snapshot: store it, then overwrite every subscriber's
    /// pending slot and wake it if it is not already awake.
    pub fn publish(&self, snapshot: StatusSnapshot) {
        {
            let mut slot = self
                .snapshot
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = snapshot.clone();
        }
        let shared = Arc::new(snapshot);
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| {
            *subscriber
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(shared.clone());
            // A full wake channel already guarantees a pending wake-up; the
            // slot still holds the newest snapshot.
            matches!(
                subscriber.wake.try_send(()),
                Ok(()) | Err(TrySendError::Full(()))
            )
        });
    }

    /// Register a subscriber and hand back the snapshot visible at connect.
    pub fn subscribe(&self) -> (StatusSnapshot, Subscription) {
        let slot = Arc::new(Mutex::new(None));
        let (wake, wake_rx) = bounded(1);
        let current = {
            let mut subscribers = self
                .subscribers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            subscribers.push(Subscriber {
                slot: slot.clone(),
                wake,
            });
            self.snapshot
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        (current, Subscription { slot, wake: wake_rx })
    }

    /// Drop all subscriber senders; receivers observe disconnect and close 1001.
    pub fn close(&self) {
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.clear();
    }
}

/// Everything one route thread needs, assembled once at startup.
pub struct ControlContext {
    pub control: ControlHandle,
    pub auth: Arc<auth::Auth>,
    pub metrics: Arc<metrics::Metrics>,
    /// Runtime readiness; `/healthz` reads it and the control thread projects it
    /// into `/status.health` by cloning the same health snapshot (D4).
    pub health: Arc<RwLock<runtime_health::HealthSnapshot>>,
    pub version: String,
    pub commit: String,
}

impl ControlContext {
    /// Bridge the runtime health snapshot into the frozen `/status.health`
    /// projection (D4). Keeping this in one place is what prevents the two
    /// models from drifting.
    pub fn project_health(&self) -> state::HealthSnapshot {
        self.health
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Convenience for tests and wiring: map the current timer state to its stable
/// name without exposing the wire serializer.
pub fn timer_state_name(timer_state: TimerState) -> &'static str {
    match timer_state {
        TimerState::Idle => "idle",
        TimerState::Armed => "armed",
        TimerState::Running => "running",
        TimerState::Expired => "expired",
    }
}
