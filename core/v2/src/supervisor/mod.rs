pub mod backoff;
pub mod lifecycle;
pub mod task;

use crossbeam_channel::{Receiver, Sender};

pub use backoff::{
    Backoff, BackoffOutcome, Jitter, BASE_DELAYS, HEALTHY_RESET, MAX_ATTEMPTS, MAX_DELAY, WINDOW,
};
pub use lifecycle::{
    BoundedJoin, DrainCoordinator, DrainHooks, DrainOutcome, DrainReport, DrainStep, JoinOutcome,
    JoinRecord, JoinStage, DEFAULT_DRAIN_TIMEOUT, LifecycleError, RegisteredTask, Supervisor,
    SupervisorAction,
};
pub use task::{
    ActualEgress, ActualState, DesiredCommand, FatalError, RestartClass, RestartableError,
    SessionEnd, ShutdownToken, SupervisorState, TaskCtx, TaskError, TaskEvent, TaskEventKind,
    TaskRuntime, TaskSpec, TaskState, ToleratedError,
};

pub const DESIRED_CHANNEL_CAPACITY: usize = 16;

pub const EVENT_CHANNEL_CAPACITY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorEvent {
    Actual(ActualState),
    Task(TaskEvent),
}

impl SupervisorEvent {
    pub fn actual(state: ActualState) -> Self {
        Self::Actual(state)
    }

    pub fn task(event: TaskEvent) -> Self {
        Self::Task(event)
    }
}

impl From<ActualState> for SupervisorEvent {
    fn from(state: ActualState) -> Self {
        Self::Actual(state)
    }
}

impl From<TaskEvent> for SupervisorEvent {
    fn from(event: TaskEvent) -> Self {
        Self::Task(event)
    }
}

#[derive(Debug, Clone)]
pub struct SupervisorChannels {
    pub desired_tx: Sender<DesiredCommand>,
    pub desired_rx: Receiver<DesiredCommand>,
    pub event_tx: Sender<SupervisorEvent>,
    pub event_rx: Receiver<SupervisorEvent>,
}

pub fn channels() -> SupervisorChannels {
    let (desired_tx, desired_rx) = crossbeam_channel::bounded(DESIRED_CHANNEL_CAPACITY);
    let (event_tx, event_rx) = crossbeam_channel::bounded(EVENT_CHANNEL_CAPACITY);
    SupervisorChannels {
        desired_tx,
        desired_rx,
        event_tx,
        event_rx,
    }
}

pub fn event_channel() -> (Sender<SupervisorEvent>, Receiver<SupervisorEvent>) {
    crossbeam_channel::bounded(EVENT_CHANNEL_CAPACITY)
}

#[cfg(test)]
#[path = "supervisor_test.rs"]
mod tests;
