use std::time::{Duration, Instant};

use serde::Serialize;

use super::idle::{
    IdleConfig, IdleState, IdleTracker, IdleUpdate, InstanceIdleSnapshot,
};
use super::timer::{TimerError, TimerModel, TimerSnapshot, TimerState};
use crate::media::timer_clock::{AnchorPolicy, MediaTimerClock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PathStatus {
    Unknown,
    Ready,
    NotReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StageState {
    Running,
    Stopped,
}

pub use crate::health::{
    ControlHealth, GpuHealth, HealthReason, HealthSnapshot, HealthStatus, SrtHealth,
    SupervisorHealth,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathsStatus {
    pub ingress0: PathStatus,
    pub normalized: PathStatus,
}

impl Default for PathsStatus {
    fn default() -> Self {
        Self {
            ingress0: PathStatus::Unknown,
            normalized: PathStatus::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathEvent {
    pub ingress0: Option<PathStatus>,
    pub normalized: Option<PathStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StagesStatus {
    pub mediamtx: StageStatus,
    pub normalize: StageStatus,
    pub scale_and_egress: StageStatus,
    pub single_stage_egress: EgressStageStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusSnapshot {
    pub paths: PathsStatus,
    pub stages: StagesStatus,
    pub timer: TimerSnapshot,
    pub health: HealthSnapshot,
    #[serde(rename = "instanceIdle")]
    pub instance_idle: InstanceIdleSnapshot,
}

#[derive(Debug, Clone)]
pub struct ControllerState {
    paths: PathsStatus,
    egress_desired: bool,
    egress_actual: bool,
    timer: TimerModel,
    clock: MediaTimerClock,
    health: HealthSnapshot,
    restart_count: i64,
    last_error: Option<String>,
    last_exit: Option<String>,
    dropped_frames: i64,
    reconnect_count: i64,
    idle: IdleTracker,
}

impl ControllerState {
    pub fn new(default_target: Duration) -> Self {
        Self::with_timer_clock(default_target, MediaTimerClock::new())
    }

    pub fn with_timer_clock(default_target: Duration, clock: MediaTimerClock) -> Self {
        Self::with_timer_clock_and_idle(
            default_target,
            clock,
            IdleConfig::default(),
            Instant::now(),
        )
    }

    pub fn with_timer_clock_and_idle(
        default_target: Duration,
        clock: MediaTimerClock,
        idle_config: IdleConfig,
        started_at: Instant,
    ) -> Self {
        Self {
            paths: PathsStatus::default(),
            egress_desired: false,
            egress_actual: false,
            timer: TimerModel::new(default_target),
            clock,
            health: HealthSnapshot::starting(),
            restart_count: 0,
            last_error: None,
            last_exit: None,
            dropped_frames: 0,
            reconnect_count: 0,
            idle: IdleTracker::new(idle_config, started_at),
        }
    }

    pub fn timer_clock(&self) -> &MediaTimerClock {
        &self.clock
    }

    fn publish_timer_program(&mut self, rearmed_while_running: bool) {
        self.timer.generation = self.timer.generation.wrapping_add(1);
        let generation = self.timer.generation;
        let active = self.timer.state == TimerState::Running;
        let target_ticks = self.timer.target_ticks;
        let policy = if rearmed_while_running && active {
            AnchorPolicy::NextKeyframe
        } else {
            AnchorPolicy::FirstFrame
        };
        let not_before_pts = match policy {
            AnchorPolicy::NextKeyframe => self.clock.state.media_pts(),
            AnchorPolicy::FirstFrame => 0,
        };
        self.clock
            .program
            .publish(generation, active, target_ticks, policy, not_before_pts);
    }

    pub fn paths(&self) -> &PathsStatus {
        &self.paths
    }

    pub fn timer(&self) -> &TimerModel {
        &self.timer
    }

    pub fn health(&self) -> &HealthSnapshot {
        &self.health
    }

    pub fn health_mut(&mut self) -> &mut HealthSnapshot {
        &mut self.health
    }

    pub fn instance_idle(&self) -> InstanceIdleSnapshot {
        self.idle.snapshot()
    }

    /// Recompute the idle state from the current egress desired/actual bits.
    /// The control loop calls this on commands, events, and every reconcile
    /// tick so countdown transitions happen even with no client traffic.
    pub fn update_idle(&mut self, now: Instant) -> IdleUpdate {
        let update = self.idle.observe(now, self.egress_desired, self.egress_actual);
        if update.changed {
            let s = update.snapshot;
            let level_message = format!(
                "state={} previous={} idle_sec={} remaining_sec={} grace_remaining_sec={} warn_after_sec={} terminate_after_sec={}",
                s.state.as_str(),
                update.previous_state.as_str(),
                s.idle_sec,
                s.remaining_sec,
                s.grace_remaining_sec,
                s.warn_after_sec,
                s.terminate_after_sec,
            );
            match s.state {
                IdleState::IdleWarning | IdleState::TerminationPending => {
                    log::warn!(target: "instance_idle", "{level_message}");
                }
                _ => {
                    log::info!(target: "instance_idle", "{level_message}");
                }
            }
        }
        update
    }

    pub fn egress_desired(&self) -> bool {
        self.egress_desired
    }

    pub fn egress_actual(&self) -> bool {
        self.egress_actual
    }

    pub fn set_egress_desired(&mut self, desired: bool) {
        self.egress_desired = desired;
    }

    pub fn reconcile_terminal_stopped(&mut self) {
        self.egress_desired = false;
        self.timer.stop();
        self.publish_timer_program(false);
    }

    pub fn set_ingress0(&mut self, status: PathStatus) {
        self.paths.ingress0 = status;
    }

    pub fn set_normalized(&mut self, status: PathStatus) {
        self.paths.normalized = status;
    }

    pub fn arm_timer(&mut self, duration_secs: i64) -> Result<(), TimerError> {
        let was_running = self.timer.state == TimerState::Running;
        self.timer.arm(duration_secs, self.egress_actual)?;
        self.publish_timer_program(was_running);
        Ok(())
    }

    pub fn clear_timer(&mut self) {
        self.timer.clear();
        self.publish_timer_program(false);
    }

    pub fn start_egress(&mut self, duration_secs: Option<i64>) -> Result<(), TimerError> {
        let was_running = self.timer.state == TimerState::Running;
        self.timer.start(duration_secs, self.egress_actual)?;
        self.egress_desired = true;
        self.publish_timer_program(was_running);
        Ok(())
    }

    pub fn stop_egress(&mut self) {
        self.egress_desired = false;
        self.timer.stop();
        self.publish_timer_program(false);
    }

    pub fn set_egress_actual_running(&mut self) {
        let was_running = self.timer.state == TimerState::Running;
        self.egress_actual = true;
        self.timer.on_actual_running();
        if !was_running && self.timer.state == TimerState::Running {
            self.publish_timer_program(false);
        }
    }

    pub fn set_egress_actual_stopped(&mut self) {
        self.egress_actual = false;
        let changed = self.timer.on_actual_stopped();
        if changed {
            self.publish_timer_program(false);
        }
    }

    pub fn set_egress_actual(&mut self, running: bool) {
        if running {
            self.set_egress_actual_running();
        } else {
            self.set_egress_actual_stopped();
        }
    }

    pub fn expire(&mut self, generation: u64) -> bool {
        let expired = self.timer.expire(generation);
        if expired {
            self.egress_desired = false;
            self.publish_timer_program(false);
        }
        expired
    }

    pub fn record_restart(&mut self, last_error: Option<String>, last_exit: Option<String>) {
        self.restart_count = self.restart_count.saturating_add(1);
        self.last_error = redact_last_error(last_error);
        self.last_exit = last_exit;
    }

    pub fn set_last_error(&mut self, last_error: Option<String>) {
        self.last_error = redact_last_error(last_error);
    }

    pub fn set_last_exit(&mut self, last_exit: Option<String>) {
        self.last_exit = last_exit;
    }

    pub fn add_dropped_frames(&mut self, frames: i64) {
        self.dropped_frames = self.dropped_frames.saturating_add(frames.max(0));
    }

    pub fn set_dropped_frames(&mut self, frames: i64) {
        self.dropped_frames = frames.max(0);
    }

    pub fn set_reconnect_count(&mut self, count: i64) {
        self.reconnect_count = count.max(0);
    }

    pub fn increment_reconnect_count(&mut self) {
        self.reconnect_count = self.reconnect_count.saturating_add(1);
    }

    pub fn snapshot(&self) -> StatusSnapshot {
        StatusSnapshot {
            paths: self.paths.clone(),
            stages: StagesStatus {
                mediamtx: StageStatus::STOPPED,
                normalize: StageStatus::STOPPED,
                scale_and_egress: StageStatus::STOPPED,
                single_stage_egress: EgressStageStatus {
                    desired: stage_state(self.egress_desired),
                    actual: stage_state(self.egress_actual),
                    restart_count: self.restart_count,
                    last_error: self.last_error.clone(),
                    last_exit: self.last_exit.clone(),
                    dropped_frames: self.dropped_frames,
                    reconnect_count: self.reconnect_count,
                },
            },
            timer: self.timer.snapshot(&self.clock),
            health: self.health.clone(),
            instance_idle: self.idle.snapshot(),
        }
    }

}

fn redact_last_error(last_error: Option<String>) -> Option<String> {
    last_error.map(|error| crate::logging::redact_error(&error))
}

pub fn seeded_state(default_target: Duration) -> ControllerState {
    ControllerState::new(default_target)
}

pub fn seeded_state_with_clock(
    default_target: Duration,
    clock: MediaTimerClock,
) -> ControllerState {
    ControllerState::with_timer_clock(default_target, clock)
}

pub fn seeded_state_with_clock_and_idle(
    default_target: Duration,
    clock: MediaTimerClock,
    idle_config: IdleConfig,
    started_at: Instant,
) -> ControllerState {
    ControllerState::with_timer_clock_and_idle(default_target, clock, idle_config, started_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY_SECRET: &str = "w7-redaction-bridge-canary";

    fn last_error(state: &ControllerState) -> Option<String> {
        state.snapshot().stages.single_stage_egress.last_error
    }

    #[test]
    fn record_restart_redacts_rtmp_credentials_at_the_writer() {
        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.record_restart(
            Some(
                "rtmp://publisher:hunter2@ingest.example.test/live/stream-key failed"
                    .to_owned(),
            ),
            Some("exit 1".to_owned()),
        );

        let stored = last_error(&state).expect("last error was stored");
        assert!(!stored.contains("hunter2"));
        assert!(!stored.contains("stream-key"));
        assert!(stored.contains("rtmp://ingest.example.test/REDACTED"));
        assert_eq!(state.snapshot().stages.single_stage_egress.restart_count, 1);
    }

    #[test]
    fn record_restart_redacts_an_installed_secret_at_the_writer() {
        crate::logging::add_secret(CANARY_SECRET);

        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.record_restart(
            Some(format!("mux refused secret={CANARY_SECRET}")),
            Some("exit 2".to_owned()),
        );

        let stored = last_error(&state).expect("last error was stored");
        assert!(!stored.contains(CANARY_SECRET));
        assert!(stored.contains("REDACTED"));
    }

    #[test]
    fn set_last_error_redacts_the_real_writer_path() {
        crate::logging::add_secret(CANARY_SECRET);

        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.set_last_error(Some(format!(
            "rtmp://user:pw@host.test/live/x rejected {CANARY_SECRET}"
        )));

        let stored = last_error(&state).expect("last error was stored");
        assert!(!stored.contains(CANARY_SECRET));
        assert!(!stored.contains(":pw@"));
        assert!(stored.contains("rtmp://host.test/REDACTED"));
        assert_eq!(state.snapshot().stages.single_stage_egress.restart_count, 0);
    }

    #[test]
    fn terminal_reconcile_clears_desired_and_stops_the_timer() {
        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.start_egress(Some(60)).expect("start is valid");
        assert!(state.egress_desired());
        assert_eq!(state.snapshot().timer.state, TimerState::Armed);

        state.reconcile_terminal_stopped();

        assert!(!state.egress_desired());
        assert_eq!(
            state.snapshot().stages.single_stage_egress.desired,
            StageState::Stopped
        );
        assert_eq!(state.snapshot().timer.state, TimerState::Idle);
    }

    #[test]
    fn adopting_the_supervisor_desired_bit_overrides_stale_intent() {
        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.start_egress(Some(60)).expect("start is valid");
        assert!(state.egress_desired());
        state.set_egress_desired(false);
        assert!(!state.egress_desired());
        assert_eq!(
            state.snapshot().stages.single_stage_egress.desired,
            StageState::Stopped
        );
    }

    #[test]
    fn none_last_error_stays_none() {
        let mut state = ControllerState::new(Duration::from_secs(3_600));
        state.set_last_error(None);
        assert!(last_error(&state).is_none());
    }
}
