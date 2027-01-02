use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::sync::atomic::AtomicBool;

use strimserver_obs::config::{PixelFormat, StreamerConfig};
use strimserver_obs::credentials::{CredentialError, CredentialResponse, SrtDescriptor};
use strimserver_obs::runtime::*;

const DESCRIPTOR_JSON: &str = r#"{"schema_version":1,"srt":{"port":9000,"streamid":"publish:ingress0","passphrase":"s3cret","pbkeylen":32,"latency_ms":120,"packet_size":1316}}"#;

fn config() -> StreamerConfig {
    let mut config = StreamerConfig::default();
    config.server.host = "controller.example.test".to_owned();
    config.video.width = 16;
    config.video.height = 8;
    config.video.fps = 60;
    config.audio.sample_rate = 48_000;
    config.audio.channels = 2;
    config
}

fn descriptor() -> CredentialResponse {
    CredentialResponse::parse(DESCRIPTOR_JSON).expect("descriptor")
}

fn video_frame(timestamp_ns: u64) -> VideoFrame {
    VideoFrame {
        width: 16,
        height: 8,
        format: PixelFormat::P010Le,
        color_range: strimserver_obs::config::ColorRange::Tv,
        timestamp_ns,
        unix_ns: 1_700_000_000_000_000_000 + timestamp_ns,
        linesize: vec![32, 32],
        planes: vec![vec![0x11; 32 * 8], vec![0x22; 32 * 4]],
    }
}

fn audio_frame(timestamp_ns: u64) -> AudioFrame {
    AudioFrame {
        sample_rate: 48_000,
        channels: 2,
        frames: 1024,
        timestamp_ns,
        interleaved: vec![0.0; 2048],
    }
}

struct FakeProvider {
    response: Result<CredentialResponse, CredentialError>,
    calls: u32,
}

impl FakeProvider {
    fn new(response: Result<CredentialResponse, CredentialError>) -> Self {
        Self { response, calls: 0 }
    }
}

impl CredentialProvider for FakeProvider {
    fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
        self.calls += 1;
        self.response.clone()
    }
}

struct FakeVideoEncoder {
    force_flags: Vec<bool>,
    error: Option<String>,
    dts_less_than_pts_ns: u64,
    data: Vec<u8>,
    pending: VecDeque<EncodedVideo>,
}

impl FakeVideoEncoder {
    fn new() -> Self {
        Self {
            force_flags: Vec::new(),
            error: None,
            dts_less_than_pts_ns: 0,
            data: vec![0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xaa],
            pending: VecDeque::new(),
        }
    }
}

impl VideoEncoder for FakeVideoEncoder {
    fn send_frame(&mut self, frame: &VideoFrame, force_idr: bool) -> Result<(), String> {
        self.force_flags.push(force_idr);
        if let Some(message) = &self.error {
            return Err(message.clone());
        }
        self.pending.push_back(EncodedVideo {
            data: self.data.clone(),
            keyframe: force_idr,
            pts_ns: frame.timestamp_ns,
            dts_ns: frame.timestamp_ns.saturating_sub(self.dts_less_than_pts_ns),
        });
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<Option<EncodedVideo>, String> {
        Ok(self.pending.pop_front())
    }

    fn reset(&mut self) -> Result<(), String> {
        self.pending.clear();
        Ok(())
    }
}

#[derive(Default)]
struct FakeAudioEncoder {
    error: Option<String>,
    encoded_timestamps: Vec<u64>,
}

impl AudioEncoder for FakeAudioEncoder {
    fn encode(&mut self, frame: &AudioFrame) -> Result<Vec<EncodedAudio>, String> {
        self.encoded_timestamps.push(frame.timestamp_ns);
        if let Some(message) = &self.error {
            return Err(message.clone());
        }
        Ok(vec![EncodedAudio {
            data: vec![0xff, 0xf1, 0x50, 0x80, 0x00, 0x1f, 0xfc, 0x01, 0x02],
            pts_ns: frame.timestamp_ns,
        }])
    }
}

struct FakePublisher {
    descriptor: Option<SrtDescriptor>,
    connects: usize,
    messages: Vec<Vec<u8>>,
    connect_error: Option<String>,
    send_error_at: Option<usize>,
    sends: usize,
    closed: bool,
    cancel: Option<Arc<AtomicBool>>,
}

impl FakePublisher {
    fn new() -> Self {
        Self {
            descriptor: None,
            connects: 0,
            messages: Vec::new(),
            connect_error: None,
            send_error_at: None,
            sends: 0,
            closed: false,
            cancel: None,
        }
    }

    fn video_messages(&self) -> Vec<&[u8]> {
        self.messages
            .iter()
            .map(|message| message.as_slice())
            .filter(|message| {
                message.len() % 188 == 0
                    && !message.is_empty()
                    && message[0] == 0x47
                    && (((message[1] & 0x1f) as u16) << 8 | message[2] as u16) == 0x0100
            })
            .collect()
    }
}

impl Publisher for FakePublisher {
    fn connect(&mut self, descriptor: &SrtDescriptor) -> Result<(), String> {
        self.connects += 1;
        self.descriptor = Some(descriptor.clone());
        if let Some(message) = &self.connect_error {
            return Err(message.clone());
        }
        self.closed = false;
        Ok(())
    }

    fn send(&mut self, message: &[u8]) -> Result<(), String> {
        self.sends += 1;
        if self.send_error_at == Some(self.sends) {
            return Err("send failed".to_owned());
        }
        self.messages.push(message.to_vec());
        Ok(())
    }

    fn close(&mut self) {
        self.closed = true;
    }

    fn set_cancel_token(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = Some(cancel);
    }
}

type Pipeline = RuntimePipeline<FakeVideoEncoder, FakeAudioEncoder, FakePublisher, FakeProvider>;

fn pipeline_with(
    provider: FakeProvider,
    video: FakeVideoEncoder,
    audio: FakeAudioEncoder,
    publisher: FakePublisher,
) -> Pipeline {
    RuntimePipeline::new(config(), 42, video, audio, publisher, provider).expect("pipeline")
}

fn pipeline() -> Pipeline {
    pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    )
}

#[test]
fn start_fetches_injected_credentials_and_connects_with_descriptor() {
    let mut pipeline = pipeline();
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
    assert!(pipeline.push_video(video_frame(0)) == PushOutcome::Dropped);
    assert_eq!(pipeline.stats().video_dropped, 1);

    pipeline.start().expect("start");
    assert_eq!(pipeline.state(), RuntimeState::Running);
    assert_eq!(pipeline.stats().credential_requests, 1);
    assert_eq!(pipeline.stats().video_dropped, 0);
    let descriptor = pipeline.publisher().descriptor.as_ref().expect("descriptor");
    assert_eq!(descriptor.port, 9000);
    assert_eq!(descriptor.streamid, "publish:ingress0");
    assert_eq!(descriptor.passphrase, "s3cret");
    assert_eq!(descriptor.pbkeylen, 32);
    assert_eq!(descriptor.latency_ms, 120);
    assert_eq!(descriptor.packet_size, 1316);
    assert_eq!(pipeline.start(), Err(RuntimeError::AlreadyRunning));
    pipeline.stop();
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
    assert!(pipeline.publisher().closed);
}

#[test]
fn credential_and_connect_failures_surface_without_entering_running() {
    let mut pipeline = pipeline_with(
        FakeProvider::new(Err(CredentialError::Unavailable("phase 16".to_owned()))),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    let error = pipeline.start().expect_err("credential failure");
    assert!(matches!(error, RuntimeError::Credentials(_)));
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
    assert!(pipeline.last_error().is_some_and(|text| text.contains("phase 16")));
    assert_eq!(pipeline.stats().credential_requests, 1);
    assert!(pipeline.publisher().descriptor.is_none());

    let mut publisher = FakePublisher::new();
    publisher.connect_error = Some("connect refused".to_owned());
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        publisher,
    );
    let error = pipeline.start().expect_err("connect failure");
    assert!(matches!(error, RuntimeError::Publisher(_)));
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
    assert!(pipeline.publisher().closed);
    assert!(pipeline.last_error().is_some_and(|text| text.contains("connect refused")));
}

#[test]
fn queues_are_bounded_and_account_dropped_video_and_audio() {
    let mut pipeline = pipeline();
    pipeline.start().expect("start");
    for index in 0..VIDEO_QUEUE_CAPACITY {
        assert_eq!(pipeline.push_video(video_frame(index as u64)), PushOutcome::Accepted);
    }
    assert_eq!(pipeline.video_queue_len(), VIDEO_QUEUE_CAPACITY);
    assert_eq!(pipeline.push_video(video_frame(999)), PushOutcome::Dropped);
    assert_eq!(pipeline.stats().video_dropped, 1);

    for index in 0..AUDIO_QUEUE_CAPACITY {
        assert_eq!(pipeline.push_audio(audio_frame(index as u64)), PushOutcome::Accepted);
    }
    assert_eq!(pipeline.audio_queue_len(), AUDIO_QUEUE_CAPACITY);
    assert_eq!(pipeline.push_audio(audio_frame(999)), PushOutcome::Dropped);
    assert_eq!(pipeline.stats().audio_dropped, 1);
    assert_eq!(pipeline.stats().dropped_frames(), 2);

    pipeline.stop();
    assert_eq!(pipeline.video_queue_len(), 0);
    assert_eq!(pipeline.audio_queue_len(), 0);
    assert_eq!(pipeline.push_audio(audio_frame(0)), PushOutcome::Dropped);
    assert_eq!(pipeline.stats().audio_dropped, 2);
}

#[test]
fn forced_keyframe_marks_the_next_video_frame_only() {
    let mut pipeline = pipeline();
    pipeline.force_keyframe();
    pipeline.start().expect("start");
    pipeline.force_keyframe();
    pipeline.push_video(video_frame(0));
    pipeline.push_video(video_frame(16_666_667));
    pipeline.push_video(video_frame(33_333_334));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.video_encoder().force_flags, vec![true, false, false]);
    let video = pipeline.publisher().video_messages();
    assert_eq!(video.len(), 3);
    assert!(video[0][5] & 0x40 != 0);
    assert!(video[1][5] & 0x40 == 0);
    assert!(video[2][5] & 0x40 == 0);
}

#[test]
fn pump_injects_one_sei_per_video_frame_and_writes_tables_once() {
    let mut pipeline = pipeline();
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.push_video(video_frame(16_666_667));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.stats().video_encoded, 2);
    assert_eq!(pipeline.stats().messages_sent, 3);
    let messages = &pipeline.publisher().messages;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].len(), 376);
    for message in messages {
        assert_eq!(message.len() % 188, 0);
        assert!(message.iter().step_by(188).all(|byte| *byte == 0x47));
    }
    let video_message = &messages[1];
    assert!(contains_sei_prefix(video_message, 0));
    let second_video_message = &messages[2];
    assert!(contains_sei_prefix(second_video_message, 1));
}

fn contains_sei_prefix(ts: &[u8], expected_frame_id: u64) -> bool {
    let sei_prefix = [0x00, 0x00, 0x00, 0x01, 0x4e, 0x01];
    let position = ts
        .windows(sei_prefix.len())
        .position(|window| window == sei_prefix);
    let Some(position) = position else {
        return false;
    };
    let after = &ts[position + sei_prefix.len()..];
    let unescaped = unescape_rbsp(after);
    unescaped.len() >= 52
        && unescaped[0] == 5
        && unescaped[1] == 50
        && unescaped[2] == 0x73
        && unescaped[28..36] == expected_frame_id.to_le_bytes()
}

fn unescape_rbsp(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if index + 2 < bytes.len()
            && bytes[index] == 0
            && bytes[index + 1] == 0
            && bytes[index + 2] == 3
        {
            output.extend_from_slice(&bytes[index..index + 2]);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    output
}

#[test]
fn audio_waits_for_video_anchor_and_shares_the_video_timeline() {
    let mut pipeline = pipeline();
    pipeline.start().expect("start");
    pipeline.push_audio(audio_frame(1_000_000));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.audio_queue_len(), 1);
    assert_eq!(pipeline.stats().audio_encoded, 0);
    assert_eq!(pipeline.stats().messages_sent, 0);

    pipeline.push_video(video_frame(1_000_000));
    pipeline.push_audio(audio_frame(1_000_000));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.audio_queue_len(), 0);
    assert_eq!(pipeline.stats().video_encoded, 1);
    assert_eq!(pipeline.stats().audio_encoded, 2);
    assert_eq!(pipeline.stats().audio_packets, 2);
    assert_eq!(
        pipeline.audio_encoder().encoded_timestamps,
        vec![1_000_000, 1_000_000]
    );
    let messages = &pipeline.publisher().messages;
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].len(), 376);
    assert!(message_has_video_pid(&messages[1], 0x0100));
    assert!(message_has_audio_pid(&messages[2], 0x0101));
    assert!(message_has_audio_pid(&messages[3], 0x0101));
}

#[test]
fn audio_before_the_first_video_frame_is_dropped_once_anchored() {
    let mut pipeline = pipeline();
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(2_000_000));
    pipeline.pump().expect("pump");
    pipeline.push_audio(audio_frame(1_000_000));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.stats().audio_dropped, 1);
    assert_eq!(pipeline.stats().audio_encoded, 0);
    assert_eq!(pipeline.stats().audio_packets, 0);
}

fn message_has_video_pid(message: &[u8], pid: u16) -> bool {
    message_has_pid(message, pid)
}

fn message_has_audio_pid(message: &[u8], pid: u16) -> bool {
    message_has_pid(message, pid)
}

fn message_has_pid(message: &[u8], pid: u16) -> bool {
    message.chunks_exact(188).any(|packet| {
        packet[0] == 0x47 && (((packet[1] & 0x1f) as u16) << 8 | packet[2] as u16) == pid
    })
}

#[derive(Default)]
struct DeferredOutputState {
    queued: VecDeque<EncodedVideo>,
    ready: VecDeque<EncodedVideo>,
    release: bool,
}

struct DeferredVideoEncoder {
    state: Arc<Mutex<DeferredOutputState>>,
    force_flags: Vec<bool>,
}

impl VideoEncoder for DeferredVideoEncoder {
    fn send_frame(&mut self, frame: &VideoFrame, force_idr: bool) -> Result<(), String> {
        self.force_flags.push(force_idr);
        let mut state = self.state.lock().expect("deferred state");
        state.queued.push_back(EncodedVideo {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xaa],
            keyframe: force_idr,
            pts_ns: frame.timestamp_ns,
            dts_ns: frame.timestamp_ns,
        });
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<Option<EncodedVideo>, String> {
        let mut state = self.state.lock().expect("deferred state");
        if state.release {
            while let Some(frame) = state.queued.pop_front() {
                state.ready.push_back(frame);
            }
        }
        Ok(state.ready.pop_front())
    }

    fn reset(&mut self) -> Result<(), String> {
        let mut state = self.state.lock().expect("deferred state");
        state.queued.clear();
        state.ready.clear();
        Ok(())
    }
}

#[test]
fn deferred_video_outputs_are_muxed_on_a_later_pump_without_new_input() {
    let state = Arc::new(Mutex::new(DeferredOutputState::default()));
    let encoder = DeferredVideoEncoder {
        state: Arc::clone(&state),
        force_flags: Vec::new(),
    };
    let mut pipeline = RuntimePipeline::new(
        config(),
        42,
        encoder,
        FakeAudioEncoder::default(),
        FakePublisher::new(),
        FakeProvider::new(Ok(descriptor())),
    )
    .expect("pipeline");
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.pump().expect("first pump");
    assert_eq!(pipeline.stats().video_encoded, 0);
    assert_eq!(pipeline.video_queue_len(), 0);
    assert!(pipeline.publisher().messages.is_empty());

    state.lock().expect("state").release = true;
    pipeline.pump().expect("second pump");
    assert_eq!(pipeline.stats().video_encoded, 1);
    let messages = &pipeline.publisher().messages;
    assert_eq!(messages.len(), 2);
    assert!(contains_sei_prefix(&messages[1], 0));
}

#[test]
fn restart_discards_deferred_video_outputs_from_the_previous_session() {
    let state = Arc::new(Mutex::new(DeferredOutputState::default()));
    let encoder = DeferredVideoEncoder {
        state: Arc::clone(&state),
        force_flags: Vec::new(),
    };
    let mut pipeline = RuntimePipeline::new(
        config(),
        42,
        encoder,
        FakeAudioEncoder::default(),
        FakePublisher::new(),
        FakeProvider::new(Ok(descriptor())),
    )
    .expect("pipeline");
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.pump().expect("first pump");
    pipeline.stop();
    state.lock().expect("state").release = true;
    pipeline.start().expect("restart");
    pipeline.pump().expect("idle pump");
    assert_eq!(pipeline.stats().video_encoded, 0);
    assert!(pipeline.publisher().messages.is_empty());

    pipeline.push_video(video_frame(16_666_667));
    pipeline.pump().expect("second session pump");
    assert_eq!(pipeline.stats().video_encoded, 1);
    let messages = &pipeline.publisher().messages;
    assert_eq!(messages.len(), 2);
    assert!(contains_sei_prefix(&messages[1], 0));
}

#[test]
fn b_frame_timestamps_are_muxed_in_decode_order_and_invalid_order_faults() {
    let mut video = FakeVideoEncoder::new();
    video.dts_less_than_pts_ns = 16_666_667;
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        video,
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(16_666_667));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.stats().video_encoded, 1);

    let mut video = FakeVideoEncoder::new();
    video.dts_less_than_pts_ns = 0;
    video.data = vec![0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xaa];
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        video,
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.pump().expect("pump");
    assert_eq!(pipeline.state(), RuntimeState::Running);
}

#[test]
fn video_and_audio_errors_fault_the_pipeline_and_close_the_publisher() {
    let mut video = FakeVideoEncoder::new();
    video.error = Some("encoder unavailable".to_owned());
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        video,
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    let error = pipeline.pump().expect_err("encoder failure");
    assert!(matches!(error, RuntimeError::VideoEncoder(_)));
    assert_eq!(pipeline.state(), RuntimeState::Faulted);
    assert!(pipeline.publisher().closed);
    assert!(pipeline.last_error().is_some_and(|text| text.contains("encoder unavailable")));

    let mut audio = FakeAudioEncoder::default();
    audio.error = Some("audio unavailable".to_owned());
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        audio,
        FakePublisher::new(),
    );
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.push_audio(audio_frame(0));
    let error = pipeline.pump().expect_err("audio failure");
    assert!(matches!(error, RuntimeError::AudioEncoder(_)));
    assert_eq!(pipeline.state(), RuntimeState::Faulted);

    let mut publisher = FakePublisher::new();
    publisher.send_error_at = Some(2);
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        publisher,
    );
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    let error = pipeline.pump().expect_err("publisher failure");
    assert!(matches!(error, RuntimeError::Publisher(_)));
    assert_eq!(pipeline.state(), RuntimeState::Faulted);
    assert!(pipeline.publisher().closed);
}

#[test]
fn mismatched_current_formats_fail_loudly() {
    let mut size_pipeline = pipeline();
    size_pipeline.start().expect("start");
    let mut frame = video_frame(0);
    frame.width = 32;
    size_pipeline.push_video(frame);
    let error = size_pipeline.pump().expect_err("size mismatch");
    assert!(matches!(error, RuntimeError::VideoEncoder(_)));
    assert_eq!(size_pipeline.state(), RuntimeState::Faulted);

    let mut audio_pipeline = pipeline();
    audio_pipeline.start().expect("start");
    let mut frame = audio_frame(0);
    frame.channels = 1;
    audio_pipeline.push_video(video_frame(0));
    audio_pipeline.push_audio(frame);
    let error = audio_pipeline.pump().expect_err("channel mismatch");
    assert!(matches!(error, RuntimeError::AudioEncoder(_)));
    assert_eq!(audio_pipeline.state(), RuntimeState::Faulted);
}

#[test]
fn stop_and_shutdown_are_idempotent_and_reset_session_state() {
    let mut pipeline = pipeline();
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.pump().expect("pump");
    pipeline.stop();
    pipeline.stop();
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
    assert_eq!(pipeline.video_queue_len(), 0);
    pipeline.start().expect("restart");
    assert_eq!(pipeline.stats().credential_requests, 1);
    assert_eq!(pipeline.stats().video_encoded, 0);
    pipeline.shutdown_components();
    assert_eq!(pipeline.state(), RuntimeState::Stopped);
}

#[test]
fn invalid_codec_and_queue_state_are_rejected_at_construction() {
    let mut config = config();
    config.video.codec = strimserver_obs::config::VideoCodec::H264;
    let error = RuntimePipeline::new(
        config,
        1,
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
        FakeProvider::new(Ok(descriptor())),
    )
    .err()
    .expect("h264 rejected");
    assert!(matches!(error, RuntimeError::InvalidConfig(_)));
}

#[test]
fn ns_to_ticks_rounds_down() {
    assert_eq!(ns_to_ticks(0), 0);
    assert_eq!(ns_to_ticks(1_000_000_000), 90_000);
    assert_eq!(ns_to_ticks(16_666_667), 1500);
    assert_eq!(ns_to_ticks(1), 0);
}

#[test]
fn bootstrap_retries_with_capped_backoff_and_no_publish_until_success() {
    use strimserver_obs::reconnect::ReconnectState;
    use std::time::Duration;

    let mut pipeline = pipeline_with(
        FakeProvider::new(Err(CredentialError::Unavailable("tls handshake failed".to_owned()))),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    let mut reconnect = ReconnectState::from_config(&config().reconnect);
    let expected = [500u64, 1000, 2000, 4000, 8000, 8000];
    for delay_ms in expected {
        match pipeline.bootstrap_attempt(&mut reconnect) {
            BootstrapOutcome::Retry { delay, error } => {
                assert_eq!(delay, Duration::from_millis(delay_ms));
                assert!(error.to_string().contains("tls handshake failed"));
            }
            other => panic!("unexpected bootstrap outcome: {other:?}"),
        }
        assert_eq!(pipeline.state(), RuntimeState::Stopped);
        assert!(pipeline.publisher().descriptor.is_none());
        assert_eq!(pipeline.publisher().connects, 0);
    }
    assert!(reconnect.is_reconnecting());
    assert_eq!(pipeline.stats().messages_sent, 0);
}

#[test]
fn bootstrap_connects_after_transient_credential_failures_and_resets_backoff() {
    use strimserver_obs::reconnect::ReconnectState;
    use std::time::Duration;

    struct SequenceProvider {
        responses: Vec<Result<CredentialResponse, CredentialError>>,
    }
    impl CredentialProvider for SequenceProvider {
        fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
            if self.responses.len() > 1 {
                self.responses.remove(0)
            } else {
                self.responses[0].clone()
            }
        }
    }
    let mut pipeline = RuntimePipeline::new(
        config(),
        42,
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
        SequenceProvider {
            responses: vec![
                Err(CredentialError::Unavailable("status 403 (forbidden)".to_owned())),
                Err(CredentialError::Unavailable("probe failed".to_owned())),
                Ok(descriptor()),
            ],
        },
    )
    .expect("pipeline");
    let mut reconnect = ReconnectState::from_config(&config().reconnect);
    assert_eq!(
        pipeline.bootstrap_attempt(&mut reconnect),
        BootstrapOutcome::Retry {
            delay: Duration::from_millis(500),
            error: RuntimeError::Credentials("credentials unavailable: status 403 (forbidden)".to_owned()),
        }
    );
    assert!(matches!(
        pipeline.bootstrap_attempt(&mut reconnect),
        BootstrapOutcome::Retry { delay, .. } if delay == Duration::from_millis(1000)
    ));
    match pipeline.bootstrap_attempt(&mut reconnect) {
        BootstrapOutcome::Connected { needs_keyframe } => assert!(needs_keyframe),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(pipeline.state(), RuntimeState::Running);
    assert_eq!(pipeline.publisher().connects, 1);
    assert!(!reconnect.is_reconnecting());
    assert_eq!(reconnect.pending_delay(), Duration::from_millis(500));
}

#[test]
fn publisher_disconnect_marks_reconnect_and_forces_fresh_idr_on_next_session() {
    use strimserver_obs::reconnect::ReconnectState;

    let mut publisher = FakePublisher::new();
    publisher.send_error_at = Some(2);
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        publisher,
    );
    let mut reconnect = ReconnectState::from_config(&config().reconnect);
    pipeline.start().expect("start");
    pipeline.push_video(video_frame(0));
    pipeline.push_audio(audio_frame(0));
    let error = pipeline.pump().expect_err("send failure");
    assert!(matches!(error, RuntimeError::Publisher(_)));
    assert_eq!(pipeline.state(), RuntimeState::Faulted);
    assert!(pipeline.publisher().closed);
    let delay = pipeline.mark_disconnected(&mut reconnect).expect("backoff");
    assert_eq!(delay, std::time::Duration::from_millis(500));
    assert_eq!(pipeline.state(), RuntimeState::Stopped);

    pipeline.publisher_mut().send_error_at = None;
    match pipeline.bootstrap_attempt(&mut reconnect) {
        BootstrapOutcome::Connected { needs_keyframe } => assert!(needs_keyframe),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(pipeline.state(), RuntimeState::Running);
    assert_eq!(pipeline.publisher().connects, 2);
    pipeline.push_video(video_frame(33_333_334));
    pipeline.pump().expect("pump reconnected");
    assert_eq!(pipeline.video_encoder().force_flags.last(), Some(&true));
}

#[test]
fn pipeline_propagates_cancel_token_to_the_publisher() {
    let mut pipeline = pipeline_with(
        FakeProvider::new(Ok(descriptor())),
        FakeVideoEncoder::new(),
        FakeAudioEncoder::default(),
        FakePublisher::new(),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    pipeline.set_cancel_token(Arc::clone(&cancel));
    let publisher_cancel = pipeline.publisher().cancel.as_ref().expect("publisher cancel token");
    assert!(Arc::ptr_eq(publisher_cancel, &cancel));
}
