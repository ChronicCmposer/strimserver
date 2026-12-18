    use super::*;

    fn generator(delay: i32) -> VideoDtsGen {
        VideoDtsGen::new(delay, true).expect("valid reorder delay")
    }

    #[test]
    fn reorder_delay_never_underestimates_the_configured_depth() {
        assert_eq!(resolve_reorder_delay(2, 4), 4);
        assert!(resolve_reorder_delay(2, 4) >= 4);
        assert_eq!(resolve_reorder_delay(0, 4), 4);
        assert_eq!(resolve_reorder_delay(-1, 4), 4);
        assert_eq!(resolve_reorder_delay(3, 1), 3);
    }

    #[test]
    fn resolved_default_delay_keeps_the_reordered_timeline_monotonic() {
        let mut safe = generator(resolve_reorder_delay(2, 4));
        for pts in 0..=5 {
            safe.record_pts(pts);
        }
        let safe_dts: Vec<i64> = [0, 5, 4, 3, 2, 1]
            .into_iter()
            .map(|pts| safe.fill_pkt(pts, 1))
            .collect();
        assert!(
            safe_dts.windows(2).all(|pair| pair[0] < pair[1]),
            "resolved delay 4 must be strictly increasing: {safe_dts:?}"
        );
        assert!(!safe.warned());

        let mut unsafe_low = generator(2);
        for pts in 0..=5 {
            unsafe_low.record_pts(pts);
        }
        let unsafe_dts: Vec<i64> = [0, 5, 4, 3, 2, 1]
            .into_iter()
            .map(|pts| unsafe_low.fill_pkt(pts, 1))
            .collect();
        assert_eq!(
            unsafe_dts,
            vec![-2, -1, 0, 3, 2, 1],
            "delay 2 below the real depth 4 regresses, matching the review"
        );
        assert!(unsafe_low.warned());
    }

    #[test]
    fn reorder_delay_is_zero_when_both_sources_are_zero() {
        assert_eq!(resolve_reorder_delay(0, 0), 0);
    }

    #[test]
    fn reorder_delay_is_clamped_to_the_supported_range() {
        assert_eq!(resolve_reorder_delay(100, 4), DELAY_MAX);
        assert_eq!(resolve_reorder_delay(-10, -10), 0);
    }

    #[test]
    fn no_reorder_returns_pts_as_dts() {
        let mut g = generator(0);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
            assert_eq!(g.fill_pkt(pts, 1), pts);
        }
        assert!(!g.warned());
    }

    #[test]
    fn reorder_depth_two_uses_the_exact_decode_timeline() {
        let mut g = generator(2);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 3, 1, 2, 4]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-2, -1, 0, 1, 2]);
        assert!(!g.warned());
    }

    #[test]
    fn variable_frame_rate_latches_only_the_first_input_interval() {
        let mut g = generator(1);
        for pts in [0, 2, 5, 6] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 2, 5, 6]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 99))
            .collect();
        assert_eq!(output, vec![-2, 0, 2, 5]);
        assert!(!g.warned());
    }

    #[test]
    fn delay_above_real_depth_lowers_every_dts_by_the_excess() {
        let mut g = generator(4);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 1, 2, 3, 4]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-4, -3, -2, -1, 0]);
        assert!(!g.warned());
    }

    #[test]
    fn first_packet_need_not_carry_the_earliest_pts() {
        let mut g = generator(1);
        for pts in [0, 1, 2, 3] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [3, 0, 1, 2]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-1, 0, 1, 2]);
        assert!(!g.warned());
    }

    #[test]
    fn repeated_pts_is_accepted_but_warns_once() {
        let mut g = generator(1);
        for pts in [0, 1, 1, 2] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 1, 1, 2]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-1, 0, 1, 1]);
        assert!(g.warned());
    }

    #[test]
    fn fallback_step_seeds_the_window_without_recorded_intervals() {
        let mut g = generator(2);
        let output: Vec<i64> = [0, 3, 5]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 3))
            .collect();
        assert_eq!(output, vec![-6, -3, 0]);
    }

    #[test]
    fn delay_skip_leaves_dts_unset() {
        let mut g = generator(DELAY_SKIP);
        g.record_pts(0);
        g.record_pts(1);
        assert_eq!(g.fill_pkt(0, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(1, 1), AV_NOPTS_VALUE);
    }

    #[test]
    fn nopts_values_are_ignored() {
        let mut g = generator(1);
        g.record_pts(AV_NOPTS_VALUE);
        g.record_pts(0);
        assert_eq!(g.fill_pkt(AV_NOPTS_VALUE, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(0, 1), -1);
        assert_eq!(g.fill_pkt(3, 1), 0);
    }

    #[test]
    fn reset_clears_the_timeline_but_keeps_the_delay() {
        let mut g = generator(2);
        g.record_pts(0);
        g.record_pts(1);
        assert_eq!(g.fill_pkt(0, 1), -2);
        g.reset();
        assert_eq!(g.delay(), 2);
        assert_eq!(g.fill_pkt(10, 1), 8);
        assert_eq!(g.fill_pkt(13, 1), 9);
    }

    #[test]
    fn invalid_delays_are_rejected() {
        for delay in [DELAY_AUTO, -3, DELAY_MAX + 1, 100] {
            assert_eq!(
                VideoDtsGen::new(delay, true).unwrap_err(),
                InvalidDelay(delay),
                "delay {delay} must be rejected"
            );
        }
        for delay in [DELAY_SKIP, 0, DELAY_MAX] {
            assert!(VideoDtsGen::new(delay, true).is_ok());
        }
    }

    #[test]
    fn non_reordering_codec_forces_delay_zero() {
        let mut g = VideoDtsGen::new(4, false).expect("delay is valid");
        assert_eq!(g.delay(), 0);
        for pts in [0, 1, 2] {
            g.record_pts(pts);
            assert_eq!(g.fill_pkt(pts, 1), pts);
        }
    }
