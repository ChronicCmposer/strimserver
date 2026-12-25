use strimserver_v2::media::output_timeline::{
    AUDIO_SAMPLE_RATE, OutputTimeline, OUTPUT_TIME_BASE, VIDEO_FRAME_DURATION_90K,
};

fn assert_monotonic(values: &[i64]) {
    for pair in values.windows(2) {
        assert!(
            pair[1] >= pair[0],
            "output timestamp moved backward: {} then {}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn source_segment_reset_keeps_the_output_clock_monotonic() {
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
    assert_eq!(VIDEO_FRAME_DURATION_90K, OUTPUT_TIME_BASE / 60);
}

#[test]
fn backward_jitter_never_rewinds_the_emitted_video_clock() {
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
fn source_segment_reset_reanchors_audio_without_rewinding_or_breaking_av_offset() {
    let mut timeline = OutputTimeline::new();
    timeline.video_output_from_source_pts(0);

    let mut audio = Vec::new();
    let mut samples = 0;
    for _ in 0..3 {
        audio.push(timeline.audio_output_from_samples(samples, 1_024));
        samples += 1_024;
    }
    let before_discontinuity = *audio.last().expect("audio frames were emitted");

    timeline.reset_for_source_segment();
    let first_after = timeline.audio_output_from_samples(0, 1_024);
    audio.push(first_after);
    audio.push(timeline.audio_output_from_samples(1_024, 1_024));

    assert_monotonic(&audio);
    assert!(first_after >= before_discontinuity);
    assert_eq!(first_after, 7_260);
    assert_eq!(AUDIO_SAMPLE_RATE, 48_000);
    assert_eq!(audio[1] - audio[0], 1_920);
}
