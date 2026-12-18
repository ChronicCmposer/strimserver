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
