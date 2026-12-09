//! Supervisor module tree and control-plane wiring.
//!
//! The supervisor is one blocking OS thread that owns the task registry,
//! restart backoff, aggregate state, and the §4.7 shutdown drain.  The logic
//! lives in three pure, unit-testable submodules:
//!
//! * [`task`] — frozen task/desired/actual types and the Appendix D error
//!   taxonomy (no channels, no I/O).
//! * [`backoff`] — the 5-attempts/60-s rolling window and jittered delays.
//! * [`lifecycle`] — registry folding, aggregate state, and the ordered
//!   [`lifecycle::DrainCoordinator`].
//!
//! This module adds only the module tree, ergonomic re-exports, and the two
//! crossbeam channels frozen by the design (§4.4): `control → supervisor`
//! commands (capacity 16) and `supervisor → control` actual state plus task
//! events (capacity 64).  Task-thread spawning and the live
//! [`lifecycle::DrainHooks`] implementation belong to the binary wiring; they
//! are deliberately not duplicated here.
//!
//! `unsafe` never appears in this module (CONTRACT §1).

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

/// Capacity of the `control → supervisor` channel (design §4.4:
/// `CONTROLLER_ACTIONS_BUFFER_SIZE`).
pub const DESIRED_CHANNEL_CAPACITY: usize = 16;

/// Capacity of the `supervisor → control` channel (design §4.4).
pub const EVENT_CHANNEL_CAPACITY: usize = 64;

/// One message on the `supervisor → control` channel.
///
/// The design carries [`ActualState`] feedback and [`TaskEvent`]s on a single
/// one-consumer channel (§4.4, §8.1); this enum keeps that ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorEvent {
    /// Aggregate desired/actual state after convergence.
    Actual(ActualState),
    /// One task lifecycle transition.
    Task(TaskEvent),
}

impl SupervisorEvent {
    /// Wrap an [`ActualState`] update.
    pub fn actual(state: ActualState) -> Self {
        Self::Actual(state)
    }

    /// Wrap a [`TaskEvent`].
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

/// Both ends of the two supervisor channels, created together so the pair can
/// never be split into mismatched capacities.
///
/// `control` holds `desired_tx` + `event_rx`; the supervisor thread holds
/// `desired_rx` + `event_tx`.
#[derive(Debug, Clone)]
pub struct SupervisorChannels {
    pub desired_tx: Sender<DesiredCommand>,
    pub desired_rx: Receiver<DesiredCommand>,
    pub event_tx: Sender<SupervisorEvent>,
    pub event_rx: Receiver<SupervisorEvent>,
}

/// Build the bounded `control ↔ supervisor` channel pair (design §4.4).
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

/// Build only the `supervisor → control` channel.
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
        // Compile-time proof that CONTRACT §2's task names resolve both as
        // `supervisor::task::T` and as `supervisor::T`.
        let _: Option<task::TaskSpec> = None::<TaskSpec>;
        let _: Option<task::ActualState> = None::<ActualState>;
        let _: Option<lifecycle::Supervisor> = None::<Supervisor>;
        let _: Option<backoff::Backoff> = None::<Backoff>;
    }
}
