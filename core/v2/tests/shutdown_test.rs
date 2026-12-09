//! Bounded shutdown coverage for CONTRACT §3/§5.
//!
//! The drain order is fixed by design §4.7: stop producers, send exactly one
//! EOS, drain filter/encoders/mux, publish `desired=stopped`, then perform
//! bounded joins in the canonical order.  A stage that misses its bound is
//! force-unblocked and retried once; it never blocks shutdown forever.

use std::time::Duration;

use strimserver_v2::supervisor::lifecycle::{
    BoundedJoin, DrainCoordinator, DrainHooks, DrainOutcome, DrainStep, JoinStage, Supervisor,
};
use strimserver_v2::supervisor::task::{
    ActualEgress, DesiredCommand, RestartClass, TaskSpec, ShutdownToken,
};

#[derive(Default)]
struct RecordingHooks {
    steps: Vec<DrainStep>,
    joins: Vec<JoinStage>,
    timeouts: Vec<Duration>,
    timeout_on: Option<JoinStage>,
    forced: Vec<JoinStage>,
    detach_after_force: bool,
    published: bool,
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
    fn join(&mut self, stage: JoinStage, timeout: Duration) -> DrainOutcome {
        self.steps.push(DrainStep::Join(stage));
        self.joins.push(stage);
        self.timeouts.push(timeout);
        if self.timeout_on == Some(stage) && !self.forced.contains(&stage) {
            DrainOutcome::Timeout
        } else if self.detach_after_force && self.forced.contains(&stage) {
            DrainOutcome::Detached
        } else {
            DrainOutcome::Joined
        }
    }
    fn force_unblock(&mut self, stage: JoinStage) {
        self.steps.push(DrainStep::ForceUnblock(stage));
        self.forced.push(stage);
    }
}

fn mux_supervisor() -> Supervisor {
    Supervisor::new(vec![TaskSpec {
        name: "mux",
        class: RestartClass::Restartable,
    }])
    .expect("unique task name")
}

#[test]
fn shutdown_orders_eos_drain_publish_and_canonical_joins() {
    let mut hooks = RecordingHooks::default();
    let report = DrainCoordinator::new().run(&mut hooks);

    let stop = report.position(DrainStep::StopProducers).unwrap();
    let eos = report.position(DrainStep::SendEos).unwrap();
    let filter = report.position(DrainStep::DrainFilter).unwrap();
    let encoders = report.position(DrainStep::DrainEncoders).unwrap();
    let mux = report.position(DrainStep::DrainMux).unwrap();
    let publish = report.position(DrainStep::PublishDesiredStopped).unwrap();
    let first_join = report.position(DrainStep::Join(JoinStage::Mux)).unwrap();

    assert!(stop < eos);
    assert!(eos < filter && eos < encoders);
    assert!(filter < encoders && encoders < mux);
    assert!(mux < publish);
    assert!(publish < first_join);
    assert!(report.published_desired_stopped);
    assert!(hooks.published);

    assert_eq!(hooks.joins, JoinStage::ORDER.to_vec());
    assert_eq!(
        report
            .joins
            .iter()
            .map(|record| record.stage)
            .collect::<Vec<_>>(),
        JoinStage::ORDER.to_vec()
    );
    assert_eq!(
        report.outcome,
        DrainOutcome::Joined,
        "a drain whose every join reaped cleanly must aggregate as Joined"
    );
}

#[test]
fn every_join_is_bounded_and_a_timeout_is_forced_then_retried_once() {
    let bound = Duration::from_millis(25);
    let mut hooks = RecordingHooks {
        timeout_on: Some(JoinStage::Mux),
        ..RecordingHooks::default()
    };
    let report = DrainCoordinator::with_timeout(bound).run(&mut hooks);

    assert_eq!(report.timed_out, vec![JoinStage::Mux]);
    assert_eq!(hooks.timeouts.len(), JoinStage::ORDER.len() + 1);
    assert!(
        hooks.timeouts.iter().all(|timeout| *timeout <= bound),
        "a shutdown join exceeded the shared drain budget"
    );
    let first = hooks.timeouts.first().copied().expect("first join bound");
    assert!(
        first <= bound && first > bound - Duration::from_millis(5),
        "the first join must receive (approximately) the full budget, got {first:?}"
    );
    assert!(
        hooks.timeouts[1] < first,
        "the retry must receive only the budget left, not a fresh per-stage timeout"
    );

    let mux = report
        .joins
        .iter()
        .find(|record| record.stage == JoinStage::Mux)
        .expect("mux join recorded");
    assert!(mux.forced_retry);
    assert_eq!(mux.outcome, DrainOutcome::Joined);
    assert_eq!(
        report
            .steps
            .iter()
            .filter(|step| **step == DrainStep::Join(JoinStage::Mux))
            .count(),
        2,
        "a timed-out stage must be joined exactly once more after force_unblock"
    );
    assert_eq!(
        report
            .steps
            .iter()
            .filter(|step| **step == DrainStep::ForceUnblock(JoinStage::Mux))
            .count(),
        1
    );

    assert!(DrainCoordinator::default().budget > Duration::ZERO);
}

#[test]
fn force_detached_stage_is_never_reported_as_joined() {
    let mut hooks = RecordingHooks {
        timeout_on: Some(JoinStage::Mux),
        detach_after_force: true,
        ..RecordingHooks::default()
    };
    let report = DrainCoordinator::with_timeout(Duration::from_millis(25)).run(&mut hooks);

    let mux = report
        .joins
        .iter()
        .find(|record| record.stage == JoinStage::Mux)
        .expect("mux join recorded");
    assert!(mux.forced_retry);
    assert_eq!(mux.outcome, DrainOutcome::Detached);
    assert_eq!(report.detached, vec![JoinStage::Mux]);
    assert_ne!(report.outcome, DrainOutcome::Joined);
    assert_eq!(report.outcome, DrainOutcome::Detached);
}

#[test]
fn bounded_join_classifies_joined_panic_and_timeout() {
    let joined = std::thread::spawn(|| {});
    assert_eq!(
        BoundedJoin::with_budget(Duration::from_secs(1)).join_thread(joined),
        DrainOutcome::Joined
    );

    let panicked = std::thread::spawn(|| panic!("boom"));
    assert_eq!(
        BoundedJoin::with_budget(Duration::from_secs(1)).join_thread(panicked),
        DrainOutcome::Panicked
    );

    let stuck = std::thread::spawn(|| std::thread::sleep(Duration::from_secs(30)));
    let started = std::time::Instant::now();
    assert_eq!(
        BoundedJoin::with_budget(Duration::from_millis(30)).join_thread(stuck),
        DrainOutcome::Timeout
    );
    assert!(started.elapsed() >= Duration::from_millis(30));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn supervisor_run_shutdown_releases_convergence_only_after_the_drain() {
    let mut supervisor = mux_supervisor();
    supervisor.apply_desired(DesiredCommand::StartEgress);
    supervisor.apply_desired(DesiredCommand::Shutdown);

    assert!(supervisor.is_shutting_down());
    assert!(supervisor.convergence_suspended());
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
    assert!(!supervisor.is_shutting_down());
    assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
}

#[test]
fn shutdown_token_is_shared_and_hard_cancellation_is_idempotent() {
    let token = ShutdownToken::new();
    let observer = token.clone();

    assert!(!observer.is_cancelled());
    assert!(!observer.is_stop_requested());
    token.cancel();
    token.cancel();
    assert!(observer.is_cancelled());
    // Hard cancel does not imply the soft request happened first.
    assert!(!observer.is_stop_requested());
}

#[test]
fn soft_stop_and_hard_cancel_are_independent_flags() {
    let token = ShutdownToken::new();
    let observer = token.clone();

    token.request_stop();
    token.request_stop();
    assert!(observer.is_stop_requested());
    assert!(!observer.is_cancelled(), "a soft stop must not abort blocking I/O");

    // The hard flag is what the SRT/demuxer/pacer paths observe.
    let hard = token.hard_flag();
    assert!(!hard.load(std::sync::atomic::Ordering::Acquire));
    token.cancel();
    assert!(hard.load(std::sync::atomic::Ordering::Acquire));
}
