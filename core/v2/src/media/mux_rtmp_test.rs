    use super::*;

    #[test]
    fn write_deadline_uses_a_monotonic_clock() {
        let deadline = WriteDeadline::new();
        assert!(!deadline.is_armed());
        deadline.arm(Duration::from_millis(50));
        assert!(deadline.is_armed());
        assert!(!deadline.expired());
        std::thread::sleep(Duration::from_millis(120));
        assert!(deadline.expired());
        assert_eq!(deadline.interrupt(), 1);
        assert!(deadline.aborted());
        deadline.disarm();
        assert!(!deadline.is_armed());
        assert_eq!(deadline.interrupt(), 0);
    }

    #[test]
    fn zero_stall_never_arms_a_wait_beyond_the_interval() {
        let deadline = WriteDeadline::new();
        deadline.arm(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        assert!(deadline.expired());
        deadline.disarm();
    }
