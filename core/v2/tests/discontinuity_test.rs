use strimserver_v2::media::rebase::{
    AUDIO_SAMPLE_RATE, OutputRebaser, OUTPUT_TIME_BASE, VIDEO_FRAME_DURATION_90K,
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
fn source_switch_and_discontinuity_keep_the_output_clock_monotonic() {
    let mut rebaser = OutputRebaser::new();
    let mut emitted = vec![rebaser.rebase_video(0), rebaser.rebase_video(3_000)];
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
    assert_eq!(VIDEO_FRAME_DURATION_90K, OUTPUT_TIME_BASE / 60);
}

#[test]
fn backward_jitter_never_rewinds_the_emitted_video_clock() {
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
fn discontinuity_reanchors_audio_without_rewinding_or_breaking_av_offset() {
    let mut rebaser = OutputRebaser::new();
    rebaser.rebase_video(0);

    let mut audio = Vec::new();
    let mut samples = 0;
    for _ in 0..3 {
        audio.push(rebaser.rebase_audio(samples, 1_024));
        samples += 1_024;
    }
    let before_discontinuity = *audio.last().expect("audio frames were emitted");

    rebaser.on_discontinuity();
    let first_after = rebaser.rebase_audio(0, 1_024);
    audio.push(first_after);
    audio.push(rebaser.rebase_audio(1_024, 1_024));

    assert_monotonic(&audio);
    assert!(first_after >= before_discontinuity);
    assert_eq!(first_after, 7_260);
    assert_eq!(AUDIO_SAMPLE_RATE, 48_000);
    assert_eq!(audio[1] - audio[0], 1_920);
}
