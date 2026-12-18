    use super::*;

    #[test]
    fn disarmed_deadline_never_aborts() {
        let deadline = Deadline::new();
        assert!(!deadline.should_abort(), "a fresh deadline is disarmed");
        deadline.arm(Duration::from_secs(1));
        deadline.disarm();
        assert!(!deadline.should_abort(), "disarm must clear the bound");
    }

    #[test]
    fn expiry_latches_the_abort() {
        let deadline = Deadline::new();
        deadline.arm(Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(2));
        assert!(deadline.should_abort(), "an expired bound must abort");
        assert!(deadline.is_aborted(), "the abort latches");
        deadline.disarm();
        assert!(!deadline.should_abort(), "disarm clears the latch");
    }

    #[test]
    fn a_not_yet_expired_deadline_does_not_abort() {
        let deadline = Deadline::new();
        deadline.arm(Duration::from_secs(60));
        assert!(!deadline.should_abort());
    }

    #[test]
    fn cancellation_aborts_without_expiry() {
        let flag = Arc::new(AtomicBool::new(false));
        let deadline = Deadline::with_cancel(flag.clone());
        assert!(!deadline.should_abort(), "not cancelled yet");
        flag.store(true, Ordering::Release);
        assert!(deadline.should_abort(), "a set cancel flag aborts");
    }

    #[test]
    fn set_cancel_rebinds_the_observed_flag() {
        let deadline = Deadline::with_cancel(Arc::new(AtomicBool::new(false)));
        assert!(!deadline.should_abort());
        deadline.set_cancel(Arc::new(AtomicBool::new(true)));
        assert!(deadline.should_abort(), "the rebound flag is observed");
    }
