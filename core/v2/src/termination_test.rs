    use super::*;

    fn policy() -> RetryPolicy {
        RetryPolicy {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(8),
            jitter_max: Duration::from_secs(0),
            log_interval: Duration::from_secs(10),
        }
    }

    #[test]
    fn success_calls_own_instance_id_and_logs_once() {
        let mut ids = Vec::new();
        let mut api = |id: &str| {
            ids.push(id.to_owned());
            Ok(())
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-own123",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(ids, vec!["i-own123".to_owned()]);
        assert!(sleeps.is_empty());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, TerminationLogKind::Success);
        assert!(logs[0].1.contains("i-own123"));
    }

    #[test]
    fn failure_then_success_retries_once() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            if calls == 1 {
                Err(TerminationFailure {
                    rc: 121,
                    code: "ServiceUnavailable".to_owned(),
                    message: "try again".to_owned(),
                })
            } else {
                Ok(())
            }
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-1",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(calls, 2);
        assert_eq!(sleeps, vec![Duration::from_secs(1)]);
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].0, TerminationLogKind::Failure);
        assert_eq!(logs[1].0, TerminationLogKind::Success);
    }

    #[test]
    fn backoff_is_bounded_exponential_and_rate_limits_logs() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            Err(TerminationFailure {
                rc: 121,
                code: "X".to_owned(),
                message: "boom".to_owned(),
            })
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            sleeps.len() < 8
        };
        let mut jitter = |max: u64| max; // always max jitter
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let mut p = policy();
        p.jitter_max = Duration::from_millis(250);
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-2",
            &p,
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Stopped);
        let expected = vec![
            Duration::from_millis(1_250),
            Duration::from_millis(2_250),
            Duration::from_millis(4_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
        ];
        assert_eq!(sleeps, expected);
        assert_eq!(calls, 8);
        // Rate-limited: first failure logs at elapsed 0, next only at >=10s.
        assert!(logs.len() < calls, "logs={} calls={}", logs.len(), calls);
        assert_eq!(logs[0].0, TerminationLogKind::Failure);
        assert!(logs[0].1.contains("next_retry_in_ms=1250"));
    }

    #[test]
    fn egress_restart_before_retry_aborts_without_sleeping() {
        use std::cell::Cell;
        let armed = Cell::new(true);
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            armed.set(false); // egress restarts while the in-flight call runs
            Err(TerminationFailure {
                rc: 121,
                code: String::new(),
                message: "failed".to_owned(),
            })
        };
        let gate = || armed.get();
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-3",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Aborted);
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn gate_false_before_attempt_makes_no_call() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            Ok(())
        };
        let gate = || false;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut log = |_k, _m: &str| {};
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-4",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Aborted);
        assert_eq!(calls, 0);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn in_flight_success_is_committed_even_if_gate_closes() {
        use std::cell::Cell;
        let gate_open = Cell::new(true);
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            gate_open.set(false);
            Ok(())
        };
        let gate = || gate_open.get();
        let mut sleep = |_d: Duration| true;
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-5",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(calls, 1);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, TerminationLogKind::Success);
    }

    #[test]
    fn failure_logs_are_redacted() {
        logging::add_secret("super-secret-token-value");
        let mut api = |_id: &str| {
            Err(TerminationFailure {
                rc: 121,
                code: "Err".to_owned(),
                message: "secret=super-secret-token-value".to_owned(),
            })
        };
        let gate = || true;
        let mut sleep = |_d: Duration| false;
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-6",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Stopped);
        let joined = logs
            .iter()
            .map(|(_, m)| m.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains("super-secret-token-value"), "{joined}");
        assert!(joined.contains("REDACTED"), "{joined}");
    }
