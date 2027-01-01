use super::software_test_encoders;

use super::super::*;

use strimserver_v2::media::source::{IdentityPacer, ProductionSourceFactory, TaggedDemuxer};

use strimserver_v2::media::pacing::{
    MonotonicClock, PacerSleeper, PacingController, VideoSource,
};

use std::cell::Cell;

use std::net::TcpListener;

use std::rc::Rc;

use std::sync::atomic::AtomicUsize;

use strimserver_v2::media::av::RtmpMuxer;

use strimserver_v2::media::mux_rtmp::{
    FlvOptions, MuxError, RtmpSession, WriteDeadline,
};

use strimserver_v2::media::pacing::INITIAL_LEAD;

use strimserver_v2::media::output_timeline::OutputTimeline;

use strimserver_v2::media::video_ledger::DESYNC_DROP_LIMIT;

struct RecordingMux {
    inner: RtmpMuxer,
    timestamps: Vec<(StreamKind, i64, i64)>,
    trailer_at: Option<usize>,
}

impl RtmpSession for RecordingMux {
    fn write_header(&mut self) -> Result<(), MuxError> {
        self.inner.write_header()
    }

    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
        self.timestamps.push((
            packet.stream(),
            packet.packet().dts(),
            packet.packet().pts(),
        ));
        self.inner.write_packet(packet)
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        self.trailer_at = Some(self.timestamps.len());
        self.inner.write_trailer()
    }
}

struct FakeClock(Rc<Cell<Duration>>);

impl MonotonicClock for FakeClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

struct FakePacingSleeper {
    clock: Rc<Cell<Duration>>,
    calls: Rc<Cell<u64>>,
    slept: Rc<Cell<Duration>>,
}

impl PacerSleeper for FakePacingSleeper {
    fn sleep(&mut self, duration: Duration) {
        self.clock.set(self.clock.get() + duration);
        self.calls.set(self.calls.get() + 1);
        self.slept.set(self.slept.get() + duration);
    }
}

struct RecordingPacer {
    controller: PacingController<FakeClock, FakePacingSleeper>,
    source: VideoSource,
}

impl RecordingPacer {
    fn new(controller: PacingController<FakeClock, FakePacingSleeper>) -> Self {
        Self {
            controller,
            source: VideoSource::Offline,
        }
    }

    fn set_source(&mut self, source: VideoSource) {
        self.source = source;
    }

    fn anchor_count(&self) -> u64 {
        self.controller.anchor_count()
    }
}

impl Pacer for RecordingPacer {
    fn pace(&mut self, output_90k: i64, cancelled: &AtomicBool) -> PaceResult {
        self.controller.pace(self.source, output_90k, cancelled)
    }

    fn request_reanchor(&mut self) {
        self.controller.request_reanchor();
    }

    fn reset(&mut self) {
        self.controller.reset();
    }

    fn sleeps(&self) -> u64 {
        self.controller.sleeps()
    }

    fn total_slept(&self) -> Duration {
        self.controller.total_slept()
    }

    fn behind_count(&self) -> u64 {
        self.controller.behind_count()
    }
}

fn fake_pacing_controller() -> (
    RecordingPacer,
    Rc<Cell<Duration>>,
    Rc<Cell<u64>>,
    Rc<Cell<Duration>>,
) {
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let calls = Rc::new(Cell::new(0));
    let slept = Rc::new(Cell::new(Duration::ZERO));
    let controller = PacingController::new(
        FakeClock(Rc::clone(&clock)),
        FakePacingSleeper {
            clock: Rc::clone(&clock),
            calls: Rc::clone(&calls),
            slept: Rc::clone(&slept),
        },
    );
    (RecordingPacer::new(controller), clock, calls, slept)
}

fn next_tagged(
    demux: &mut InputDemuxer,
) -> Result<Option<DemuxedPacket>, strimserver_v2::media::demux::DemuxError> {
    let selection = select_streams(&demux.stream_descriptors())
        .expect("the test fixture passes the strict selector");
    let deadline = demux.deadline();
    let mut tagged = TaggedDemuxer::with_deadline(demux, selection, deadline);
    strimserver_v2::media::source::PacketSource::next_packet(&mut tagged)
}

fn real_stream_startup_resources(video_encoder: Encoder) -> MediaTaskResources {
    let path = offline_clip_path();
    let offline = open_offline_demux(path.to_str().expect("utf8 fixture path"))
        .expect("the offline fixture opens");
    let source = SourcePipeline::software_test_from_demux(36, &offline)
        .expect("real-stream software source pipeline builds");
    let (_unused, audio_encoder) =
        software_test_encoders(36).expect("software encoders build");
    MediaTaskResources {
        pipeline: PipelineResources {
            profile: BuildProfile::SOFTWARE,
            hw: None,
            source,
            video_encoder,
            audio_encoder,
            scaled_height: 36,
            metrics: Arc::new(
                strimserver_v2::control::metrics::Metrics::new("test", "test"),
            ),
            telemetry: strimserver_v2::telemetry::TelemetryHandle::disabled(),
            pending_encode: BTreeMap::new(),
            pending_audio_encode: BTreeMap::new(),
            gpu_timing_queue: GpuTimingQueue::new(),
            obs_sei_uuid: strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID,
        },
        offline: Some(offline),
    }
}

struct PumpState {
    segment: SourceSegment,
    cancelled: AtomicBool,
}

impl PumpState {
    fn new() -> Self {
        Self {
            segment: SourceSegment::new(
                SourceSegmentId::FIRST,
                OutputTimeline::new(),
                OUTPUT_90K,
            ),
            cancelled: AtomicBool::new(false),
        }
    }
}

fn pump_fixture_video<S: RtmpSession>(
    resources: &mut MediaTaskResources,
    mux: &mut S,
    count: usize,
    item_from_live: bool,
    pacing: &mut RecordingPacer,
    state: &mut PumpState,
) {
    let mut pumped = 0usize;
    let mut timer =
        MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);
    pacing.set_source(if item_from_live {
        VideoSource::Live
    } else {
        VideoSource::Offline
    });
    while pumped < count {
        let mut item = match next_tagged(resources.offline.as_mut().expect("offline demux")) {
            Ok(Some(item)) => item,
            Ok(None) => panic!("the fixture ended after {pumped} video packets"),
            Err(error) => panic!("fixture read failed: {error:?}"),
        };
        if item.kind != PacketKind::Video {
            continue;
        }
        let source = if item_from_live {
            SourceId::Live
        } else {
            SourceId::Offline
        };
        item.set_source(source);
        state
            .segment
            .audio_liveness
            .note_frame(packet_media_time_us(&item.packet));
        state.segment.video_sink_tb =
            resources.source.video_filter.sink_time_base();
        state.segment.last_video_output = 0;
        {
            let mut packet_spans = Vec::new();
            let mut run = MediaRun {
                resources: &mut resources.pipeline,
                mux,
                segment: &mut state.segment,
                pacer: pacing,
                cancelled: &state.cancelled,
                timer: &mut timer,
                packet_spans: &mut packet_spans,
            };
            run.process_item(&item)
                .expect("production media dispatch succeeds");
        }
        pumped += 1;
    }
}

fn assert_strictly_increasing_video_dts(mux: &RecordingMux) {
    let mut previous_dts = None;
    for &(stream, dts, pts) in &mux.timestamps {
        assert_eq!(stream, StreamKind::Video, "only video was sent");
        assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
        if let Some(previous) = previous_dts {
            assert!(
                dts > previous,
                "written video DTS must strictly increase: {previous} -> {dts}"
            );
        }
        previous_dts = Some(dts);
    }
    assert!(!mux.timestamps.is_empty(), "the fixture frames must be written");
}

fn offline_clip_path() -> std::path::PathBuf {
    fn find(dir: &std::path::Path, depth: usize) -> Option<std::path::PathBuf> {
        if depth == 0 {
            return None;
        }
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.file_name().is_some_and(|name| {
                name == "strimserver-offline-2160p60.mp4"
            }) {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find(&path, depth - 1) {
                    return Some(found);
                }
            }
        }
        None
    }
    let root = std::env::var("TEST_SRCDIR").expect("TEST_SRCDIR is set by bazel test");
    find(std::path::Path::new(&root), 8)
        .expect("the offline clip is in the test runfiles")
}

fn write_fixture(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    static FIXTURE_SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "strimserver-{name}-{}-{seq}.ts",
        std::process::id()
    ));
    std::fs::write(&path, bytes).expect("write fixture");
    path
}

fn software_startup_resources(video_encoder: Encoder) -> MediaTaskResources {
    let path = offline_clip_path();
    let offline = open_offline_demux(path.to_str().expect("utf8 fixture path"))
        .expect("the offline fixture opens");
    let source =
        SourcePipeline::software_test(36).expect("software source pipeline builds");
    let (_unused, audio_encoder) =
        software_test_encoders(36).expect("software encoders build");
    MediaTaskResources {
        pipeline: PipelineResources {
            profile: BuildProfile::SOFTWARE,
            hw: None,
            source,
            video_encoder,
            audio_encoder,
            scaled_height: 36,
            metrics: Arc::new(
                strimserver_v2::control::metrics::Metrics::new("test", "test"),
            ),
            telemetry: strimserver_v2::telemetry::TelemetryHandle::disabled(),
            pending_encode: BTreeMap::new(),
            pending_audio_encode: BTreeMap::new(),
            gpu_timing_queue: GpuTimingQueue::new(),
            obs_sei_uuid: strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID,
        },
        offline: Some(offline),
    }
}

fn tcp_recording_mux(
    encoder: &Encoder,
) -> (RecordingMux, std::thread::JoinHandle<()>, Arc<std::sync::Mutex<Vec<u8>>>) {
    use std::io::Read;
    use std::sync::Mutex;

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
    let port = listener.local_addr().expect("local addr").port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept peer");
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => sink
                    .lock()
                    .expect("capture lock")
                    .extend_from_slice(&buffer[..n]),
            }
        }
    });
    let url = format!("tcp://127.0.0.1:{port}");
    let mut inner = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        FlvOptions::default(),
    )
    .expect("FLV output over TCP opens");
    inner.allow_software_test_codecs();
    inner
        .add_video_stream(encoder)
        .expect("video stream is configured");
    inner.write_header().expect("FLV header writes");
    let mux = RecordingMux {
        inner,
        timestamps: Vec::new(),
        trailer_at: None,
    };
    (mux, peer, captured)
}

fn tcp_recording_av_mux(
    video: &Encoder,
    audio: &Encoder,
) -> (RecordingMux, std::thread::JoinHandle<()>, Arc<std::sync::Mutex<Vec<u8>>>) {
    use std::io::Read;
    use std::sync::Mutex;

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
    let port = listener.local_addr().expect("local addr").port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept peer");
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => sink
                    .lock()
                    .expect("capture lock")
                    .extend_from_slice(&buffer[..n]),
            }
        }
    });
    let url = format!("tcp://127.0.0.1:{port}");
    let mut inner = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        FlvOptions::default(),
    )
    .expect("FLV output over TCP opens");
    inner.allow_software_test_codecs();
    inner
        .add_video_stream(video)
        .expect("video stream is configured");
    inner
        .add_audio_stream(audio)
        .expect("audio stream is configured");
    inner.write_header().expect("FLV header writes");
    let mux = RecordingMux {
        inner,
        timestamps: Vec::new(),
        trailer_at: None,
    };
    (mux, peer, captured)
}

struct AdoptionRecordingMux {
    inner: RecordingMux,
    sessions: Arc<LiveSessionSource>,
    live_packets: Arc<AtomicUsize>,
    cancel_on_first_packet: Arc<AtomicBool>,
    retained_at_trailer: Arc<AtomicUsize>,
}

impl RtmpSession for AdoptionRecordingMux {
    fn write_header(&mut self) -> Result<(), MuxError> {
        self.inner.write_header()
    }

    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
        if self.sessions.authority_sequence().is_some()
            && self.live_packets.fetch_add(1, Ordering::AcqRel) == 0
        {
            self.cancel_on_first_packet.store(true, Ordering::Release);
        }
        self.inner.write_packet(packet)
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        self.retained_at_trailer
            .store(self.sessions.len(), Ordering::Release);
        self.inner.write_trailer()
    }
}

struct InterposingSource<'a> {
    inner: &'a mut Encoder,
    injected: std::collections::VecDeque<Packet>,
}

impl EncodedPacketSource for InterposingSource<'_> {
    fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError> {
        if let Some(packet) = self.injected.pop_front() {
            return Ok(Some(packet));
        }
        self.inner.receive_packet()
    }

    fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision {
        self.inner.classify_video_packet(pts, size, is_key)
    }

    fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
        Encoder::fill_video_dts(self.inner, pts)
    }

    fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
        self.inner.video_ledger_mut()
    }
}

fn output_ticks_to_duration(ticks: i64) -> Duration {
    let ticks = ticks.max(0) as u128;
    let nanos = ticks.saturating_mul(1_000_000_000) / OUTPUT_TIME_BASE as u128;
    Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
}

fn software_reordering_video_encoder(
    scaled_height: u32,
    max_b_frames: i32,
    delay: i32,
) -> Encoder {
    let (width, height) = canvas_size(scaled_height);
    let mut encoder =
        Encoder::new(selected_video_encoder()).expect("software video encoder");
    encoder
        .set_time_base(VIDEO_ENCODER_TIME_BASE)
        .expect("video time base");
    encoder
        .set_frame_rate(AVRational {
            num: VIDEO_FPS,
            den: 1,
        })
        .expect("video frame rate");
    encoder
        .set_pixel_format(AV_PIX_FMT_YUV420P)
        .expect("video pixel format");
    encoder
        .set_dimensions(width, height)
        .expect("video dimensions");
    encoder
        .set_bit_rate(1_000_000, None, None, None)
        .expect("video bit rate");
    encoder.set_gop(12, max_b_frames).expect("video gop");
    encoder.open().expect("software video encoder opens");
    encoder
        .enable_video_dts(delay)
        .expect("video DTS generator enabled");
    encoder
}

fn encode_audio_frames(
    encoder: &mut Encoder,
    mux: &mut RecordingMux,
    timeline: &mut OutputTimeline,
    packet_clock: &mut AudioPacketClock,
    audio_samples: &mut i64,
    count: usize,
) {
    for _ in 0..count {
        let samples = 1_024i64;
        let output = timeline.audio_output_from_samples(*audio_samples, samples);
        *audio_samples = audio_samples.saturating_add(samples);
        let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
            .unwrap_or(output);
        let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, pts)
            .expect("audio frame allocates");
        encoder
            .send_frame(Some(&frame))
            .expect("libfdk_aac accepts the frame");
        drain_encoded(
            encoder,
            mux,
            PacketTimestamps::audio(packet_clock, pts, samples),
        )
        .expect("audio packet writes");
    }
}

fn run_audio_packet<S: RtmpSession>(
    resources: &mut PipelineResources,
    mux: &mut S,
    segment: &mut SourceSegment,
    timer: &mut MediaTimerRun,
    packet: &Packet,
    timing: PacketTiming,
) -> Result<(), TaskError> {
    let mut pacer = IdentityPacer;
    let cancelled = AtomicBool::new(false);
    let mut packet_spans = Vec::new();
    let mut run = MediaRun {
        resources,
        mux,
        segment,
        pacer: &mut pacer,
        cancelled: &cancelled,
        timer,
        packet_spans: &mut packet_spans,
    };
    run.process_audio(packet, timing, SourceId::Offline)
}

fn drive_item<S: RtmpSession>(
    resources: &mut MediaTaskResources,
    mux: &mut S,
    state: &mut PumpState,
    item: &DemuxedPacket,
) -> Result<(), TaskError> {
    let mut timer =
        MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);
    let mut pacer = IdentityPacer;
    let mut packet_spans = Vec::new();
    let mut run = MediaRun {
        resources: &mut resources.pipeline,
        mux,
        segment: &mut state.segment,
        pacer: &mut pacer,
        cancelled: &state.cancelled,
        timer: &mut timer,
        packet_spans: &mut packet_spans,
    };
    run.process_item(item)
}

fn unstamped_media_item() -> DemuxedPacket {
    let packet =
        Packet::new_with_payload(16, 0, 0, false).expect("synthetic packet allocates");
    DemuxedPacket::new(PacketKind::Other, packet)
}

fn advancing_media_item(media_us: i64) -> DemuxedPacket {
    let mut packet = Packet::new_with_payload(16, media_us, media_us, false)
        .expect("synthetic media packet allocates");
    packet.set_time_base(AVRational {
        num: 1,
        den: 1_000_000,
    });
    DemuxedPacket::new(PacketKind::Other, packet)
}

const LIVENESS_WINDOW: i64 =
    strimserver_v2::media::decode::AUDIO_LIVENESS_WINDOW_US;

const STALL_STEP: i64 = LIVENESS_WINDOW + 1;

#[derive(Default)]
struct AudioRecordingMux {
    audio: Vec<(i64, i64)>,
    trailers: usize,
}

impl RtmpSession for AudioRecordingMux {
    fn write_header(&mut self) -> Result<(), MuxError> {
        Ok(())
    }

    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
        assert_eq!(
            packet.stream(),
            StreamKind::Audio,
            "process_audio must only write audio packets"
        );
        self.audio
            .push((packet.packet().dts(), packet.packet().pts()));
        Ok(())
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        self.trailers += 1;
        Ok(())
    }
}

struct AudioProbe {
    mux: AudioRecordingMux,
    segment: SourceSegment,
    cancelled: AtomicBool,
    pacer: IdentityPacer,
    timer: MediaTimerRun,
}

impl AudioProbe {
    fn new() -> Self {
        Self {
            mux: AudioRecordingMux::default(),
            segment: SourceSegment::new(
                SourceSegmentId::FIRST,
                OutputTimeline::new(),
                OUTPUT_90K,
            ),
            cancelled: AtomicBool::new(false),
            pacer: IdentityPacer,
            timer: MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND),
        }
    }

    fn process(
        &mut self,
        resources: &mut PipelineResources,
        packet: &Packet,
    ) -> Result<(), TaskError> {
        self.process_with_boundary(resources, packet, None)
    }

    fn process_with_boundary(
        &mut self,
        resources: &mut PipelineResources,
        packet: &Packet,
        boundary_pts: Option<i64>,
    ) -> Result<(), TaskError> {
        self.timer.phase = match boundary_pts {
            Some(boundary) => super::super::timer::RunPhase::Finishing {
                mode: super::super::timer::FinishMode::Exact(boundary),
                boundary_seen: false,
            },
            None => super::super::timer::RunPhase::Running,
        };
        self.segment.video_sink_tb =
            resources.source.video_filter.sink_time_base();
        let mut packet_spans = Vec::new();
        let mut run = MediaRun {
            resources,
            mux: &mut self.mux,
            segment: &mut self.segment,
            pacer: &mut self.pacer,
            cancelled: &self.cancelled,
            timer: &mut self.timer,
            packet_spans: &mut packet_spans,
        };
        run.process_audio(packet, PacketTiming::default(), SourceId::Offline)
    }

    fn fill_to(
        &mut self,
        resources: &mut PipelineResources,
        target: i64,
    ) -> Result<(), TaskError> {
        self.segment.video_sink_tb =
            resources.source.video_filter.sink_time_base();
        let mut packet_spans = Vec::new();
        let mut run = MediaRun {
            resources,
            mux: &mut self.mux,
            segment: &mut self.segment,
            pacer: &mut self.pacer,
            cancelled: &self.cancelled,
            timer: &mut self.timer,
            packet_spans: &mut packet_spans,
        };
        run.fill_silence_to(target, SourceId::Offline)
    }
}

fn injected_audio_frame(pts: i64) -> Frame {
    let mut frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, pts)
        .expect("synthetic audio frame allocates");
    frame.fill_silence();
    frame
}

fn audio_drop_count(resources: &PipelineResources, reason: &str) -> u64 {
    let needle = format!("strimserver_audio_frames_dropped_total{{reason=\"{reason}\"}}");
    resources
        .metrics
        .render()
        .lines()
        .find_map(|line| line.strip_prefix(&needle))
        .and_then(|rest| rest.trim().parse().ok())
        .unwrap_or(0)
}

const SILENCE_FRAME_TICKS: i64 = 1_920;

fn audio_dts(mux: &RecordingMux) -> Vec<i64> {
    mux.timestamps
        .iter()
        .filter(|(stream, _, _)| *stream == StreamKind::Audio)
        .map(|(_, dts, _)| *dts)
        .collect()
}

use std::collections::HashMap;

use std::sync::{Arc, Mutex};

use strimserver_v2::ffi::av::gpu::{GpuEvent, GpuQuery, GpuTimingBackend};

#[derive(Clone, Copy)]
struct FakeState {
    query: GpuQuery,
    elapsed: Result<u64, i32>,
}

struct FakeGpuBackend {
    next_handle: Mutex<u64>,
    created: Mutex<Vec<u64>>,
    states: Mutex<HashMap<u64, FakeState>>,
    destroyed: Mutex<HashMap<u64, usize>>,
}

impl FakeGpuBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next_handle: Mutex::new(1),
            created: Mutex::new(Vec::new()),
            states: Mutex::new(HashMap::new()),
            destroyed: Mutex::new(HashMap::new()),
        })
    }

    fn set_query(&self, handle: u64, query: GpuQuery) {
        self.states
            .lock()
            .expect("lock")
            .entry(handle)
            .and_modify(|state| state.query = query)
            .or_insert(FakeState {
                query,
                elapsed: Ok(0),
            });
    }

    fn set_elapsed(&self, handle: u64, elapsed: Result<u64, i32>) {
        self.states
            .lock()
            .expect("lock")
            .entry(handle)
            .and_modify(|state| state.elapsed = elapsed)
            .or_insert(FakeState {
                query: GpuQuery::Complete,
                elapsed,
            });
    }

    fn last_created(&self) -> u64 {
        *self
            .created
            .lock()
            .expect("lock")
            .last()
            .expect("an event was created")
    }

    fn destroy_count(&self, handle: u64) -> usize {
        *self
            .destroyed
            .lock()
            .expect("lock")
            .get(&handle)
            .unwrap_or(&0)
    }
}

impl GpuTimingBackend for FakeGpuBackend {
    fn create(
        &self,
        _device_ref: *mut strimserver_v2::ffi::av::AVBufferRef,
    ) -> Option<u64> {
        let mut next = self.next_handle.lock().expect("lock");
        let handle = *next;
        *next += 1;
        self.created.lock().expect("lock").push(handle);
        self.states.lock().expect("lock").insert(
            handle,
            FakeState {
                query: GpuQuery::Complete,
                elapsed: Ok(0),
            },
        );
        Some(handle)
    }

    fn record(
        &self,
        _device_ref: *mut strimserver_v2::ffi::av::AVBufferRef,
        _event: u64,
    ) -> bool {
        true
    }

    fn query(&self, event: u64) -> GpuQuery {
        self.states
            .lock()
            .expect("lock")
            .get(&event)
            .map(|state| state.query)
            .unwrap_or(GpuQuery::Error(-1))
    }

    fn elapsed(&self, start: u64, _end: u64) -> Result<u64, i32> {
        self.states
            .lock()
            .expect("lock")
            .get(&start)
            .map(|state| state.elapsed)
            .unwrap_or(Err(-1))
    }

    fn destroy(&self, event: u64) {
        *self
            .destroyed
            .lock()
            .expect("lock")
            .entry(event)
            .or_insert(0) += 1;
    }
}

fn fake_event(backend: &Arc<FakeGpuBackend>) -> (GpuEvent, u64) {
    let event =
        GpuEvent::create(backend.clone(), std::ptr::null_mut()).expect("fake event");
    let handle = backend.last_created();
    (event, handle)
}

fn pending_with_filter_pair(
    backend: &Arc<FakeGpuBackend>,
    tag: i64,
) -> (PendingTrace, u64, u64) {
    let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
    trace.pts_us = tag;
    trace.stage_mut(STAGE_FILTER).mark(10, 20);
    let (start, start_handle) = fake_event(backend);
    let (end, end_handle) = fake_event(backend);
    let mut pending = PendingTrace::new(trace);
    pending.set_filter_gpu_start(Some(start));
    pending.set_filter_gpu_end(Some(end));
    (pending, start_handle, end_handle)
}

#[path = "software_pipeline_test/group_1.rs"]
mod group_1;

#[path = "software_pipeline_test/group_2.rs"]
mod group_2;

#[path = "software_pipeline_test/group_3.rs"]
mod group_3;

#[path = "software_pipeline_test/group_4.rs"]
mod group_4;

#[path = "software_pipeline_test/group_5.rs"]
mod group_5;
