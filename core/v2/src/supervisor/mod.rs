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
mod tests {
    use super::*;
    use std::time::Instant;

    fn recv<T>(receiver: &Receiver<T>) -> T {
        match receiver.recv() {
            Ok(value) => value,
            Err(_) => panic!("channel closed before a value arrived"),
        }
    }

    #[test]
    fn channels_have_the_design_capacities() {
        let channels = channels();
        assert_eq!(channels.desired_tx.capacity(), Some(DESIRED_CHANNEL_CAPACITY));
        assert_eq!(channels.event_tx.capacity(), Some(EVENT_CHANNEL_CAPACITY));

        for _ in 0..DESIRED_CHANNEL_CAPACITY {
            channels.desired_tx.try_send(DesiredCommand::StartEgress).unwrap();
        }
        assert!(channels.desired_tx.try_send(DesiredCommand::StopEgress).is_err());
        assert_eq!(channels.desired_rx.len(), DESIRED_CHANNEL_CAPACITY);

        for _ in 0..EVENT_CHANNEL_CAPACITY {
            channels
                .event_tx
                .try_send(SupervisorEvent::Actual(ActualState::default()))
                .unwrap();
        }
        assert!(channels
            .event_tx
            .try_send(SupervisorEvent::Actual(ActualState::default()))
            .is_err());
        assert_eq!(channels.event_rx.len(), EVENT_CHANNEL_CAPACITY);
    }

    #[test]
    fn events_round_trip_both_variants() {
        let channels = channels();
        let actual = ActualState {
            egress: ActualEgress::Running,
            desired: true,
            supervisor: SupervisorState::Degraded,
            cause: None,
        };
        let event = TaskEvent {
            name: "mux-rtmp",
            kind: TaskEventKind::Backoff,
            error: Some("rtmp disconnect".to_owned()),
            at: Instant::now(),
        };
        channels.event_tx.send(actual.into()).unwrap();
        channels.event_tx.send(SupervisorEvent::task(event.clone())).unwrap();

        assert_eq!(recv(&channels.event_rx), SupervisorEvent::Actual(actual));
        assert_eq!(recv(&channels.event_rx), SupervisorEvent::Task(event));
    }

    #[test]
    fn desired_round_trip_preserves_order() {
        let channels = channels();
        channels.desired_tx.send(DesiredCommand::StartEgress).unwrap();
        channels.desired_tx.send(DesiredCommand::StopEgress).unwrap();
        assert_eq!(recv(&channels.desired_rx), DesiredCommand::StartEgress);
        assert_eq!(recv(&channels.desired_rx), DesiredCommand::StopEgress);
    }

    #[test]
    fn reexported_types_are_reachable_at_root() {
        let _: Option<task::TaskSpec> = None::<TaskSpec>;
        let _: Option<task::ActualState> = None::<ActualState>;
        let _: Option<lifecycle::Supervisor> = None::<Supervisor>;
        let _: Option<backoff::Backoff> = None::<Backoff>;
    }
}
