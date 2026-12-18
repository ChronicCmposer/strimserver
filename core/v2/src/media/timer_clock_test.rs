    use super::*;

    #[test]
    fn program_generation_is_visible_only_after_a_complete_publish() {
        let program = TimerProgram::new();
        assert_eq!(program.snapshot().generation, 0);

        program.publish(7, true, 540_000, AnchorPolicy::NextKeyframe, 123_456);
        let snapshot = program.snapshot();
        assert_eq!(snapshot.generation, 7);
        assert!(snapshot.active);
        assert_eq!(snapshot.target_ticks, 540_000);
        assert_eq!(snapshot.anchor_policy, AnchorPolicy::NextKeyframe);
        assert_eq!(snapshot.not_before_pts, 123_456);
    }

    #[test]
    fn state_publishes_media_pts_and_anchor_independently_of_generation() {
        let state = MediaTimerState::new();
        state.publish_media_pts(1_000);
        state.publish_anchor(3, 500, 90_500);

        let snapshot = state.snapshot();
        assert_eq!(snapshot.media_pts, 1_000);
        assert_eq!(snapshot.anchor_generation, 3);
        assert_eq!(snapshot.anchor_pts, 500);
        assert_eq!(snapshot.deadline_pts, 90_500);
    }
