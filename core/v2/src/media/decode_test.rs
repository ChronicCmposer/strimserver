    use super::*;

    struct ScriptedDecoder {
        receives: usize,
    }

    impl VideoDecoder for ScriptedDecoder {
        fn send_packet(&mut self, _packet: &Packet) -> Result<(), AvError> {
            Ok(())
        }

        fn receive_frame(&mut self) -> Result<Option<Frame>, AvError> {
            self.receives += 1;
            Ok(None)
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn decode_timing_splits_send_from_each_receive_block() {
        use std::collections::VecDeque;

        let mut clock = VecDeque::from([10u64, 20, 30, 40]);
        let mut now = move || clock.pop_front().expect("scripted tick");
        let mut decoder = ScriptedDecoder { receives: 0 };
        let mut tracker = DecodeErrorTracker::new();
        let mut out = Vec::new();
        let packet = Packet::new_with_payload(16, 9000, 9000, true).expect("packet");
        let mut timing = DecodeTiming::default();

        let action = decode_packet_timed(
            &mut decoder,
            &packet,
            SourceId::Live,
            1,
            &mut tracker,
            &mut out,
            &mut timing,
            &mut now,
        );

        assert_eq!(action, DecodeAction::Continue);
        assert_eq!(decoder.receives, 1);
        assert_eq!(timing.send_enter_ns, 10);
        assert_eq!(timing.send_exit_ns, 20);
        assert_eq!(timing.receive_enter_ns, 30);
        assert_eq!(timing.receive_exit_ns, 40);
        assert_eq!(timing.receive_wait_ns, 10, "one 10 ns receive block");
        assert_eq!(timing.decode_enter_ns(), 10);
        assert_eq!(timing.decode_exit_ns(), 40);
    }

    #[test]
    fn liveness_ignores_an_absence_shorter_than_the_window() {
        let mut tracker = AudioLivenessTracker::new();
        tracker.note_frame(0);
        assert_eq!(tracker.observe_media(500_000), Liveness::Alive);
        assert_eq!(tracker.observe_media(1_500_000), Liveness::Alive);
        assert_eq!(
            tracker.observe_media(2_000_001),
            Liveness::Stalled {
                silent_for_us: 2_000_001
            }
        );
    }

    #[test]
    fn liveness_grants_startup_grace_before_the_window() {
        let mut tracker = AudioLivenessTracker::new();
        assert_eq!(tracker.observe_media(10_000_000), Liveness::Alive);
        assert_eq!(
            tracker.observe_media(10_000_000 + AUDIO_LIVENESS_WINDOW_US),
            Liveness::Alive,
            "exactly at the window is not yet past it"
        );
        assert_eq!(
            tracker.observe_media(10_000_001 + AUDIO_LIVENESS_WINDOW_US),
            Liveness::Stalled {
                silent_for_us: AUDIO_LIVENESS_WINDOW_US + 1
            }
        );
    }

    #[test]
    fn liveness_latches_one_stall_per_episode_and_note_frame_clears_it() {
        let mut tracker = AudioLivenessTracker::new();
        tracker.note_frame(0);
        let window = AUDIO_LIVENESS_WINDOW_US;
        assert_eq!(
            tracker.observe_media(window + 1),
            Liveness::Stalled {
                silent_for_us: window + 1
            }
        );
        assert_eq!(tracker.observe_media(window + 500_000), Liveness::Alive);
        assert_eq!(tracker.observe_media(window + 2_000_000), Liveness::Alive);

        tracker.note_frame(window + 2_000_000);
        assert_eq!(
            tracker.observe_media(2 * window + 2_000_001),
            Liveness::Stalled {
                silent_for_us: window + 1
            }
        );
    }

    #[test]
    fn liveness_reset_clears_the_reference_and_latch() {
        let mut tracker = AudioLivenessTracker::new();
        tracker.note_frame(0);
        assert!(matches!(
            tracker.observe_media(AUDIO_LIVENESS_WINDOW_US + 1),
            Liveness::Stalled { .. }
        ));
        tracker.reset();
        assert_eq!(tracker.observe_media(0), Liveness::Alive);
        assert_eq!(
            tracker.observe_media(AUDIO_LIVENESS_WINDOW_US),
            Liveness::Alive
        );
    }

    #[test]
    fn liveness_treats_backward_media_time_as_alive_and_rebaselines() {
        let mut tracker = AudioLivenessTracker::new();
        tracker.note_frame(5_000_000);
        assert_eq!(tracker.observe_media(1_000_000), Liveness::Alive);
        assert_eq!(
            tracker.observe_media(1_000_000 + AUDIO_LIVENESS_WINDOW_US + 1),
            Liveness::Stalled {
                silent_for_us: AUDIO_LIVENESS_WINDOW_US + 1
            }
        );
    }

    #[test]
    fn liveness_saturates_at_the_i64_extremes() {
        let mut tracker = AudioLivenessTracker::new();
        tracker.note_frame(0);
        assert_eq!(
            tracker.observe_media(i64::MAX),
            Liveness::Stalled {
                silent_for_us: i64::MAX
            }
        );
        tracker.reset();
        assert_eq!(tracker.observe_media(i64::MIN), Liveness::Alive);
        tracker.note_frame(i64::MIN);
        assert_eq!(
            tracker.observe_media(AUDIO_LIVENESS_WINDOW_US + 1),
            Liveness::Stalled {
                silent_for_us: AUDIO_LIVENESS_WINDOW_US + 1
            }
        );
    }

    #[test]
    fn total_errors_spans_burst_resets_and_decoder_restarts() {
        let mut tracker = DecodeErrorTracker::new();
        assert_eq!(tracker.record_error(0), DecodeAction::Continue);
        assert_eq!(tracker.errors(), 1);
        assert_eq!(tracker.total_errors(), 1);

        assert_eq!(
            tracker.record_error(DECODE_ERROR_WINDOW_US + 1_000_000),
            DecodeAction::Continue
        );
        assert_eq!(tracker.errors(), 1, "the burst count restarts");
        assert_eq!(tracker.total_errors(), 2, "the total keeps both errors");

        tracker.reset();
        assert_eq!(tracker.errors(), 0);
        assert_eq!(
            tracker.total_errors(),
            2,
            "a decoder restart must not erase the lifetime total"
        );
    }
