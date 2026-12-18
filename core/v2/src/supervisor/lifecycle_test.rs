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
        assert!(
            !supervisor.egress_desired(),
            "exhaustion is terminal and must clear desired so /status cannot stay running"
        );
    }

    #[test]
    fn spawn_failure_reconciles_desired_to_stopped() {
        let mut supervisor =
            Supervisor::new(vec![spec("media", RestartClass::Restartable)]).unwrap();
        supervisor.apply_desired(DesiredCommand::StartEgress);
        assert!(supervisor.egress_desired());
        supervisor.note_spawn_failed();
        assert!(!supervisor.egress_desired());
        assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
        assert!(supervisor.desired_stopped_published());
        assert!(!supervisor.convergence_suspended());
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
        fn join(&mut self, stage: JoinStage, _timeout: Duration) -> DrainOutcome {
            self.steps.push(DrainStep::Join(stage));
            self.joins.push(stage);
            if self.timeout_on == Some(stage) && !self.forced.contains(&stage) {
                DrainOutcome::Timeout
            } else {
                DrainOutcome::Joined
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
        assert_eq!(mux_record.outcome, DrainOutcome::Joined);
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
