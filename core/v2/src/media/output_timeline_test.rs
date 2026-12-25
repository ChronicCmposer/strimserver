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
fn video_pts_stay_monotonic_across_source_segment_resets() {
    let mut timeline = OutputTimeline::new();

    let mut emitted = vec![
        timeline.video_output_from_source_pts(0),
        timeline.video_output_from_source_pts(3_000),
    ];
    assert_eq!(emitted, vec![0, 3_000]);

    timeline.reset_for_source_segment();
    emitted.push(timeline.video_output_from_source_pts(0));
    emitted.push(timeline.video_output_from_source_pts(1_500));
    assert_eq!(&emitted[2..], &[4_500, 6_000]);

    timeline.reset_for_source_segment();
    let after_jump = timeline.video_output_from_source_pts(999_999);
    assert_eq!(after_jump, 7_500);
    emitted.push(after_jump);

    assert_monotonic(&emitted);
    assert_eq!(timeline.next_video_out(), 9_000);
}

#[test]
fn video_backward_jitter_never_decreases_output() {
    let mut timeline = OutputTimeline::new();
    let outputs = [
        timeline.video_output_from_source_pts(0),
        timeline.video_output_from_source_pts(1_500),
        timeline.video_output_from_source_pts(1_000),
        timeline.video_output_from_source_pts(3_000),
    ];
    assert_monotonic(&outputs);
}

#[test]
fn audio_dts_stay_monotonic_across_silence_audio_silence() {
    let mut timeline = OutputTimeline::new();
    timeline.video_output_from_source_pts(0);

    let mut outputs = Vec::new();
    let mut samples = 0;
    for _ in 0..3 {
        outputs.push(timeline.audio_output_from_samples(samples, 480));
        samples += 480;
    }
    for _ in 0..3 {
        outputs.push(timeline.audio_output_from_samples(samples, 1_024));
        samples += 1_024;
    }
    for _ in 0..2 {
        outputs.push(timeline.audio_output_from_samples(samples, 480));
        samples += 480;
    }

    assert_monotonic(&outputs);
    assert_eq!(outputs[1] - outputs[0], 900);
    assert_eq!(outputs[4] - outputs[3], 1_920);
}

#[test]
fn audio_alignment_preserves_video_offset() {
    let mut timeline = OutputTimeline::new();
    timeline.video_output_from_source_pts(0);
    assert_eq!(timeline.audio_output_from_samples(0, 1_024), 1_500);
    assert_eq!(timeline.next_audio_out(), 1_500 + 1_920);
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
fn audio_segment_reset_reanchors_without_going_back() {
    let mut timeline = OutputTimeline::new();
    for _ in 0..4 {
        timeline.video_output_from_source_pts(0);
    }
    let before = timeline.audio_output_from_samples(0, 1_024);
    timeline.reset_for_source_segment();
    let after = timeline.audio_output_from_samples(0, 1_024);
    assert!(after >= before);
    assert_monotonic(&[before, after]);
}

#[test]
fn continuous_audio_source_pts_do_not_report_a_gap() {
    let mut timeline = OutputTimeline::new();
    assert_eq!(timeline.audio_source_gap_output_90k(1_000_000, 1_024), 0);
    assert_eq!(timeline.audio_source_gap_output_90k(1_021_333, 1_024), 0);
    assert_eq!(timeline.audio_source_gap_output_90k(1_042_666, 1_024), 0);
}

#[test]
fn audio_source_gap_reports_missing_output_ticks_and_resets() {
    let mut timeline = OutputTimeline::new();
    assert_eq!(timeline.audio_source_gap_output_90k(1_000_000, 1_024), 0);
    assert_eq!(timeline.audio_source_gap_output_90k(1_021_333, 1_024), 0);
    assert_eq!(
        timeline.audio_source_gap_output_90k(1_200_000, 1_024),
        14_160
    );

    timeline.reset_for_source_segment();
    assert_eq!(timeline.audio_source_gap_output_90k(5_000_000, 1_024), 0);
}

#[test]
fn audio_source_gap_ignores_frame_rounding_jitter() {
    let mut timeline = OutputTimeline::new();
    assert_eq!(timeline.audio_source_gap_output_90k(0, 1_024), 0);
    assert_eq!(timeline.audio_source_gap_output_90k(21_334, 1_024), 0);
    assert_eq!(timeline.audio_source_gap_output_90k(42_668, 1_024), 0);
}

#[test]
fn audio_silence_duration_converts_to_samples() {
    assert_eq!(OutputTimeline::audio_samples_for_output(14_160), 7_552);
    assert_eq!(OutputTimeline::audio_samples_for_output(0), 0);
}
