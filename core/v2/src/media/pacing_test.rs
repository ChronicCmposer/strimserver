    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    const FRAME_90K: i64 = OUTPUT_TICKS_PER_SECOND / 60;

    #[derive(Clone)]
    struct FakeClock(Rc<Cell<Duration>>);

    impl MonotonicClock for FakeClock {
        fn now(&self) -> Duration {
            self.0.get()
        }
    }

    struct FakeSleeper {
        clock: Rc<Cell<Duration>>,
        sleeps: Rc<Cell<u64>>,
        cancel_after_first: Option<Arc<AtomicBool>>,
    }

    impl PacerSleeper for FakeSleeper {
        fn sleep(&mut self, duration: Duration) {
            self.clock.set(self.clock.get() + duration);
            self.sleeps.set(self.sleeps.get() + 1);
            if let Some(flag) = &self.cancel_after_first {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    fn controller() -> (
        PacingController<FakeClock, FakeSleeper>,
        Rc<Cell<Duration>>,
        Rc<Cell<u64>>,
        Arc<AtomicBool>,
    ) {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let sleeps = Rc::new(Cell::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let controller = PacingController::new(
            FakeClock(Rc::clone(&clock)),
            FakeSleeper {
                clock: Rc::clone(&clock),
                sleeps: Rc::clone(&sleeps),
                cancel_after_first: None,
            },
        );
        (controller, clock, sleeps, cancel)
    }

    #[test]
    fn d93_steady_60fps_sleep_totals_match_media_duration_minus_lead() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        const FRAMES: i64 = 180;
        for index in 0..FRAMES {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        let media = Duration::from_secs(3);
        let expected = media - INITIAL_LEAD;
        let actual = controller.total_slept();
        let tolerance = Duration::from_millis(40);
        assert!(
            actual >= expected - tolerance && actual <= expected + tolerance,
            "paced sleep {actual:?} must track media-minus-lead {expected:?}"
        );
    }

    #[test]
    fn d93_initial_lead_is_burst_without_sleep() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        for index in 0..=30 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        assert_eq!(
            controller.sleeps(),
            0,
            "the initial lead must not be delayed"
        );
    }

    #[test]
    fn d93_pacing_continues_across_a_loop_without_reanchoring() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        for index in 0..120 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        let expected = Duration::from_secs(2) - INITIAL_LEAD;
        let actual = controller.total_slept();
        let tolerance = Duration::from_millis(40);
        assert!(
            actual >= expected - tolerance && actual <= expected + tolerance,
            "a continuous loop must keep pacing: {actual:?} vs {expected:?}"
        );
    }

    #[test]
    fn d93_reanchor_at_a_source_switch_removes_the_catch_up_burst_or_stall() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        for index in 0..60 {
            let _ = controller.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
        }
        controller.request_reanchor();
        let before = controller.total_slept();
        let result = controller.pace(VideoSource::Offline, 10_000_000, &cancel);
        assert_eq!(result, PaceResult::Anchored);
        assert_eq!(controller.total_slept(), before);
    }

    #[test]
    fn d93_sanity_bound_reanchors_instead_of_sleeping() {
        let (mut controller, _clock, _sleeps, cancel) = controller();
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        let result = controller.pace(VideoSource::Offline, 10 * OUTPUT_TICKS_PER_SECOND, &cancel);
        match result {
            PaceResult::Reanchored { requested } => {
                assert!(requested > MAX_SINGLE_WAIT, "{requested:?}");
            }
            other => panic!("expected a sanity re-anchor, got {other:?}"),
        }
        assert_eq!(controller.sleeps(), 0);
        assert_eq!(controller.total_slept(), Duration::ZERO);
    }

    #[test]
    fn d93_behind_real_time_never_sleeps() {
        let (mut controller, clock, _sleeps, cancel) = controller();
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        clock.set(Duration::from_secs(1));
        let result = controller.pace(VideoSource::Offline, FRAME_90K, &cancel);
        match result {
            PaceResult::Behind { lag, warned } => {
                assert!(lag >= Duration::from_millis(900), "{lag:?}");
                assert!(warned, "the first behind-real-time frame warns");
            }
            other => panic!("expected behind-real-time, got {other:?}"),
        }
        assert_eq!(controller.sleeps(), 0);
        assert_eq!(controller.total_slept(), Duration::ZERO);
    }

    #[test]
    fn d93_cancellation_interrupts_a_wait_within_one_slice() {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let sleeps = Rc::new(Cell::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut controller = PacingController::new(
            FakeClock(Rc::clone(&clock)),
            FakeSleeper {
                clock: Rc::clone(&clock),
                sleeps: Rc::clone(&sleeps),
                cancel_after_first: Some(Arc::clone(&cancel)),
            },
        );
        let _ = controller.pace(VideoSource::Offline, 0, &cancel);
        let result = controller.pace(VideoSource::Offline, OUTPUT_TICKS_PER_SECOND, &cancel);
        match result {
            PaceResult::Cancelled { slept } => {
                assert_eq!(slept, WAIT_SLICE, "one slice, then cancellation");
            }
            other => panic!("expected cancellation, got {other:?}"),
        }
        assert_eq!(sleeps.get(), 1);
    }

    #[test]
    fn d93_live_source_is_never_delayed() {
        let (mut controller, _clock, sleeps, cancel) = controller();
        for index in 0..180 {
            let result = controller.pace(VideoSource::Live, index * FRAME_90K, &cancel);
            assert_eq!(result, PaceResult::NotPaced);
        }
        assert_eq!(sleeps.get(), 0, "live publisher pacing is authoritative");
        assert_eq!(controller.sleeps(), 0);
    }
