use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use strimserver_obs::config::{ColorRange, PixelFormat, StreamerConfig};
use strimserver_obs::credentials::{CredentialError, CredentialResponse, SrtDescriptor};
use strimserver_obs::engine::{RuntimePlatform, StrimserverEngine};
use strimserver_obs::runtime::{
    AudioEncoder, AudioFrame, CredentialProvider, EncodedAudio, EncodedVideo, Publisher,
    PushOutcome, RuntimePipeline, VideoEncoder, VideoFrame,
};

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
        color_range: ColorRange::Tv,
        timestamp_ns,
        unix_ns: 1_700_000_000_000_000_000 + timestamp_ns,
        linesize: vec![32, 32],
        planes: vec![vec![0x11; 32 * 8], vec![0x22; 32 * 4]],
    }
}

struct TestProvider {
    error: Option<CredentialError>,
}

impl CredentialProvider for TestProvider {
    fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(descriptor()),
        }
    }
}

struct TestVideoEncoder {
    delay: Duration,
    pending: VecDeque<EncodedVideo>,
}

impl TestVideoEncoder {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            pending: VecDeque::new(),
        }
    }
}

impl VideoEncoder for TestVideoEncoder {
    fn send_frame(&mut self, frame: &VideoFrame, force_idr: bool) -> Result<(), String> {
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        self.pending.push_back(EncodedVideo {
            data: vec![0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xaa],
            keyframe: force_idr,
            pts_ns: frame.timestamp_ns,
            dts_ns: frame.timestamp_ns,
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

struct TestAudioEncoder;

impl AudioEncoder for TestAudioEncoder {
    fn encode(&mut self, frame: &AudioFrame) -> Result<Vec<EncodedAudio>, String> {
        Ok(vec![EncodedAudio {
            data: vec![0xff, 0xf1, 0x50, 0x80, 0x00, 0x1f, 0xfc, 0x01, 0x02],
            pts_ns: frame.timestamp_ns,
        }])
    }
}

struct TestPublisher {
    connect_error: Option<String>,
    sent: usize,
}

impl Publisher for TestPublisher {
    fn connect(&mut self, _descriptor: &SrtDescriptor) -> Result<(), String> {
        match &self.connect_error {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }

    fn send(&mut self, _message: &[u8]) -> Result<(), String> {
        self.sent += 1;
        Ok(())
    }

    fn close(&mut self) {}
}

struct TestPlatform;

impl RuntimePlatform for TestPlatform {
    type Video = TestVideoEncoder;
    type Audio = TestAudioEncoder;
    type Publisher = TestPublisher;
    type Credentials = TestProvider;

    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
    {
        RuntimePipeline::new(
            config,
            session_id,
            TestVideoEncoder::new(Duration::ZERO),
            TestAudioEncoder,
            TestPublisher {
                connect_error: None,
                sent: 0,
            },
            TestProvider { error: None },
        )
        .map_err(|error| error.to_string())
    }
}

struct ConnectFailPlatform;

impl RuntimePlatform for ConnectFailPlatform {
    type Video = TestVideoEncoder;
    type Audio = TestAudioEncoder;
    type Publisher = TestPublisher;
    type Credentials = TestProvider;

    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
    {
        RuntimePipeline::new(
            config,
            session_id,
            TestVideoEncoder::new(Duration::ZERO),
            TestAudioEncoder,
            TestPublisher {
                connect_error: Some("connect refused".to_owned()),
                sent: 0,
            },
            TestProvider { error: None },
        )
        .map_err(|error| error.to_string())
    }
}

struct SlowPlatform;

impl RuntimePlatform for SlowPlatform {
    type Video = TestVideoEncoder;
    type Audio = TestAudioEncoder;
    type Publisher = TestPublisher;
    type Credentials = TestProvider;

    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
    {
        RuntimePipeline::new(
            config,
            session_id,
            TestVideoEncoder::new(Duration::from_millis(25)),
            TestAudioEncoder,
            TestPublisher {
                connect_error: None,
                sent: 0,
            },
            TestProvider { error: None },
        )
        .map_err(|error| error.to_string())
    }
}

struct FailingCredentialPlatform;

impl RuntimePlatform for FailingCredentialPlatform {
    type Video = TestVideoEncoder;
    type Audio = TestAudioEncoder;
    type Publisher = TestPublisher;
    type Credentials = TestProvider;

    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
    {
        RuntimePipeline::new(
            config,
            session_id,
            TestVideoEncoder::new(Duration::ZERO),
            TestAudioEncoder,
            TestPublisher {
                connect_error: None,
                sent: 0,
            },
            TestProvider {
                error: Some(CredentialError::Unavailable("phase 16".to_owned())),
            },
        )
        .map_err(|error| error.to_string())
    }
}

type Engine = StrimserverEngine<TestPlatform>;

#[test]
fn engine_starts_and_stops_cleanly_and_accepts_frames() {
    let engine = Engine::create_with_config(config()).expect("engine");
    assert_eq!(engine.push_video(video_frame(0)), PushOutcome::Dropped);
    engine.start().expect("start");
    assert_eq!(engine.push_video(video_frame(0)), PushOutcome::Accepted);
    engine.start().expect_err("already running");
    engine.stop();
    engine.stop();
    assert_eq!(engine.push_audio(AudioFrame {
        sample_rate: 48_000,
        channels: 2,
        frames: 1024,
        timestamp_ns: 0,
        interleaved: vec![0.0; 2048],
    }), PushOutcome::Dropped);
    engine.stop();
}

#[test]
fn engine_surfaces_start_errors_through_last_error() {
    let engine = StrimserverEngine::<ConnectFailPlatform>::create_with_config(config()).expect("engine");
    let error = engine.start().expect_err("start failure");
    assert!(error.contains("connect refused"));
    assert!(engine.last_error().is_some_and(|message| message.contains("connect refused")));
    assert_eq!(engine.dropped_frames(), 0);
}

#[test]
fn engine_surfaces_credential_errors_and_reports_channel_drops() {
    let engine = StrimserverEngine::<FailingCredentialPlatform>::create_with_config(config()).expect("engine");
    let error = StrimserverEngine::<FailingCredentialPlatform>::start(&engine).expect_err("credential failure");
    assert!(error.contains("phase 16"));
    assert!(engine.last_error().is_some_and(|message| message.contains("phase 16")));

    let engine = StrimserverEngine::<SlowPlatform>::create_with_config(config()).expect("engine");
    engine.start().expect("start");
    for index in 0..120u64 {
        engine.push_video(video_frame(index * 16_666_667));
    }
    assert!(engine.dropped_frames() > 0);
    engine.stop();
}

#[test]
fn engine_start_with_retry_surfaces_errors_and_drops_frames_until_credentials_succeed() {
    struct RecoveringPlatform;
    struct RecoverProvider {
        attempts: u32,
    }
    impl CredentialProvider for RecoverProvider {
        fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
            self.attempts += 1;
            Err(CredentialError::Unavailable("probe not answered".to_owned()))
        }
    }
    impl RuntimePlatform for RecoveringPlatform {
        type Video = TestVideoEncoder;
        type Audio = TestAudioEncoder;
        type Publisher = TestPublisher;
        type Credentials = RecoverProvider;

        fn create_pipeline(
            config: StreamerConfig,
            session_id: u64,
        ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
        {
            RuntimePipeline::new(
                config,
                session_id,
                TestVideoEncoder::new(Duration::ZERO),
                TestAudioEncoder,
                TestPublisher {
                    connect_error: None,
                    sent: 0,
                },
                RecoverProvider { attempts: 0 },
            )
            .map_err(|error| error.to_string())
        }
    }
    let engine = StrimserverEngine::<RecoveringPlatform>::create_with_config(config()).expect("engine");
    engine.start_with_retry().expect("bootstrap runtime starts");
    let _ = engine.push_video(video_frame(0));
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while engine.last_error().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        engine.last_error().is_some_and(|message| message.contains("probe not answered")),
        "last error must surface credential bootstrap failure"
    );
    std::thread::sleep(Duration::from_millis(20));
    engine.stop();
    assert!(engine.dropped_frames() >= 1);
}

#[test]
fn engine_stop_returns_promptly_while_credentials_are_blocked() {
    struct BlockingProvider {
        started: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }
    impl CredentialProvider for BlockingProvider {
        fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
            self.started.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(descriptor())
        }
    }
    static STARTED: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    static RELEASE: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    fn started_flag() -> Arc<AtomicBool> {
        Arc::clone(STARTED.get_or_init(|| Arc::new(AtomicBool::new(false))))
    }
    fn release_flag() -> Arc<AtomicBool> {
        Arc::clone(RELEASE.get_or_init(|| Arc::new(AtomicBool::new(false))))
    }
    struct BlockingPlatform;
    impl RuntimePlatform for BlockingPlatform {
        type Video = TestVideoEncoder;
        type Audio = TestAudioEncoder;
        type Publisher = TestPublisher;
        type Credentials = BlockingProvider;

        fn create_pipeline(
            config: StreamerConfig,
            session_id: u64,
        ) -> Result<RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>, String>
        {
            let started = started_flag();
            let release = release_flag();
            RuntimePipeline::new(
                config,
                session_id,
                TestVideoEncoder::new(Duration::ZERO),
                TestAudioEncoder,
                TestPublisher {
                    connect_error: None,
                    sent: 0,
                },
                BlockingProvider { started, release },
            )
            .map_err(|error| error.to_string())
        }
    }
    let started_flag = started_flag();
    let release_flag = release_flag();
    started_flag.store(false, Ordering::SeqCst);
    release_flag.store(false, Ordering::SeqCst);
    let engine = StrimserverEngine::<BlockingPlatform>::create_with_config(config()).expect("engine");
    engine.start_with_retry().expect("start");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started_flag.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(started_flag.load(Ordering::SeqCst));
    let started = Instant::now();
    engine.stop();
    assert!(started.elapsed() < Duration::from_millis(750));
    release_flag.store(true, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(30));
}
