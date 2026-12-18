    use super::*;

    fn assert_monotonic(values: &[i64]) {
        for pair in values.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "timestamp went backward: {} then {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn video_pts_stay_monotonic_across_switch_and_discontinuity() {
        let mut rebaser = OutputRebaser::new();

        let mut emitted = vec![
            rebaser.rebase_video(0),
            rebaser.rebase_video(3_000),
        ];
        assert_eq!(emitted, vec![0, 3_000]);

        rebaser.on_source_switch();
        emitted.push(rebaser.rebase_video(0));
        emitted.push(rebaser.rebase_video(1_500));
        assert_eq!(&emitted[2..], &[4_500, 6_000]);

        rebaser.on_discontinuity();
        let after_jump = rebaser.rebase_video(999_999);
        assert_eq!(after_jump, 7_500);
        emitted.push(after_jump);

        assert_monotonic(&emitted);
        assert_eq!(rebaser.next_video_out(), 9_000);
    }

    #[test]
    fn video_backward_jitter_never_decreases_output() {
        let mut rebaser = OutputRebaser::new();
        let outputs = [
            rebaser.rebase_video(0),
            rebaser.rebase_video(1_500),
            rebaser.rebase_video(1_000),
            rebaser.rebase_video(3_000),
        ];
        assert_monotonic(&outputs);
    }

    #[test]
    fn audio_dts_stay_monotonic_across_silence_audio_silence() {
        let mut rebaser = OutputRebaser::new();
        rebaser.rebase_video(0);

        let mut outputs = Vec::new();
        let mut samples = 0;
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 1_024));
            samples += 1_024;
        }
        for _ in 0..2 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }

        assert_monotonic(&outputs);
        assert_eq!(outputs[1] - outputs[0], 900);
        assert_eq!(outputs[4] - outputs[3], 1_920);
    }

    #[test]
    fn audio_alignment_preserves_video_offset() {
        let mut rebaser = OutputRebaser::new();
        rebaser.rebase_video(0);
        assert_eq!(rebaser.rebase_audio(0, 1_024), 1_500);
        assert_eq!(rebaser.next_audio_out(), 1_500 + 1_920);
    }

    #[test]
    fn audio_packet_clock_never_follows_an_encoder_restart_backward() {
        let mut clock = AudioPacketClock::new();
        let mut stamped = Vec::new();
        for frame in 0..4 {
            stamped.push(clock.stamp(frame * 1_024, 1_024));
        }
        stamped.push(clock.stamp(4_096, 1_024));
        stamped.push(clock.stamp(0, 1_024));
        assert_monotonic(&stamped);
    }

    #[test]
    fn audio_discontinuity_reanchors_without_going_back() {
        let mut rebaser = OutputRebaser::new();
        for _ in 0..4 {
            rebaser.rebase_video(0);
        }
        let before = rebaser.rebase_audio(0, 1_024);
        rebaser.on_discontinuity();
        let after = rebaser.rebase_audio(0, 1_024);
        assert!(after >= before);
        assert_monotonic(&[before, after]);
    }
