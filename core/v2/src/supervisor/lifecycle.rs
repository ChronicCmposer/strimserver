use std::collections::HashMap;
use std::fmt;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::backoff::{Backoff, BackoffOutcome};
use super::task::{
    ActualEgress, DesiredCommand, RestartClass, TaskError, TaskRuntime, TaskSpec, TaskState,
    SupervisorState,
};

pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct RegisteredTask {
    pub spec: TaskSpec,
    pub runtime: TaskRuntime,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorAction {
    Restart {
        name: &'static str,
        attempt: u32,
        delay: Duration,
    },
    Fatal { name: &'static str, error: String },
    Exhausted { name: &'static str, error: String },
    Tolerated { name: &'static str, error: String },
    None,
}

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

    pub fn state(&self) -> SupervisorState {
        self.state
    }

    pub fn actual_egress(&self) -> ActualEgress {
        self.egress
    }

    pub fn egress_desired(&self) -> bool {
        self.egress_desired
    }

    pub fn convergence_suspended(&self) -> bool {
        self.convergence_suspended
    }

    pub fn desired_stopped_published(&self) -> bool {
        self.desired_stopped_published
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    pub fn runtime(&self, name: &'static str) -> Option<&TaskRuntime> {
        self.tasks
            .iter()
            .find(|task| task.spec.name == name)
            .map(|task| &task.runtime)
    }

    pub fn tasks(&self) -> &[RegisteredTask] {
        &self.tasks
    }

    pub fn on_task_started(&mut self, name: &'static str) -> Result<(), LifecycleError> {
        self.clear_failure();
        let runtime = self.runtime_mut(name)?;
        runtime.state = TaskState::Running;
        self.recompute_state();
        Ok(())
    }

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
        let rendered = crate::logging::redact_error(&error.to_string());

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
                        self.egress_desired = false;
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

    pub fn apply_desired(&mut self, command: DesiredCommand) -> SupervisorAction {
        match command {
            DesiredCommand::Shutdown => {
                self.begin_shutdown();
                SupervisorAction::None
            }
            DesiredCommand::StartEgress => {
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

    pub fn set_actual_egress(&mut self, egress: ActualEgress) {
        self.egress = egress;
    }

    pub fn note_spawn_failed(&mut self) {
        self.egress_desired = false;
        self.egress = ActualEgress::Stopped;
        self.convergence_suspended = false;
        self.desired_stopped_published = true;
    }

    pub fn begin_shutdown(&mut self) {
        self.shutting_down = true;
        self.convergence_suspended = true;
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrainOutcome {
    Joined,
    Timeout,
    Disconnected,
    Panicked,
    Detached,
    NotRunning,
}

impl DrainOutcome {
    pub fn is_joined(self) -> bool {
        matches!(self, Self::Joined)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Joined | Self::Panicked | Self::Disconnected | Self::Detached | Self::NotRunning
        )
    }

    fn severity(self) -> u8 {
        match self {
            Self::Joined => 0,
            Self::NotRunning => 1,
            Self::Timeout => 2,
            Self::Detached => 3,
            Self::Disconnected => 4,
            Self::Panicked => 5,
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::NotRunning, other) => other,
            (this, Self::NotRunning) => this,
            _ if other.severity() > self.severity() => other,
            _ => self,
        }
    }
}

pub type JoinOutcome = DrainOutcome;

#[derive(Debug, Clone, Copy)]
pub struct BoundedJoin {
    deadline: Instant,
}

impl BoundedJoin {
    pub fn with_budget(budget: Duration) -> Self {
        Self {
            deadline: Instant::now() + budget,
        }
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn join_thread(&self, handle: JoinHandle<()>) -> DrainOutcome {
        while !handle.is_finished() {
            let remaining = self.remaining();
            if remaining.is_zero() {
                return DrainOutcome::Timeout;
            }
            thread::sleep(Duration::from_millis(2).min(remaining));
        }
        match handle.join() {
            Ok(()) => DrainOutcome::Joined,
            Err(_) => DrainOutcome::Panicked,
        }
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JoinRecord {
    pub stage: JoinStage,
    pub outcome: DrainOutcome,
    pub forced_retry: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainReport {
    pub steps: Vec<DrainStep>,
    pub joins: Vec<JoinRecord>,
    pub timed_out: Vec<JoinStage>,
    pub detached: Vec<JoinStage>,
    pub panicked: Vec<JoinStage>,
    pub disconnected: Vec<JoinStage>,
    pub outcome: DrainOutcome,
    pub published_desired_stopped: bool,
}

impl Default for DrainReport {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            joins: Vec::new(),
            timed_out: Vec::new(),
            detached: Vec::new(),
            panicked: Vec::new(),
            disconnected: Vec::new(),
            outcome: DrainOutcome::NotRunning,
            published_desired_stopped: false,
        }
    }
}

impl DrainReport {
    pub fn position(&self, step: DrainStep) -> Option<usize> {
        self.steps.iter().position(|candidate| *candidate == step)
    }
}

pub trait DrainHooks {
    fn stop_producers(&mut self);
    fn send_eos(&mut self);
    fn drain_filter(&mut self);
    fn drain_encoders(&mut self);
    fn drain_mux(&mut self);
    fn publish_desired_stopped(&mut self);
    fn join(&mut self, stage: JoinStage, timeout: Duration) -> DrainOutcome;
    fn force_unblock(&mut self, stage: JoinStage);
}

#[derive(Debug, Clone, Copy)]
pub struct DrainCoordinator {
    pub budget: Duration,
}

impl Default for DrainCoordinator {
    fn default() -> Self {
        Self {
            budget: DEFAULT_DRAIN_TIMEOUT,
        }
    }
}

impl DrainCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self { budget: timeout }
    }

    pub fn run<H: DrainHooks + ?Sized>(&self, hooks: &mut H) -> DrainReport {
        let mut report = DrainReport::default();
        let clock = BoundedJoin::with_budget(self.budget);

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

        report.steps.push(DrainStep::PublishDesiredStopped);
        hooks.publish_desired_stopped();
        report.published_desired_stopped = true;

        for stage in JoinStage::ORDER {
            report.steps.push(DrainStep::Join(stage));
            let outcome = hooks.join(stage, clock.remaining());
            let forced_retry = outcome == DrainOutcome::Timeout;
            if forced_retry {
                report.timed_out.push(stage);
                report.steps.push(DrainStep::ForceUnblock(stage));
                hooks.force_unblock(stage);
                report.steps.push(DrainStep::Join(stage));
            }
            let final_outcome = if forced_retry {
                hooks.join(stage, clock.remaining())
            } else {
                outcome
            };
            match final_outcome {
                DrainOutcome::Panicked => report.panicked.push(stage),
                DrainOutcome::Disconnected => report.disconnected.push(stage),
                DrainOutcome::Detached => report.detached.push(stage),
                _ => {}
            }
            report.outcome = report.outcome.merge(final_outcome);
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
#[path = "lifecycle_test.rs"]
mod tests;
