    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn five_attempts_then_exhausted() {
        let base = t0();
        let mut backoff = Backoff::seeded(7);
        for attempt in 1..=MAX_ATTEMPTS {
            match backoff.record_failure(base) {
                BackoffOutcome::Retry { attempt: got, delay } => {
                    assert_eq!(got, attempt as u32);
                    assert!(delay >= BASE_DELAYS[attempt - 1]);
                    assert!(delay <= MAX_DELAY);
                }
                BackoffOutcome::Exhausted { .. } => panic!("premature exhaustion"),
            }
        }
        assert_eq!(
            backoff.record_failure(base),
            BackoffOutcome::Exhausted { attempts: 5 }
        );
    }

    #[test]
    fn window_is_rolling_60s() {
        let base = t0();
        let mut backoff = Backoff::seeded(1);
        for _ in 0..MAX_ATTEMPTS {
            let _ = backoff.record_failure(base);
        }
        match backoff.record_failure(base + WINDOW) {
            BackoffOutcome::Retry { attempt, .. } => assert_eq!(attempt, 1),
            other => panic!("expected retry, got {other:?}"),
        }
    }

    #[test]
    fn healthy_60s_resets_window() {
        let base = t0();
        let mut backoff = Backoff::seeded(3);
        for _ in 0..MAX_ATTEMPTS {
            let _ = backoff.record_failure(base);
        }
        backoff.note_running(base + Duration::from_secs(1));
        assert!(!backoff.reset_if_healthy(base + Duration::from_secs(30)));
        assert!(backoff.reset_if_healthy(base + Duration::from_secs(61)));
        assert_eq!(
            backoff.attempts_in_window(base + Duration::from_secs(61)),
            0
        );
        match backoff.record_failure(base + Duration::from_secs(62)) {
            BackoffOutcome::Retry { attempt, .. } => assert_eq!(attempt, 1),
            other => panic!("expected retry, got {other:?}"),
        }
    }

    #[test]
    fn deterministic_for_same_seed() {
        let base = t0();
        let mut a = Backoff::seeded(42);
        let mut b = Backoff::seeded(42);
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(a.record_failure(base), b.record_failure(base));
        }
    }

    #[test]
    fn delay_capped_at_five_seconds() {
        let mut jitter = Jitter::seeded(9);
        for _ in 0..100 {
            assert!(jitter.delay_for(Duration::from_secs(4)) <= MAX_DELAY);
        }
    }
