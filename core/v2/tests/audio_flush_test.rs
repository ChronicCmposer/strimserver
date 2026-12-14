use strimserver_v2::ffi::av::{log_bridge, AV_SAMPLE_FMT_S16, AVRational};
use strimserver_v2::media::av::{Encoder, Frame};

const SAMPLE_RATE: i32 = 48_000;
const FRAME_SAMPLES: i32 = 1_024;
const TIME_BASE: AVRational = AVRational {
    num: 1,
    den: SAMPLE_RATE,
};

fn open_audio_encoder() -> Encoder {
    let mut encoder = Encoder::new("libfdk_aac").expect("pinned libav exposes libfdk_aac");
    encoder
        .set_audio_format(SAMPLE_RATE, AV_SAMPLE_FMT_S16, FRAME_SAMPLES, 2, 0)
        .expect("audio format is settable");
    encoder
        .set_time_base(TIME_BASE)
        .expect("encoder time base is settable");
    encoder
        .set_bit_rate(160_000, None, None, None)
        .expect("encoder bit rate is settable");
    encoder
        .set_global_header()
        .expect("global header is settable");
    encoder.open().expect("libfdk_aac opens");
    encoder
}

fn send(encoder: &mut Encoder, pts: i64) {
    let frame = Frame::new_audio(SAMPLE_RATE, AV_SAMPLE_FMT_S16, FRAME_SAMPLES, 2, pts)
        .expect("audio frame allocates");
    encoder
        .send_frame(Some(&frame))
        .expect("libfdk_aac accepts the frame");
    drain(encoder);
}

fn drain(encoder: &mut Encoder) {
    while encoder
        .receive_packet()
        .expect("libfdk_aac receive succeeds")
        .is_some()
    {}
}

fn drain_graceful_tail(encoder: &mut Encoder) {
    encoder
        .send_frame(None)
        .expect("encoder accepts the final flush frame");
    drain(encoder);
}

#[test]
fn flushing_libfdk_aac_resets_the_queue_and_fdk_state() {
    log_bridge::install_audio_queue_warning_counter();

    let mut flush_empty_removals = 0;

    {
        let mut encoder = open_audio_encoder();
        for cycle in 0..3 {
            let base = (cycle as i64) * 10_000;
            for index in 0..8 {
                send(&mut encoder, base + i64::from(index) * i64::from(FRAME_SAMPLES));
            }
            let before = log_bridge::audio_queue_warning_counts().empty_removals;
            encoder.discard_pending();
            flush_empty_removals +=
                log_bridge::audio_queue_warning_counts().empty_removals - before;
        }
        drain_graceful_tail(&mut encoder);
    }

    {
        let mut encoder = open_audio_encoder();
        for cycle in 0..3 {
            let base = (cycle as i64) * 10_000;
            for index in 0..8 {
                send(&mut encoder, base + i64::from(index) * i64::from(FRAME_SAMPLES));
            }
            let before = log_bridge::audio_queue_warning_counts().empty_removals;
            encoder.flush();
            flush_empty_removals +=
                log_bridge::audio_queue_warning_counts().empty_removals - before;
            for index in 0..8 {
                send(&mut encoder, i64::from(index) * i64::from(FRAME_SAMPLES));
            }
        }
        drain_graceful_tail(&mut encoder);
    }

    let counts = log_bridge::audio_queue_warning_counts();
    assert_eq!(
        counts.backward_pts, 0,
        "flush left stale PTS in the audio queue: {counts:?}"
    );
    assert_eq!(
        counts.frames_left_on_close, 0,
        "flush left frames queued at close: {counts:?}"
    );
    assert_eq!(
        flush_empty_removals, 0,
        "flush tried to remove from an empty queue {flush_empty_removals} time(s): {counts:?}"
    );
}
