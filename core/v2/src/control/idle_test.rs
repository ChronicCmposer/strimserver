    use super::*;

    fn cfg(grace: u64, warn: u64, terminate: u64, final_grace: u64) -> IdleConfig {
        IdleConfig {
            grace: Duration::from_secs(grace),
            warn: Duration::from_secs(warn),
            terminate: Duration::from_secs(terminate),
            termination_grace: Duration::from_secs(final_grace),
        }
    }

    fn at(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn default_config_values_match_contract() {
        let c = IdleConfig::default();
        assert_eq!(c.grace, Duration::from_secs(600));
        assert_eq!(c.warn, Duration::from_secs(1200));
        assert_eq!(c.terminate, Duration::from_secs(1800));
        assert_eq!(c.termination_grace, Duration::from_secs(60));
        assert!(c.enabled());
    }

    #[test]
    fn state_strings_are_exact() {
        assert_eq!(IdleState::AutoTerminateDisabled.as_str(), "auto_terminate_disabled");
        assert_eq!(IdleState::EgressRunning.as_str(), "egress_running");
        assert_eq!(IdleState::BootGrace.as_str(), "boot_grace");
        assert_eq!(IdleState::IdleBelowWarning.as_str(), "idle_below_warning");
        assert_eq!(IdleState::IdleWarning.as_str(), "idle_warning");
        assert_eq!(IdleState::TerminationPending.as_str(), "termination_pending");
    }

    #[test]
    fn disabled_mode_never_starts_termination_and_zeroes_remaining() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(1, 2, 0, 1), start);
        let u = t.observe(at(start, 10_000), false, false);
        assert_eq!(u.snapshot.state, IdleState::AutoTerminateDisabled);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert_eq!(u.snapshot.terminate_after_sec, 0);
        assert_eq!(u.snapshot.warn_after_sec, 2);
        assert_eq!(u.snapshot.grace_remaining_sec, 0);
        assert!(!u.start_termination);
        let u = t.observe(at(start, 20_000), true, true);
        assert_eq!(u.snapshot.state, IdleState::AutoTerminateDisabled);
        assert!(!u.start_termination);
    }

    #[test]
    fn egress_desired_or_actual_wins_and_resets_idle() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        let u = t.observe(at(start, 15), true, false);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.grace_remaining_sec, 0);

        let u = t.observe(at(start, 16), false, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);

        // Idle accrual restarts from zero when egress is observed stopped.
        let u = t.observe(at(start, 30), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5);
        let u = t.observe(at(start, 40), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 10);
    }

    #[test]
    fn boot_grace_pauses_accrual_and_counts_down() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(600, 1200, 1800, 60), start);
        let u = t.observe(at(start, 0), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 600);
        assert_eq!(u.snapshot.idle_sec, 0);
        // Boot grace + terminate + final grace.
        assert_eq!(u.snapshot.remaining_sec, 600 + 1800 + 60);
        assert_eq!(u.snapshot.warn_after_sec, 1200);
        assert_eq!(u.snapshot.terminate_after_sec, 1800);

        let u = t.observe(at(start, 599), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 1);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 1 + 1800 + 60);
    }

    #[test]
    fn boundaries_between_below_warning_warning_and_pending() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        // idle_since == start (grace 0)
        let u = t.observe(at(start, 9), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 9);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5 - 9);

        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 10);
        assert_eq!(u.snapshot.remaining_sec, 20 + 5 - 10);

        let u = t.observe(at(start, 19), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 19);
        assert_eq!(u.snapshot.remaining_sec, 5 + 1);

        // At idle == terminate, final grace begins (not yet due).
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.idle_sec, 20);
        assert_eq!(u.snapshot.remaining_sec, 5);
        assert!(!u.start_termination);

        // Final grace expires: one-shot start signal and countdown 0.
        let u = t.observe(at(start, 25), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(u.start_termination);

        // Repeated ticks never re-fire.
        let u = t.observe(at(start, 26), false, false);
        assert!(u.snapshot.state == IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(!u.start_termination);
    }

    #[test]
    fn warn_equal_terminate_goes_straight_to_pending() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 10, 0), start);
        let u = t.observe(at(start, 9), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        // termination grace 0 means the attempt starts immediately at threshold.
        assert!(u.start_termination);
        assert_eq!(u.snapshot.remaining_sec, 0);
    }

    #[test]
    fn zero_final_grace_starts_attempt_immediately() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 5, 10, 0), start);
        let u = t.observe(at(start, 10), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert!(u.start_termination);
        assert_eq!(u.snapshot.remaining_sec, 0);
    }

    #[test]
    fn egress_during_final_grace_cancels_pending_and_resets() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 30), start);
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert_eq!(u.snapshot.remaining_sec, 30);

        // Desired egress alone cancels pending even while actual is stopped.
        let u = t.observe(at(start, 40), true, false);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 0);
        assert!(!u.start_termination);

        // Stopping egress starts a fresh idle window from now.
        let u = t.observe(at(start, 50), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        assert_eq!(u.snapshot.remaining_sec, 20 + 30);
    }

    #[test]
    fn egress_after_attempt_started_resets_and_cancels_window() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 5, 10, 0), start);
        let u = t.observe(at(start, 10), false, false);
        assert!(u.start_termination);
        // Egress restarts while the attempt is in flight: state returns to
        // egress_running immediately; a later pending cycle can re-arm.
        let u = t.observe(at(start, 11), true, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        assert!(!u.start_termination);
        let u = t.observe(at(start, 21), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        let u = t.observe(at(start, 31), false, false);
        assert_eq!(u.snapshot.state, IdleState::TerminationPending);
        assert!(u.start_termination);
    }

    #[test]
    fn process_restart_restarts_boot_grace() {
        let first_start = Instant::now();
        let mut first = IdleTracker::new(cfg(600, 1200, 1800, 60), first_start);
        let u = first.observe(at(first_start, 700), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);

        // A new process (new tracker) always starts in boot grace.
        let restarted_at = at(first_start, 701);
        let mut second = IdleTracker::new(cfg(600, 1200, 1800, 60), restarted_at);
        let u = second.observe(at(restarted_at, 1), false, false);
        assert_eq!(u.snapshot.state, IdleState::BootGrace);
        assert_eq!(u.snapshot.grace_remaining_sec, 599);
    }

    #[test]
    fn boot_grace_egress_then_stop_after_grace_starts_accrual_at_stop() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(10, 5, 20, 0), start);
        // Egress runs across boot grace, then stops at t=15.
        let u = t.observe(at(start, 5), true, true);
        assert_eq!(u.snapshot.state, IdleState::EgressRunning);
        let u = t.observe(at(start, 15), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.idle_sec, 0);
        let u = t.observe(at(start, 20), false, false);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
        assert_eq!(u.snapshot.idle_sec, 5);
    }

    #[test]
    fn snapshot_serializes_exact_camel_case_fields() {
        let start = Instant::now();
        let t = IdleTracker::new(cfg(10, 20, 30, 5), start);
        let json = serde_json::to_value(t.snapshot()).expect("serialize");
        assert_eq!(json["state"], "boot_grace");
        for key in [
            "remainingSec",
            "idleSec",
            "graceRemainingSec",
            "warnAfterSec",
            "terminateAfterSec",
        ] {
            assert!(json.get(key).is_some(), "missing {key}: {json}");
            assert!(json[key].is_i64(), "{key} must be integer seconds: {json}");
        }
        assert!(json.get("state").is_some());
        assert!(json.get("instanceIdle").is_none());
    }

    #[test]
    fn transition_flag_fires_only_on_state_changes() {
        let start = Instant::now();
        let mut t = IdleTracker::new(cfg(0, 10, 20, 5), start);
        let u = t.observe(at(start, 1), false, false);
        assert!(!u.changed);
        assert_eq!(u.previous_state, IdleState::IdleBelowWarning);
        let u = t.observe(at(start, 10), false, false);
        assert!(u.changed);
        assert_eq!(u.previous_state, IdleState::IdleBelowWarning);
        assert_eq!(u.snapshot.state, IdleState::IdleWarning);
    }
