//! Supervisor lifecycle: task registry, restart/fatal/tolerated handling,
//! aggregate state, and the §4.7 shutdown/drain ordering.
//!
//! The registry and aggregate state are pure logic so they are exhaustively
//! testable.  The shutdown drain is expressed over [`DrainHooks`]: a real
//! implementation drives libav queues and thread joins, while a unit test
//! implementation records the call order.  The ordering itself lives in
//! [`DrainCoordinator::run`], not in the hooks, so no caller can reorder the
//! EOS/drain/join sequence by accident.
//!
//! Shutdown runs with desired-state convergence suspended: the coordinator
//! publishes `desired=stopped` only after the filter/encoder/mux drain and
//! before the bounded joins (§4.7 step 6, N10).

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use super::backoff::{Backoff, BackoffOutcome};
use super::task::{
    ActualEgress, DesiredCommand, RestartClass, TaskError, TaskRuntime, TaskSpec, TaskState,
    SupervisorState,
};

/// Fallback bound for a drain constructed without the runtime's derived
/// shutdown bound. Production always supplies `Config::derived_shutdown_bound`.
pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// One registered task plus its runtime counters.
#[derive(Debug, Clone)]
pub struct RegisteredTask {
    pub spec: TaskSpec,
    pub runtime: TaskRuntime,
}

/// Lifecycle errors are programming errors surfaced at the registry boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    UnknownTask(&'static str),
    DuplicateTask(&'static str),
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTask(name) => write!(f, "unknown task: {name}"),
            Self::DuplicateTask(name) => write!(f, "duplicate task: {name}"),
        }
    }
}

impl std::error::Error for LifecycleError {}

/// What the supervisor must do after folding a task result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorAction {
    /// Restart the task after `delay` (attempt `attempt` in the window).
    Restart {
        name: &'static str,
        attempt: u32,
        delay: Duration,
    },
    /// A fatal failure: run the §4.7 drain and exit nonzero.
    Fatal { name: &'static str, error: String },
    /// A restartable task exhausted its 5/60 s window. The control server stays
    /// up; egress converges to stopped and health is `failed` (§8.1).
    Exhausted { name: &'static str, error: String },
    /// A tolerated condition surfaced to the supervisor: log once, no budget.
    Tolerated { name: &'static str, error: String },
    /// Nothing to do (e.g. an already-stopped task during shutdown).
    None,
}

/// The supervisor registry and aggregate state (§8.1).
pub struct Supervisor {
    tasks: Vec<RegisteredTask>,
    backoff: HashMap<&'static str, Backoff>,
    state: SupervisorState,
    egress: ActualEgress,
    egress_desired: bool,
    shutting_down: bool,
    convergence_suspended: bool,
    desired_stopped_published: bool,
}

impl Supervisor {
    /// Build a registry from task specs; duplicate names are rejected.
    pub fn new(specs: impl IntoIterator<Item = TaskSpec>) -> Result<Self, LifecycleError> {
        let mut supervisor = Self {
            tasks: Vec::new(),
            backoff: HashMap::new(),
            state: SupervisorState::Starting,
            egress: ActualEgress::Stopped,
            egress_desired: false,
            shutting_down: false,
            convergence_suspended: false,
            desired_stopped_published: false,
        };
        for spec in specs {
            supervisor.register(spec)?;
        }
        Ok(supervisor)
    }

    /// Register one task.
    pub fn register(&mut self, spec: TaskSpec) -> Result<(), LifecycleError> {
        if self.tasks.iter().any(|task| task.spec.name == spec.name) {
            return Err(LifecycleError::DuplicateTask(spec.name));
        }
        self.backoff
            .insert(spec.name, Backoff::new());
        self.tasks.push(RegisteredTask {
            spec,
            runtime: TaskRuntime::default(),
        });
        Ok(())
    }

    /// Current aggregate state.
    pub fn state(&self) -> SupervisorState {
        self.state
    }

    /// Actual egress stage last published to `control`.
    pub fn actual_egress(&self) -> ActualEgress {
        self.egress
    }

    /// Desired egress stage. During shutdown this stays `true` until the drain
    /// publishes `desired=stopped` (§4.7 step 6, N10).
    pub fn egress_desired(&self) -> bool {
        self.egress_desired
    }

    /// True while the §4.7 drain owns the pipeline group.
    pub fn convergence_suspended(&self) -> bool {
        self.convergence_suspended
    }

    /// True once the drain has published `desired=stopped`.
    pub fn desired_stopped_published(&self) -> bool {
        self.desired_stopped_published
    }

    /// True once a fatal failure or an explicit shutdown started the drain.
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// Read a task's runtime counters.
    pub fn runtime(&self, name: &'static str) -> Option<&TaskRuntime> {
        self.tasks
            .iter()
            .find(|task| task.spec.name == name)
            .map(|task| &task.runtime)
    }

    /// All tasks in registration order.
    pub fn tasks(&self) -> &[RegisteredTask] {
        &self.tasks
    }

    /// Fold a task's successful start.
    pub fn on_task_started(&mut self, name: &'static str) -> Result<(), LifecycleError> {
        // Starting a task is a fresh start: a previously terminal `Failed`
        // aggregate must never be able to poison this run (MAJ-09).
        self.clear_failure();
        let runtime = self.runtime_mut(name)?;
        runtime.state = TaskState::Running;
        self.recompute_state();
        Ok(())
    }

    /// Clear a terminal `Failed` aggregate and any per-task `Failed` marker.
    ///
    /// A later explicit start (or an observed task start) makes the failure
    /// recoverable instead of permanent. `last_error`/`last_exit` are kept as
    /// diagnostic history; only the terminal state is cleared.
    fn clear_failure(&mut self) {
        if self.state != SupervisorState::Failed {
            return;
        }
        self.state = SupervisorState::Starting;
        self.convergence_suspended = false;
        for task in &mut self.tasks {
            if task.runtime.state == TaskState::Failed {
                task.runtime.state = TaskState::Starting;
            }
        }
    }

    /// Fold a `Running` observation and maintain the 60 s healthy clock.
    pub fn on_task_running(
        &mut self,
        name: &'static str,
        now: Instant,
    ) -> Result<(), LifecycleError> {
        let runtime = self.runtime_mut(name)?;
        runtime.state = TaskState::Running;
        if let Some(backoff) = self.backoff.get_mut(name) {
            backoff.note_running(now);
            backoff.reset_if_healthy(now);
        }
        self.recompute_state();
        Ok(())
    }

    /// Fold one task exit result, applying the §8.1/§8.2 policy.
    pub fn on_task_exit(
        &mut self,
        name: &'static str,
        error: TaskError,
        now: Instant,
    ) -> Result<SupervisorAction, LifecycleError> {
        let index = self
            .tasks
            .iter()
            .position(|task| task.spec.name == name)
            .ok_or(LifecycleError::UnknownTask(name))?;
        let class = self.tasks[index].spec.class;
        // This rendered error reaches `TaskRuntime::last_error`, the source of
        // `/status.lastError`; redact at the supervisor writer so a raw rtmp
        // URL or passphrase can never be stored or returned.
        let rendered = crate::logging::redact_error(&error.to_string());

        // A fatal error is fatal regardless of the declared class; a tolerated
        // error never consumes budget. Otherwise the spec class decides.
        let effective = match error {
            TaskError::Fatal(_) => RestartClass::Fatal,
            TaskError::Tolerated(_) => RestartClass::Tolerated,
            TaskError::Restartable(_) => class,
        };

        match effective {
            RestartClass::Fatal => {
                self.tasks[index].runtime.state = TaskState::Failed;
                self.tasks[index].runtime.last_error = Some(rendered.clone());
                self.state = SupervisorState::Failed;
                self.begin_shutdown();
                Ok(SupervisorAction::Fatal {
                    name,
                    error: rendered,
                })
            }
            RestartClass::Tolerated => {
                self.tasks[index].runtime.last_error = Some(rendered.clone());
                Ok(SupervisorAction::Tolerated {
                    name,
                    error: rendered,
                })
            }
            RestartClass::Restartable => {
                self.tasks[index].runtime.last_error = Some(rendered.clone());
                self.tasks[index].runtime.state = TaskState::Backoff;
                let outcome = self
                    .backoff
                    .get_mut(name)
                    .expect("backoff exists for every registered task")
                    .record_failure(now);
                match outcome {
                    BackoffOutcome::Retry { attempt, delay } => {
                        self.tasks[index].runtime.restarts =
                            self.tasks[index].runtime.restarts.saturating_add(1);
                        self.recompute_state();
                        Ok(SupervisorAction::Restart {
                            name,
                            attempt,
                            delay,
                        })
                    }
                    BackoffOutcome::Exhausted { attempts } => {
                        self.tasks[index].runtime.state = TaskState::Failed;
                        self.tasks[index].runtime.last_exit =
                            Some(format!("restart window exhausted after {attempts} attempts"));
                        self.state = SupervisorState::Failed;
                        self.egress = ActualEgress::Stopped;
                        self.convergence_suspended = true;
                        Ok(SupervisorAction::Exhausted {
                            name,
                            error: rendered,
                        })
                    }
                }
            }
        }
    }

    /// Apply a `control → supervisor` desired command.
    ///
    /// `Shutdown` starts the explicit drain; `StopEgress`/`StartEgress` only
    /// change the desired stage, never the process lifecycle.
    pub fn apply_desired(&mut self, command: DesiredCommand) -> SupervisorAction {
        match command {
            DesiredCommand::Shutdown => {
                // Do not publish desired=stopped here: the drain does that.
                self.begin_shutdown();
                SupervisorAction::None
            }
            DesiredCommand::StartEgress => {
                // An explicit operator start recovers a terminal failure and
                // grants a fresh backoff window (MAJ-09).
                self.clear_failure();
                for backoff in self.backoff.values_mut() {
                    backoff.reset();
                }
                self.egress_desired = true;
                SupervisorAction::None
            }
            DesiredCommand::StopEgress => {
                self.egress_desired = false;
                SupervisorAction::None
            }
        }
    }

    /// Record the actual egress stage observed after convergence.
    pub fn set_actual_egress(&mut self, egress: ActualEgress) {
        self.egress = egress;
    }

    /// Suspend normal desired-state convergence for the whole drain (§4.7.3).
    pub fn begin_shutdown(&mut self) {
        self.shutting_down = true;
        self.convergence_suspended = true;
    }

    /// Run the §4.7 drain through `hooks`, then release convergence.
    ///
    /// The coordinator publishes `desired=stopped` itself at the correct point;
    /// the supervisor only records the outcome afterwards.
    pub fn run_shutdown<H: DrainHooks>(
        &mut self,
        hooks: &mut H,
        coordinator: &DrainCoordinator,
    ) -> DrainReport {
        self.begin_shutdown();
        let report = coordinator.run(hooks);
        self.desired_stopped_published = report.published_desired_stopped;
        if report.published_desired_stopped {
            self.egress_desired = false;
        }
        self.egress = ActualEgress::Stopped;
        self.convergence_suspended = false;
        self.shutting_down = false;
        report
    }

    fn runtime_mut(&mut self, name: &'static str) -> Result<&mut TaskRuntime, LifecycleError> {
        self.tasks
            .iter_mut()
            .find(|task| task.spec.name == name)
            .map(|task| &mut task.runtime)
            .ok_or(LifecycleError::UnknownTask(name))
    }

    fn recompute_state(&mut self) {
        if self.state == SupervisorState::Failed || self.shutting_down {
            return;
        }
        let mut any_backoff = false;
        let mut all_running = true;
        for task in &self.tasks {
            match task.runtime.state {
                TaskState::Backoff => any_backoff = true,
                TaskState::Failed => {
                    self.state = SupervisorState::Failed;
                    return;
                }
                TaskState::Running => {}
                // Tolerated tasks are not required for Healthy; every other
                // non-running state keeps the aggregate out of Healthy.
                _ if task.spec.class == RestartClass::Tolerated => {}
                _ => all_running = false,
            }
        }
        self.state = if any_backoff {
            SupervisorState::Degraded
        } else if all_running && !self.tasks.is_empty() {
            SupervisorState::Healthy
        } else {
            SupervisorState::Starting
        };
    }
}

/// One thread join target, in §4.7 step 7 order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinStage {
    Mux,
    EncodeVideo,
    EncodeAudio,
    Filter,
    Arbiter,
    Decode,
    SrtIngest,
    SrtListener,
}

impl JoinStage {
    /// The canonical join order: mux → encoder → filter → arbiter → decode →
    /// srt-ingest → srt-listener.
    pub const ORDER: [JoinStage; 8] = [
        JoinStage::Mux,
        JoinStage::EncodeVideo,
        JoinStage::EncodeAudio,
        JoinStage::Filter,
        JoinStage::Arbiter,
        JoinStage::Decode,
        JoinStage::SrtIngest,
        JoinStage::SrtListener,
    ];
}

impl fmt::Display for JoinStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mux => "mux",
            Self::EncodeVideo => "encode-video",
            Self::EncodeAudio => "encode-audio",
            Self::Filter => "filter",
            Self::Arbiter => "arbiter",
            Self::Decode => "decode",
            Self::SrtIngest => "srt-ingest",
            Self::SrtListener => "srt-listener",
        })
    }
}

/// Result of one bounded join attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinOutcome {
    Joined,
    TimedOut,
    NotRunning,
}

/// One observable step of the drain, for ordering assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrainStep {
    StopProducers,
    SendEos,
    DrainFilter,
    DrainEncoders,
    DrainMux,
    PublishDesiredStopped,
    Join(JoinStage),
    ForceUnblock(JoinStage),
}

/// One join attempt record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JoinRecord {
    pub stage: JoinStage,
    pub outcome: JoinOutcome,
    pub forced_retry: bool,
}

/// The drain's recorded outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainReport {
    pub steps: Vec<DrainStep>,
    pub joins: Vec<JoinRecord>,
    /// Stages that timed out and were force-unblocked before the retry.
    pub timed_out: Vec<JoinStage>,
    /// True only if `desired=stopped` was published after the drain.
    pub published_desired_stopped: bool,
}

impl DrainReport {
    /// Index of the first occurrence of `step`, if any.
    pub fn position(&self, step: DrainStep) -> Option<usize> {
        self.steps.iter().position(|candidate| *candidate == step)
    }
}

/// Operations the real supervisor performs during the §4.7 drain.
///
/// Implementations must be non-blocking except for [`Self::join`], which is
/// called with `timeout` and must return [`JoinOutcome::TimedOut`] at that
/// bound rather than waiting forever (EF5).
pub trait DrainHooks {
    /// Stop `live-decode` and `offline-source` so no new frames enter.
    fn stop_producers(&mut self);
    /// Arbiter sends exactly one `PipelineCommand::Eos` to filter and each
    /// encoder channel, then stops; it never calls libav on their contexts.
    fn send_eos(&mut self);
    /// Filter drains its graphs and returns.
    fn drain_filter(&mut self);
    /// Both encoders drain their contexts; idempotent EOS is the owner's job.
    fn drain_encoders(&mut self);
    /// Mux writes its trailer/END with the RTMP stall deadline armed.
    fn drain_mux(&mut self);
    /// Publish `desired=stopped` only now, after the drain completed.
    fn publish_desired_stopped(&mut self);
    /// Bounded join of one stage.
    fn join(&mut self, stage: JoinStage, timeout: Duration) -> JoinOutcome;
    /// Close the stage's socket/fds to force a timed-out thread unblock.
    fn force_unblock(&mut self, stage: JoinStage);
}

/// Executes the fixed §4.7 ordering. The default timeout is
/// [`DEFAULT_DRAIN_TIMEOUT`].
#[derive(Debug, Clone, Copy)]
pub struct DrainCoordinator {
    pub timeout: Duration,
}

impl Default for DrainCoordinator {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_DRAIN_TIMEOUT,
        }
    }
}

impl DrainCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// Run steps 4–7 of §4.7. `desired=stopped` is published after the drains
    /// and before the joins; every join is bounded and retried once after a
    /// forced unblock.
    pub fn run<H: DrainHooks + ?Sized>(&self, hooks: &mut H) -> DrainReport {
        let mut report = DrainReport::default();

        report.steps.push(DrainStep::StopProducers);
        hooks.stop_producers();

        report.steps.push(DrainStep::SendEos);
        hooks.send_eos();

        report.steps.push(DrainStep::DrainFilter);
        hooks.drain_filter();

        report.steps.push(DrainStep::DrainEncoders);
        hooks.drain_encoders();

        report.steps.push(DrainStep::DrainMux);
        hooks.drain_mux();

        // §4.7 step 6: only after the drain does desired become stopped.
        report.steps.push(DrainStep::PublishDesiredStopped);
        hooks.publish_desired_stopped();
        report.published_desired_stopped = true;

        for stage in JoinStage::ORDER {
            report.steps.push(DrainStep::Join(stage));
            let outcome = hooks.join(stage, self.timeout);
            let forced_retry = outcome == JoinOutcome::TimedOut;
            if forced_retry {
                report.timed_out.push(stage);
                report.steps.push(DrainStep::ForceUnblock(stage));
                hooks.force_unblock(stage);
                report.steps.push(DrainStep::Join(stage));
            }
            let final_outcome = if forced_retry {
                hooks.join(stage, self.timeout)
            } else {
                outcome
            };
            report.joins.push(JoinRecord {
                stage,
                outcome: final_outcome,
                forced_retry,
            });
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::task::{FatalError, RestartableError, ToleratedError};

    fn spec(name: &'static str, class: RestartClass) -> TaskSpec {
        TaskSpec { name, class }
    }

    #[test]
    fn duplicate_and_unknown_are_rejected() {
        let mut supervisor = Supervisor::new(vec![spec("a", RestartClass::Restartable)]).unwrap();
        assert_eq!(
            supervisor.register(spec("a", RestartClass::Fatal)),
            Err(LifecycleError::DuplicateTask("a"))
        );
        assert_eq!(
            supervisor.on_task_started("missing"),
            Err(LifecycleError::UnknownTask("missing"))
        );
    }

    #[test]
    fn fatal_fails_and_requires_shutdown() {
        let mut supervisor = Supervisor::new(vec![spec("gpu", RestartClass::Fatal)]).unwrap();
        let action = supervisor
            .on_task_exit(
                "gpu",
                TaskError::Fatal(FatalError::GpuInit("no device".into())),
                Instant::now(),
            )
            .unwrap();
        assert!(matches!(action, SupervisorAction::Fatal { .. }));
        assert_eq!(supervisor.state(), SupervisorState::Failed);
        assert!(supervisor.is_shutting_down());
    }

    #[test]
    fn explicit_start_recovers_after_exhaustion() {
        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("media", RestartClass::Restartable)]).unwrap();
        for _ in 0..6 {
            let _ = supervisor.on_task_exit(
                "media",
                TaskError::Restartable(RestartableError::DecodeDied("x".into())),
                now,
            );
        }
        assert_eq!(supervisor.state(), SupervisorState::Failed);

        // An explicit operator start clears the terminal state and the backoff
        // window; a subsequent task start recomputes Healthy (MAJ-09).
        let _ = supervisor.apply_desired(DesiredCommand::StartEgress);
        supervisor.on_task_started("media").unwrap();
        assert_eq!(supervisor.state(), SupervisorState::Healthy);
        assert!(!supervisor.convergence_suspended());
    }

    #[test]
    fn restartable_exhausts_after_five_and_does_not_exit() {
        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("decode", RestartClass::Restartable)]).unwrap();
        for attempt in 1..=5 {
            let action = supervisor
                .on_task_exit(
                    "decode",
                    TaskError::Restartable(RestartableError::DecodeDied("x".into())),
                    now,
                )
                .unwrap();
            assert!(matches!(
                action,
                SupervisorAction::Restart { attempt: got, .. } if got == attempt
            ));
            assert_eq!(supervisor.state(), SupervisorState::Degraded);
        }
        let action = supervisor
            .on_task_exit(
                "decode",
                TaskError::Restartable(RestartableError::DecodeDied("x".into())),
                now,
            )
            .unwrap();
        assert!(matches!(action, SupervisorAction::Exhausted { .. }));
        assert_eq!(supervisor.state(), SupervisorState::Failed);
        assert!(!supervisor.is_shutting_down());
        assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
    }

    #[test]
    fn tolerated_never_consumes_budget() {
        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("ingest", RestartClass::Restartable)]).unwrap();
        for _ in 0..10 {
            let action = supervisor
                .on_task_exit("ingest", TaskError::Tolerated(ToleratedError::CorruptTs), now)
                .unwrap();
            assert!(matches!(action, SupervisorAction::Tolerated { .. }));
        }
        assert_eq!(
            supervisor.runtime("ingest").unwrap().restarts,
            0,
            "tolerated failures must not touch restart budget"
        );
    }

    #[test]
    fn healthy_then_backoff_is_degraded_then_healthy() {
        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("filter", RestartClass::Restartable)]).unwrap();
        supervisor.on_task_started("filter").unwrap();
        assert_eq!(supervisor.state(), SupervisorState::Healthy);
        let _ = supervisor
            .on_task_exit(
                "filter",
                TaskError::Restartable(RestartableError::Join("x".into())),
                now,
            )
            .unwrap();
        assert_eq!(supervisor.state(), SupervisorState::Degraded);
        supervisor.on_task_running("filter", now).unwrap();
        assert_eq!(supervisor.state(), SupervisorState::Healthy);
    }

    #[derive(Default)]
    struct RecordingHooks {
        steps: Vec<DrainStep>,
        published: bool,
        joins: Vec<JoinStage>,
        timeout_on: Option<JoinStage>,
        forced: Vec<JoinStage>,
    }

    impl DrainHooks for RecordingHooks {
        fn stop_producers(&mut self) {
            self.steps.push(DrainStep::StopProducers);
        }
        fn send_eos(&mut self) {
            self.steps.push(DrainStep::SendEos);
        }
        fn drain_filter(&mut self) {
            self.steps.push(DrainStep::DrainFilter);
        }
        fn drain_encoders(&mut self) {
            self.steps.push(DrainStep::DrainEncoders);
        }
        fn drain_mux(&mut self) {
            self.steps.push(DrainStep::DrainMux);
        }
        fn publish_desired_stopped(&mut self) {
            self.steps.push(DrainStep::PublishDesiredStopped);
            self.published = true;
        }
        fn join(&mut self, stage: JoinStage, _timeout: Duration) -> JoinOutcome {
            self.steps.push(DrainStep::Join(stage));
            self.joins.push(stage);
            if self.timeout_on == Some(stage) && !self.forced.contains(&stage) {
                JoinOutcome::TimedOut
            } else {
                JoinOutcome::Joined
            }
        }
        fn force_unblock(&mut self, stage: JoinStage) {
            self.steps.push(DrainStep::ForceUnblock(stage));
            self.forced.push(stage);
        }
    }

    #[test]
    fn shutdown_orders_producers_eos_drain_publish_joins() {
        let mut hooks = RecordingHooks::default();
        let report = DrainCoordinator::new().run(&mut hooks);

        // Producers stop before EOS; EOS before any drain; publish only after
        // mux drains and before the first join.
        let stop = report.position(DrainStep::StopProducers).unwrap();
        let eos = report.position(DrainStep::SendEos).unwrap();
        let filter = report.position(DrainStep::DrainFilter).unwrap();
        let encoders = report.position(DrainStep::DrainEncoders).unwrap();
        let mux = report.position(DrainStep::DrainMux).unwrap();
        let publish = report.position(DrainStep::PublishDesiredStopped).unwrap();
        let first_join = report
            .position(DrainStep::Join(JoinStage::Mux))
            .unwrap();
        assert!(stop < eos);
        assert!(eos < filter && eos < encoders);
        assert!(filter < encoders && encoders < mux);
        assert!(mux < publish);
        assert!(publish < first_join);
        assert!(report.published_desired_stopped);

        // Joins are exactly the design order.
        assert_eq!(
            report.joins.iter().map(|r| r.stage).collect::<Vec<_>>(),
            JoinStage::ORDER.to_vec()
        );
        assert_eq!(hooks.joins, JoinStage::ORDER.to_vec());
    }

    #[test]
    fn timed_out_join_is_forced_then_retried_and_bounded() {
        let mut hooks = RecordingHooks {
            timeout_on: Some(JoinStage::Mux),
            ..RecordingHooks::default()
        };
        let report = DrainCoordinator::with_timeout(Duration::from_millis(25)).run(&mut hooks);
        assert_eq!(report.timed_out, vec![JoinStage::Mux]);
        let mux_record = report
            .joins
            .iter()
            .find(|record| record.stage == JoinStage::Mux)
            .unwrap();
        assert!(mux_record.forced_retry);
        assert_eq!(mux_record.outcome, JoinOutcome::Joined);
        // Mux appears twice in the step log: initial timed-out join, then retry.
        let mux_joins = report
            .steps
            .iter()
            .filter(|step| **step == DrainStep::Join(JoinStage::Mux))
            .count();
        assert_eq!(mux_joins, 2);
    }

    #[test]
    fn task_exit_redacts_rtmp_credentials_before_storing_last_error() {
        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("mux", RestartClass::Restartable)]).unwrap();
        // The task layer reports the raw rendered error; the supervisor writer
        // is responsible for scrubbing it before it can reach `/status`.
        let action = supervisor
            .on_task_exit(
                "mux",
                TaskError::Restartable(RestartableError::RtmpDisconnect(
                    "rtmp://publisher:hunter2@ingest.example.test/live/stream-key"
                        .to_owned(),
                )),
                now,
            )
            .unwrap();

        let stored = supervisor
            .runtime("mux")
            .unwrap()
            .last_error
            .as_deref()
            .expect("last error was stored");
        assert!(!stored.contains("hunter2"));
        assert!(!stored.contains("stream-key"));
        assert!(stored.contains("rtmp://ingest.example.test/REDACTED"));

        let SupervisorAction::Restart { .. } = action else {
            panic!("a restartable rtmp disconnect must request a restart");
        };
    }

    #[test]
    fn task_exit_redacts_an_installed_secret_before_storing_last_error() {
        const CANARY_SECRET: &str = "w7-lifecycle-bridge-canary";
        crate::logging::add_secret(CANARY_SECRET);

        let now = Instant::now();
        let mut supervisor =
            Supervisor::new(vec![spec("encode", RestartClass::Fatal)]).unwrap();
        let _ = supervisor
            .on_task_exit(
                "encode",
                TaskError::Fatal(FatalError::NvencInit(format!(
                    "nvenc refused secret={CANARY_SECRET}"
                ))),
                now,
            )
            .unwrap();

        let stored = supervisor
            .runtime("encode")
            .unwrap()
            .last_error
            .as_deref()
            .expect("last error was stored");
        assert!(!stored.contains(CANARY_SECRET));
        assert!(stored.contains("REDACTED"));
    }

    #[test]
    fn supervisor_run_shutdown_releases_convergence_after_drain() {
        let mut supervisor =
            Supervisor::new(vec![spec("mux", RestartClass::Restartable)]).unwrap();
        let _ = supervisor.apply_desired(DesiredCommand::StartEgress);
        let _ = supervisor.apply_desired(DesiredCommand::Shutdown);
        assert!(
            supervisor.egress_desired(),
            "desired=stopped must not be published before the drain"
        );
        let mut hooks = RecordingHooks::default();
        let report = supervisor.run_shutdown(&mut hooks, &DrainCoordinator::new());
        assert!(report.published_desired_stopped);
        assert!(!supervisor.egress_desired());
        assert!(supervisor.desired_stopped_published());
        assert!(!supervisor.convergence_suspended());
        assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
    }
}
