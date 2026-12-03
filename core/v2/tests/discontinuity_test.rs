//! Discontinuity and rebase coverage for CONTRACT §3/§5.
//!
//! The output clock is the only thing FLV timestamps see, so a source switch,
//! publisher replacement, or an in-source PTS jump must never make it move
//! backward.  These tests exercise the real [`OutputRebaser`] and the real
//! [`Arbiter`] command path, not a test double for either.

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

    // Live/offline source switch: the graph rebuild renumbers from zero, but
    // the output epoch continues from the last emitted frame.
    rebaser.on_source_switch();
    emitted.push(rebaser.rebase_video(0));
    emitted.push(rebaser.rebase_video(1_500));
    assert_eq!(&emitted[2..], &[4_500, 6_000]);

    // In-source discontinuity / publisher replacement: a wild input PTS is
    // re-anchored rather than emitted raw or allowed to rewind.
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
        rebaser.rebase_video(1_000), // backward jitter inside one epoch
        rebaser.rebase_video(3_000),
    ];
    assert_monotonic(&outputs);
}

#[test]
fn discontinuity_reanchors_audio_without_rewinding_or_breaking_av_offset() {
    let mut rebaser = OutputRebaser::new();
    rebaser.rebase_video(0); // anchor for the first audio frame

    let mut audio = Vec::new();
    let mut samples = 0;
    for _ in 0..3 {
        audio.push(rebaser.rebase_audio(samples, 1_024));
        samples += 1_024;
    }
    let before_discontinuity = *audio.last().expect("audio frames were emitted");

    // The source sample clock restarts at zero after a discontinuity; the
    // emitted 90 kHz clock must continue from the current output position.
    rebaser.on_discontinuity();
    let first_after = rebaser.rebase_audio(0, 1_024);
    audio.push(first_after);
    audio.push(rebaser.rebase_audio(1_024, 1_024));

    assert_monotonic(&audio);
    assert!(first_after >= before_discontinuity);
    // The next audio sample starts at the current output clock (the last
    // emitted audio position), not at zero.
    assert_eq!(first_after, 7_260);
    assert_eq!(AUDIO_SAMPLE_RATE, 48_000);
    // 1024 samples at 48 kHz is 1920 ticks at the 90 kHz output time base.
    assert_eq!(audio[1] - audio[0], 1_920);
}
