    use super::*;

    use strimserver_v2::ffi::av::AV_CODEC_ID_HEVC;
    use strimserver_v2::media::source::StreamInfo;

    #[cfg(all(test, feature = "software"))]
    impl SourcePipeline {
        fn software_test(scaled_height: u32) -> Result<Self, String> {
            let source_video = StreamInfo {
                index: 0,
                codec_type: 0,
                codec_id: AV_CODEC_ID_HEVC,
                width: 64,
                height: 64,
                format: AV_PIX_FMT_YUV420P,
                time_base: AVRational { num: 1, den: 90_000 },
                sample_rate: 0,
                channels: 0,
                color_space: strimserver_v2::ffi::av::AVCOL_SPC_UNSPECIFIED,
                color_range: strimserver_v2::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            };
            let video_source_args = video_source_args(&source_video, AV_PIX_FMT_YUV420P);
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            let video_filter = FilterGraph::video(&video_chain, &video_source_args)
                .map_err(|error| operation_error("test filter graph", error))?;
            let video_decoder = Decoder::new(SOFTWARE_DECODER_NAME)
                .map_err(|error| operation_error("test decoder", error))?;
            let mut audio_decoder =
                Decoder::new("aac").map_err(|error| operation_error("test audio decoder", error))?;
            audio_decoder
                .apply_config(&DecoderConfig::software())
                .map_err(|error| operation_error("test audio decoder policy", error))?;
            audio_decoder
                .open()
                .map_err(|error| operation_error("test audio decoder open", error))?;
            let audio_source_args =
                "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo";
            let audio_filter = FilterGraph::audio(audio_filter_chain(), audio_source_args)
                .map_err(|error| operation_error("test audio filter graph", error))?;
            Ok(Self {
                video_decoder,
                audio_decoder,
                video_filter,
                audio_filter,
                video_chain,
                video_source_args,
                video_params: VideoSourceParams {
                    width: source_video.width,
                    height: source_video.height,
                    format: source_video.format,
                    time_base: source_video.time_base,
                    color_space: source_video.color_space,
                    color_range: source_video.color_range,
                },
                audio_source_args: audio_source_args.to_owned(),
                source_frames: None,
            })
        }

        pub(super) fn software_test_from_demux(
            scaled_height: u32,
            demux: &InputDemuxer,
        ) -> Result<Self, String> {
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            Self::build_with_chain(BuildProfile::SOFTWARE, None, demux, video_chain)
        }
    }

    #[cfg(all(test, feature = "software"))]
    fn software_test_encoders(scaled_height: u32) -> Result<(Encoder, Encoder), String> {
        let (width, height) = canvas_size(scaled_height);

        let mut video_encoder = Encoder::new(selected_video_encoder())
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_time_base(VIDEO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_frame_rate(AVRational { num: VIDEO_FPS, den: 1 })
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_dimensions(width, height)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_bit_rate(1_000_000, None, None, None)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_gop(12, 0)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_global_header()
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .open()
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .enable_video_dts(0)
            .map_err(|error| operation_error("test video DTS generator", error))?;

        let mut audio_encoder =
            Encoder::new("libfdk_aac").map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_time_base(AUDIO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_bit_rate(160_000, None, None, None)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_global_header()
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .open()
            .map_err(|error| operation_error("test audio encoder", error))?;

        Ok((video_encoder, audio_encoder))
    }

    #[cfg(test)]
    fn attribute_packet_spans<F: FnMut(PendingTrace)>(
        spans: &[PacketSpan],
        pending_video: &mut BTreeMap<i64, PendingTrace>,
        source: u8,
        generation: u64,
        emit: F,
    ) {
        let mut pending_audio = BTreeMap::new();
        attribute_packet_spans_split(
            spans,
            pending_video,
            Some(&mut pending_audio),
            source,
            generation,
            emit,
        );
    }

    #[cfg(all(test, feature = "software"))]
    mod software_pipeline_d78_tests {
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
        use strimserver_v2::media::rebase::OutputRebaser;
        use strimserver_v2::media::video_ledger::DESYNC_DROP_LIMIT;

        #[test]
        fn d78_finish_epoch_drains_and_rebuild_filters_recreates_the_software_graph() {
            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let (mut video_encoder, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let canvas = canvas_size(36);
            assert_eq!(
                (source.video_filter.sink_width(), source.video_filter.sink_height()),
                canvas,
                "the rebuilt graph must negotiate the fixed canvas"
            );

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let peer = std::thread::spawn(move || {
                let (_stream, _) = listener.accept().expect("accept peer");
                std::thread::sleep(Duration::from_millis(500));
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut mux = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");

            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut sink_tb = source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            drain_epoch_pipeline(
                &mut DrainTargets {
                    video_filter: &mut source.video_filter,
                    audio_filter: &mut source.audio_filter,
                    video_encoder: &mut video_encoder,
                    audio_encoder: &mut audio_encoder,
                    mux: &mut mux,
                    telemetry: &strimserver_v2::telemetry::TelemetryHandle::disabled(),
                    gpu_timing_queue: None,
                    pending_encode: None,
                    pending_audio_encode: None,
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                None,
                0,
            )
            .expect("finish_epoch drains the software pipeline");

            source
                .rebuild_filters(None)
                .expect("a fresh video graph rebuilds after finish");
            assert!(source.video_filter.is_configured());
            assert_eq!(
                (source.video_filter.sink_width(), source.video_filter.sink_height()),
                canvas
            );

            drop(mux);
            peer.join().expect("peer thread exits");
        }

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
                },
                offline: Some(offline),
            }
        }

        struct PumpState {
            video_tracker: DecodeErrorTracker,
            audio_tracker: DecodeErrorTracker,
            audio_liveness: AudioLivenessTracker,
            audio_presence: AudioPresence,
            audio_stall_recoveries: u32,
            generation: u64,
            rebaser: OutputRebaser,
            force_idr: bool,
            audio_clock: AudioPacketClock,
            audio_samples: i64,
            last_video_output: i64,
            cancelled: AtomicBool,
        }

        impl PumpState {
            fn new() -> Self {
                Self {
                    video_tracker: DecodeErrorTracker::new(),
                    audio_tracker: DecodeErrorTracker::new(),
                    audio_liveness: AudioLivenessTracker::new(),
                    audio_presence: AudioPresence::Present,
                    audio_stall_recoveries: MAX_AUDIO_STALL_RECOVERIES,
                    generation: 1,
                    rebaser: OutputRebaser::new(),
                    force_idr: true,
                    audio_clock: AudioPacketClock::new(),
                    audio_samples: 0,
                    last_video_output: 0,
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
            let mut last_video_output = 0i64;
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
                    .audio_liveness
                    .note_frame(packet_media_time_us(&item.packet));
                let mut sink_tb = resources.source.video_filter.sink_time_base();
                {
                    let mut packet_spans = Vec::new();
                    let mut run = MediaRun {
                        resources: &mut resources.pipeline,
                        mux,
                        video_tracker: &mut state.video_tracker,
                        audio_tracker: &mut state.audio_tracker,
                        audio_liveness: &mut state.audio_liveness,
                        audio_presence: &mut state.audio_presence,
                        audio_stall_recoveries: &mut state.audio_stall_recoveries,
                        generation: &mut state.generation,
                        rebaser: &mut state.rebaser,
                        video_sink_tb: &mut sink_tb,
                        force_idr: &mut state.force_idr,
                        audio_packet_clock: &mut state.audio_clock,
                        audio_samples: &mut state.audio_samples,
                        last_video_output: &mut last_video_output,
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

        #[test]
        fn d01_real_demuxer_descriptors_pass_the_production_selector() {
            let demux = open_offline_demux(
                offline_clip_path().to_str().expect("utf8 fixture path"),
            )
            .expect("the offline fixture opens");
            let descriptors = demux.stream_descriptors();
            assert!(
                descriptors
                    .iter()
                    .any(|stream| stream.codec_type == 0),
                "the fixture must advertise a video stream"
            );
            let selected = strimserver_v2::media::source::select_streams(&descriptors)
                .expect("the production selector accepts the real fixture");
            assert_eq!(selected.video, 0);
            assert!(selected.audio >= 0, "the fixture must carry exactly one AAC stream");
        }

        #[test]
        fn d114_build_with_chain_stores_the_mapped_video_params() {
            let path = offline_clip_path();
            let demux = open_offline_demux(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let selection = select_streams(&demux.stream_descriptors())
                .expect("the fixture passes the strict selector");
            let info = demux
                .stream_info(selection.video)
                .expect("the fixture has a video stream");

            let source = SourcePipeline::software_test_from_demux(36, &demux)
                .expect("the production build_with_chain path succeeds");

            let expected = video_source_params(&info, info.format);
            assert_eq!(
                source.video_params, expected,
                "build_with_chain must store the production StreamInfo -> VideoSourceParams mapping"
            );
            assert_eq!(
                source.video_params.color_space,
                strimserver_v2::ffi::av::AVCOL_SPC_BT709,
                "the real fixture signals bt709 and the stored params must keep it"
            );
            assert_eq!(
                source.video_params.color_range,
                strimserver_v2::ffi::av::AVCOL_RANGE_MPEG,
                "the real fixture signals tv/mpeg range and the stored params must keep it"
            );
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

        #[test]
        fn offline_probe_rejects_a_video_only_source() {
            let path = write_fixture(
                "video-only-probe",
                include_bytes!("../tests/data/video_only_fixture.ts"),
            );
            let config = RuntimeConfig {
                ingest_url: IngestUrl::new(
                    "127.0.0.1:1935",
                    "probe",
                    strimserver_v2::media::mux_rtmp::BandwidthTest::Disabled,
                ),
                offline_file: path.to_string_lossy().into_owned(),
                scaled_height: 36,
                video_encoder: VideoEncoderConfig::default(),
                audio_bitrate: 0,
                mux_config: MuxConfig::default(),
            };
            let error = match MediaTaskResources::initialize(
                &config,
                Arc::new(strimserver_v2::control::metrics::Metrics::new(
                    "test", "probe",
                )),
                strimserver_v2::telemetry::TelemetryHandle::disabled(),
            ) {
                Ok(_) => panic!("a video-only offline clip must be rejected"),
                Err(error) => error,
            };
            assert!(
                error.contains("no audio stream"),
                "the offline probe must fail with the strict selector's reason: {error}"
            );
            std::fs::remove_file(&path).ok();
        }

        #[test]
        fn validate_live_source_rejects_a_video_only_publisher() {
            let path = write_fixture(
                "video-only-validate",
                include_bytes!("../tests/data/video_only_fixture.ts"),
            );
            let demux = open_offline_demux(path.to_str().expect("utf8 fixture path"))
                .expect("the video-only clip opens");
            let (video_encoder, _audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let resources = software_startup_resources(video_encoder);
            let error = resources
                .validate_live_source(&demux)
                .expect_err("a video-only live source must be rejected");
            assert!(
                error.contains("no audio stream"),
                "validate_live_source must fail with the strict selector's reason: {error}"
            );
            std::fs::remove_file(&path).ok();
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

        #[test]
        fn d138_run_media_adopts_and_retains_a_live_publisher() {
            const LIVE_TS: &[u8] = include_bytes!("../tests/data/live_loop_fixture.ts");
            let offline_fixture = write_fixture(
                "d138-offline",
                include_bytes!("../tests/data/ingest_fixture.ts"),
            );

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("live listener binds");
            let live_port = listener.local_addr().expect("live listener addr").port();
            let live_stop = Arc::new(AtomicBool::new(false));
            let server_stop = live_stop.clone();
            let server = thread::spawn(move || {
                use std::io::Write;
                let (mut stream, _) = listener.accept().expect("media demuxer connects");
                'streaming: while !server_stop.load(Ordering::Acquire) {
                    for packet in LIVE_TS.chunks(188) {
                        if server_stop.load(Ordering::Acquire) {
                            break 'streaming;
                        }
                        if stream.write_all(packet).is_err() {
                            break 'streaming;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            });

            let (video_encoder, _audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let mut resources = software_startup_resources(video_encoder);
            resources.offline = Some(
                open_offline_demux(offline_fixture.to_str().expect("utf8 fixture path"))
                    .expect("the offline fixture opens"),
            );
            let config = RuntimeConfig {
                ingest_url: IngestUrl::new(
                    "127.0.0.1:1935",
                    "d138",
                    strimserver_v2::media::mux_rtmp::BandwidthTest::Disabled,
                ),
                offline_file: String::new(),
                scaled_height: 36,
                video_encoder: VideoEncoderConfig::default(),
                audio_bitrate: 0,
                mux_config: MuxConfig::default(),
            };

            let sessions: Arc<LiveSessionSource> = Arc::new(SessionSource::new());
            assert!(
                SRT_SESSIONS.set(sessions.clone()).is_ok(),
                "the test installs the session source once"
            );
            let shutdown = ShutdownToken::new();
            let context = TaskCtx::new(MEDIA_TASK_NAME, shutdown.clone());
            let cancel = context.shutdown.shared_flag();
            let (recording, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let live_packets = Arc::new(AtomicUsize::new(0));
            let retained_at_trailer = Arc::new(AtomicUsize::new(0));
            let mux = AdoptionRecordingMux {
                inner: recording,
                sessions: sessions.clone(),
                live_packets: live_packets.clone(),
                cancel_on_first_packet: cancel.clone(),
                retained_at_trailer: retained_at_trailer.clone(),
            };

            let timer_clock = MediaTimerClock::new();
            let media_clock = timer_clock.clone();
            let media = thread::spawn(move || {
                let config = config;
                let context = context;
                let mut report = MediaRunReport::default();
                run_media_with_session(
                    &mut resources,
                    &config,
                    &context,
                    &ProductionSourceFactory::new(),
                    move |_res, _cfg, _deadline| Ok(mux),
                    0,
                    &media_clock,
                    &mut report,
                )
            });

            thread::sleep(Duration::from_millis(50));
            let demux = open_offline_demux(&format!("tcp://127.0.0.1:{live_port}"))
                .expect("the real HEVC TCP publisher opens");
            let selection = select_streams(&demux.stream_descriptors())
                .expect("the live fixture passes the strict selector");
            let live_deadline = demux.deadline();
            let demux = TaggedDemuxer::with_deadline(demux, selection, live_deadline);
            let sequence = sessions.accept();
            sessions
                .offer_sequenced(demux, Arc::new(AtomicBool::new(false)), sequence)
                .expect("the live publisher installs into the drain");

            let deadline = Instant::now() + Duration::from_secs(60);
            while !media.is_finished() {
                if Instant::now() >= deadline {
                    shutdown.cancel();
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }

            let result = media.join().expect("the media thread exits");
            assert!(
                live_packets.load(Ordering::Acquire) >= 1,
                "the media task must adopt the publisher and produce a live packet (D138)"
            );
            assert!(
                sessions.authority_sequence().is_some(),
                "a successful live install must confirm media authority (D141)"
            );
            assert!(
                result.is_ok(),
                "the graceful stop requested by the first live packet must end the run cleanly: {result:?}"
            );

            assert_eq!(
                retained_at_trailer.load(Ordering::Acquire),
                1,
                "the run must return the live publisher before the trailer (D133)"
            );
            assert_eq!(sessions.len(), 1, "the publisher must be retained in the drain");
            let reclaim_deadline = Instant::now() + Duration::from_secs(30);
            let (retained, retained_sequence) = loop {
                if let Some(retained) = sessions.take_with_sequence(
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(2),
                ) {
                    break retained;
                }
                assert!(
                    Instant::now() < reclaim_deadline,
                    "a retained publisher must be reusable, not rejected (D138)"
                );
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(
                sessions.authority_sequence(),
                Some(retained_sequence),
                "the media task must confirm the publisher it successfully installed (D141)"
            );
            assert_eq!(
                retained_sequence, sequence,
                "the reclaimed publisher must be the one media installed (D138)"
            );
            drop(retained);

            sessions.shutdown(Duration::from_secs(1));
            live_stop.store(true, Ordering::Release);
            server.join().expect("the live publisher exits");
            peer.join().expect("the recording peer exits");
            std::fs::remove_file(&offline_fixture).ok();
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

        #[test]
        fn d92_bogus_encoder_packet_is_dropped_and_egress_continues() {
            const FRAMES: i64 = 60;
            const SOURCE_TICKS_PER_FRAME: i64 = 90_000 / VIDEO_FPS as i64;

            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let mut encoder = software_reordering_video_encoder(36, 2, 2);
            let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);

            let mut rebaser = OutputRebaser::new();
            let mut force_idr = true;
            let mut empty_outcome = None;
            let mut nonempty_outcome = None;
            let mut written_at_injection = 0usize;

            for index in 0..FRAMES {
                let sink_tb = source.video_filter.sink_time_base();
                let mut frame = Frame::new_video(
                    64,
                    64,
                    AV_PIX_FMT_YUV420P,
                    index * SOURCE_TICKS_PER_FRAME,
                )
                .expect("video frame allocates");
                source
                    .video_filter
                    .push_frame(&mut frame)
                    .expect("filter accepts the frame");
                while let Some(mut filtered) =
                    source.video_filter.pull_frame().expect("filter pull")
                {
                    let input = rescale(filtered.pts(), sink_tb, OUTPUT_90K).unwrap_or(0);
                    let output = rebaser.rebase_video(input);
                    let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                        .unwrap_or(output);
                    filtered.set_pts(pts);
                    apply_forced_idr(&mut filtered, &mut force_idr);
                    encoder
                        .send_frame(Some(&filtered))
                        .expect("video frame accepted");

                    if index == 30 {
                        written_at_injection = mux.timestamps.len();
                        let empty = Packet::new_with_payload(0, 0, 32, false)
                            .expect("empty bogus packet");
                        let mut injected = InterposingSource {
                            inner: &mut encoder,
                            injected: std::collections::VecDeque::from(vec![empty]),
                        };
                        let outcome =
                            drain_encoded(&mut injected, &mut mux, PacketTimestamps::video())
                                .expect("the empty bogus packet is dropped, not operation_error");
                        empty_outcome = Some(outcome);
                    } else if index == 40 {
                        let nonempty = Packet::new_with_payload(256, 0, 32, false)
                            .expect("non-empty bogus packet");
                        let mut injected = InterposingSource {
                            inner: &mut encoder,
                            injected: std::collections::VecDeque::from(vec![nonempty]),
                        };
                        let outcome =
                            drain_encoded(&mut injected, &mut mux, PacketTimestamps::video())
                                .expect("the non-empty bogus packet is dropped, not operation_error");
                        nonempty_outcome = Some(outcome);
                    } else {
                        let outcome =
                            drain_encoded(&mut encoder, &mut mux, PacketTimestamps::video())
                                .expect("video packet writes");
                        if outcome.request_idr {
                            force_idr = true;
                        }
                    }
                }
            }

            let empty_outcome = empty_outcome.expect("the empty variant was injected");
            let nonempty_outcome = nonempty_outcome.expect("the non-empty variant was injected");
            assert!(
                !empty_outcome.request_idr,
                "an empty packet must not request an IDR"
            );
            assert!(
                nonempty_outcome.request_idr,
                "a dropped non-empty packet must request an IDR"
            );

            let counters = encoder.video_ledger_counters();
            assert_eq!(counters.dropped_empty, 1, "empty bogus packet counted");
            assert!(
                counters.dropped_duplicate >= 1,
                "non-empty PTS 0 is a duplicate after the first real packet"
            );
            assert!(
                !encoder.video_dts_warned(),
                "the DTS generator must never see the bogus PTS"
            );

            let mut previous_dts = None;
            let mut zero_pts = 0usize;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "written video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                if pts == 0 {
                    zero_pts += 1;
                }
                previous_dts = Some(dts);
            }
            assert_eq!(
                zero_pts, 1,
                "the injected PTS-0 packets must not be written"
            );
            assert!(
                mux.timestamps.len() > written_at_injection + 5,
                "egress must continue after the bogus packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d94_stale_pts_zero_beyond_horizon_is_dropped_and_requests_idr() {
            const FRAMES: i64 = 300;
            const INJECT_AT: i64 = 290;

            let mut encoder = software_reordering_video_encoder(36, 0, 0);
            let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);
            let mut stale_outcome = None;
            let mut written_at_injection = 0usize;

            for index in 0..FRAMES {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, index)
                    .expect("video frame allocates");
                encoder
                    .send_frame(Some(&frame))
                    .expect("video frame accepted");

                if index == INJECT_AT {
                    written_at_injection = mux.timestamps.len();
                    let bogus = Packet::new_with_payload(256, 0, 32, false)
                        .expect("stale bogus packet");
                    let mut injected = InterposingSource {
                        inner: &mut encoder,
                        injected: std::collections::VecDeque::from(vec![bogus]),
                    };
                    stale_outcome = Some(
                        drain_encoded(&mut injected, &mut mux, PacketTimestamps::video())
                            .expect("a stale packet is dropped, not operation_error"),
                    );
                } else {
                    drain_encoded(&mut encoder, &mut mux, PacketTimestamps::video())
                        .expect("video packet writes");
                }
            }

            let stale = stale_outcome.expect("the stale packet was injected");
            assert!(
                stale.request_idr,
                "a stale non-empty drop must request an IDR"
            );
            let counters = encoder.video_ledger_counters();
            assert!(
                counters.dropped_stale >= 1,
                "beyond the horizon the PTS-0 packet is stale: {counters:?}"
            );
            assert_eq!(
                counters.dropped_duplicate, 0,
                "the packet must not land in the duplicate branch: {counters:?}"
            );
            assert_eq!(counters.dropped_empty, 0);
            assert!(
                !encoder.video_dts_warned(),
                "the DTS generator must never see the stale PTS"
            );

            let mut previous_dts = None;
            let mut zero_pts = 0usize;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "written video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                if pts == 0 {
                    zero_pts += 1;
                }
                previous_dts = Some(dts);
            }
            assert_eq!(zero_pts, 1, "only the real first frame has PTS 0");
            assert!(
                mux.timestamps.len() > written_at_injection + 5,
                "egress must continue after the stale drop"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d94_nine_stale_nonempty_packets_trip_the_desync_restart() {
            fn inject_stale(count: usize) -> (Result<(), TaskError>, usize, u64) {
                let mut encoder = software_reordering_video_encoder(36, 0, 0);
                let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);
                let mut result = Ok(());
                for index in 0..count {
                    let pts = 1_000_000 + index as i64;
                    let bogus = Packet::new_with_payload(256, pts, pts, false)
                        .expect("stale bogus packet");
                    let mut injected = InterposingSource {
                        inner: &mut encoder,
                        injected: std::collections::VecDeque::from(vec![bogus]),
                    };
                    if let Err(error) =
                        drain_encoded(&mut injected, &mut mux, PacketTimestamps::video())
                    {
                        result = Err(error);
                        break;
                    }
                }
                let written = mux.timestamps.len();
                let dropped = encoder.video_ledger_counters().dropped_stale;
                mux.write_trailer().expect("FLV trailer writes");
                drop(mux);
                peer.join().expect("peer thread exits");
                (result, written, dropped)
            }

            let (eight, written_eight, dropped_eight) =
                inject_stale(DESYNC_DROP_LIMIT);
            assert!(
                eight.is_ok(),
                "eight stale drops are below the desync bound"
            );
            assert_eq!(dropped_eight, 8);
            assert_eq!(written_eight, 0, "no stale packet may reach the muxer");

            let (nine, written_nine, _dropped_nine) =
                inject_stale(DESYNC_DROP_LIMIT + 1);
            let error = nine.expect_err("the ninth stale drop must restart");
            match error {
                TaskError::Restartable(RestartableError::EncodeDied(message)) => assert!(
                    message.contains("encoder timestamp desync"),
                    "unexpected desync message: {message}"
                ),
                other => panic!("expected Restartable(EncodeDied), got {other:?}"),
            }
            assert_eq!(written_nine, 0, "no bogus packet may reach the muxer");
        }

        #[test]
        fn d93_production_pacing_controller_paces_offline_only() {
            use std::cell::Cell;
            use std::rc::Rc;
            use std::sync::atomic::AtomicBool;
            use std::time::Duration;

            struct FakeClock(Rc<Cell<Duration>>);
            impl MonotonicClock for FakeClock {
                fn now(&self) -> Duration {
                    self.0.get()
                }
            }
            struct FakeSleeper {
                clock: Rc<Cell<Duration>>,
                slept: Rc<Cell<Duration>>,
            }
            impl PacerSleeper for FakeSleeper {
                fn sleep(&mut self, duration: Duration) {
                    self.clock.set(self.clock.get() + duration);
                    self.slept.set(self.slept.get() + duration);
                }
            }
            let clock = Rc::new(Cell::new(Duration::ZERO));
            let slept = Rc::new(Cell::new(Duration::ZERO));
            let cancel = AtomicBool::new(false);
            let mut offline = PacingController::new(
                FakeClock(Rc::clone(&clock)),
                FakeSleeper {
                    clock: Rc::clone(&clock),
                    slept: Rc::clone(&slept),
                },
            );
            const FRAME_90K: i64 = strimserver_v2::media::pacing::OUTPUT_TICKS_PER_SECOND / 60;
            for index in 0..180i64 {
                let _ = offline.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
            }
            assert!(
                offline.total_slept() > Duration::from_secs(2),
                "offline frames must be paced (slept {:?})",
                offline.total_slept()
            );

            let live_clock = Rc::new(Cell::new(Duration::ZERO));
            let live_slept = Rc::new(Cell::new(Duration::ZERO));
            let mut live = PacingController::new(
                FakeClock(Rc::clone(&live_clock)),
                FakeSleeper {
                    clock: Rc::clone(&live_clock),
                    slept: Rc::clone(&live_slept),
                },
            );
            for index in 0..180i64 {
                assert_eq!(
                    live.pace(VideoSource::Live, index * FRAME_90K, &cancel),
                    PaceResult::NotPaced
                );
            }
            assert_eq!(
                live_slept.get(),
                Duration::ZERO,
                "a live publisher must never be delayed"
            );
        }

        #[test]
        fn d98_offline_process_video_paces_real_fixture_frames() {
            const FRAMES: usize = 180;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, sleep_calls, sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                FRAMES,
                false,
                &mut pacing,
                &mut state,
            );

            let media = Duration::from_secs(3);
            let expected = media - INITIAL_LEAD;
            let actual = pacing.total_slept();
            let tolerance = Duration::from_millis(80);
            assert!(
                actual >= expected - tolerance && actual <= expected + tolerance,
                "offline processing must pace to media-minus-lead: slept {actual:?}, expected {expected:?}"
            );
            assert!(pacing.sleeps() > 0, "offline frames must sleep");
            assert_eq!(
                sleeper_slept.get(),
                actual,
                "the pacer's total must match the injected sleeper's total"
            );
            assert_eq!(
                sleep_calls.get(),
                pacing.sleeps(),
                "the sleeper call count must match the pacer's sleep count"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d98_live_process_video_never_sleeps_for_real_fixture_frames() {
            const FRAMES: usize = 180;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, sleep_calls, sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                FRAMES,
                true,
                &mut pacing,
                &mut state,
            );

            assert_eq!(pacing.sleeps(), 0, "live frames must never request a sleep");
            assert_eq!(
                pacing.total_slept(),
                Duration::ZERO,
                "live frames must never accrue pacing time"
            );
            assert_eq!(pacing.behind_count(), 0, "live frames must not be paced");
            assert_eq!(sleep_calls.get(), 0, "the sleeper must never be called");
            assert_eq!(sleeper_slept.get(), Duration::ZERO);
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d98_live_to_offline_transition_reanchors_instead_of_catching_up() {
            const OFFLINE_BEFORE: usize = 90;
            const LIVE: usize = 60;
            const OFFLINE_AFTER: usize = 90;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, _sleep_calls, _sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                OFFLINE_BEFORE,
                false,
                &mut pacing,
                &mut state,
            );
            let slept_before_live = pacing.total_slept();
            assert!(slept_before_live > Duration::ZERO);

            pump_fixture_video(
                &mut resources,
                &mut mux,
                LIVE,
                true,
                &mut pacing,
                &mut state,
            );
            assert_eq!(
                pacing.total_slept(),
                slept_before_live,
                "the live stretch must not sleep"
            );

            let before_second_offline = pacing.total_slept();
            pump_fixture_video(
                &mut resources,
                &mut mux,
                OFFLINE_AFTER,
                false,
                &mut pacing,
                &mut state,
            );
            let after_switch = pacing.total_slept() - before_second_offline;
            let media = Duration::from_millis((OFFLINE_AFTER as u64) * 1000 / 60);
            let expected = media - INITIAL_LEAD;
            let tolerance = Duration::from_millis(80);
            assert!(
                after_switch >= expected - tolerance && after_switch <= expected + tolerance,
                "offline after live must track the new anchor: slept {after_switch:?}, expected {expected:?} (a catch-up stall means no re-anchor)"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        fn output_ticks_to_duration(ticks: i64) -> Duration {
            let ticks = ticks.max(0) as u128;
            let nanos = ticks.saturating_mul(1_000_000_000) / OUTPUT_TIME_BASE as u128;
            Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
        }

        #[test]
        fn d104_offline_eof_loops_keep_pacing_on_rebased_output() {
            const LOOPS: usize = 2;
            const FRAMES_PER_LOOP: usize = 60;
            const FRAME_TICKS: i64 = OUTPUT_TIME_BASE / VIDEO_FPS as i64;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, _sleep_calls, sleeper_slept) = fake_pacing_controller();
            pacing.reset();
            let mut state = PumpState::new();

            let mut previous_paced_end = 0i64;
            let mut loop_media = Vec::with_capacity(LOOPS);
            let mut loop_slept = Vec::with_capacity(LOOPS);

            for loop_index in 0..LOOPS {
                let slept_before = pacing.total_slept();
                pump_fixture_video(
                    &mut resources,
                    &mut mux,
                    FRAMES_PER_LOOP,
                    false,
                    &mut pacing,
                    &mut state,
                );
                let paced_end = state.rebaser.next_video_out();
                let media = if loop_index == 0 {
                    output_ticks_to_duration(paced_end - FRAME_TICKS)
                } else {
                    output_ticks_to_duration(paced_end - previous_paced_end)
                };
                loop_media.push(media);
                loop_slept.push(pacing.total_slept() - slept_before);
                previous_paced_end = paced_end;

                let mut sink_tb = resources.source.video_filter.sink_time_base();
                handle_offline_eof(
                    &mut resources.pipeline,
                    resources.offline.as_mut().expect("offline demux"),
                    &mut mux,
                    &mut EpochState {
                        rebaser: &mut state.rebaser,
                        audio_packet_clock: &mut state.audio_clock,
                        audio_samples: &mut state.audio_samples,
                        video_sink_tb: &mut sink_tb,
                        force_idr: &mut state.force_idr,
                        video_tracker: &mut state.video_tracker,
                        audio_tracker: &mut state.audio_tracker,
                        generation: &mut state.generation,
                        audio_presence: state.audio_presence,
                    },
                    None,
                    0,
                    &mut state.audio_liveness,
                    &mut state.audio_presence,
                )
                .expect("the production offline EOF transition succeeds");
            }

            let tolerance = Duration::from_millis(5);
            let first_expected = loop_media[0] - INITIAL_LEAD;
            assert!(
                loop_slept[0] >= first_expected - tolerance
                    && loop_slept[0] <= first_expected + tolerance,
                "first loop must pace to media-minus-lead: slept {:?}, expected {:?}",
                loop_slept[0],
                first_expected
            );
            for loop_index in 1..LOOPS {
                assert!(
                    loop_slept[loop_index] >= loop_media[loop_index] - tolerance
                        && loop_slept[loop_index] <= loop_media[loop_index] + tolerance,
                    "loop {loop_index} must sleep for its full media duration after the \
                     first loop: slept {:?}, expected {:?} (a re-anchor at the EOF loop \
                     would re-pay the lead)",
                    loop_slept[loop_index],
                    loop_media[loop_index]
                );
            }

            let total_media: Duration = loop_media.iter().copied().sum();
            let expected_total = total_media - INITIAL_LEAD;
            let actual_total = pacing.total_slept();
            assert!(
                actual_total >= expected_total - tolerance
                    && actual_total <= expected_total + tolerance,
                "two loops must pace to total media minus one lead: slept {actual_total:?}, \
                 expected {expected_total:?}"
            );
            assert_eq!(
                pacing.behind_count(),
                0,
                "a continuous output timeline must never be classified Behind (A1 paces on \
                 the looping input PTS)"
            );
            assert_eq!(
                pacing.anchor_count(),
                1,
                "an offline EOF loop must not re-anchor the pacer (D105); anchors={}",
                pacing.anchor_count()
            );
            assert_eq!(
                sleeper_slept.get(),
                actual_total,
                "the injected sleeper must see exactly the pacer's total"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d92_run_start_drops_previous_run_packets_and_restarts_dts() {
            const OLD_START: i64 = -2;

            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let old_pts: Vec<i64> = (OLD_START..OLD_START + 2).collect();
            for &pts in &old_pts {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, pts)
                    .expect("old video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("old frame accepted");
            }

            let _rebaser = begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("the run-start reset succeeds");
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);

            drain_encoded(
                &mut resources.video_encoder,
                &mut mux,
                PacketTimestamps::video(),
            )
            .expect("stale packets are dropped, not operation_error");
            assert!(
                resources.video_encoder.video_ledger_counters().dropped_stale
                    >= old_pts.len() as u64,
                "the reset ledger must drop every previous-run packet"
            );

            for pts in 0..24i64 {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, pts)
                    .expect("new video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("the encoder still accepts frames after the reset");
                drain_encoded(
                    &mut resources.video_encoder,
                    &mut mux,
                    PacketTimestamps::video(),
                )
                .expect("new video packet writes");
            }

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video);
                assert!(
                    !old_pts.contains(&pts),
                    "a previous-run packet (pts {pts}) reached the new mux"
                );
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "new-run video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            assert!(
                !mux.timestamps.is_empty(),
                "the new run must write its own packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d92_run_start_seeks_the_offline_clip_to_its_first_packet() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));

            let read_first_video = |demuxer: &mut InputDemuxer| loop {
                match next_tagged(demuxer).expect("demux read") {
                    Some(item) if item.kind == PacketKind::Video => break item,
                    Some(_) => continue,
                    None => panic!("the test clip ended before its first video packet"),
                }
            };

            let first = read_first_video(resources.offline.as_mut().expect("offline demux"));
            let first_pts = first.packet.pts();
            for _ in 0..3 {
                let _ = next_tagged(resources.offline.as_mut().expect("offline demux")).expect("demux advance");
            }

            let _rebaser = begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("the run-start reset succeeds");
            let after = read_first_video(resources.offline.as_mut().expect("offline demux"));
            assert!(
                after.packet.is_key(),
                "run start must seek the offline clip back to its first keyframe"
            );
            assert!(
                after.packet.pts() <= first_pts,
                "run start must rewind, not advance: {} -> {}",
                first_pts,
                after.packet.pts()
            );
        }

        #[test]
        fn d88_audio_dts_stay_monotonic_across_encoder_epochs() {
            let (_video_encoder, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let peer = std::thread::spawn(move || {
                let (_stream, _) = listener.accept().expect("accept peer");
                std::thread::sleep(Duration::from_secs(1));
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut inner = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            inner
                .add_audio_stream(&audio_encoder)
                .expect("audio stream is configured");
            inner.write_header().expect("FLV header writes");
            let mut mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };

            let mut rebaser = OutputRebaser::new();
            let mut packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            for epoch in 0..2 {
                if epoch > 0 {
                    rebaser = OutputRebaser::new();
                    audio_samples = 0;
                }
                for _ in 0..8 {
                    let samples = 1_024i64;
                    let output = rebaser.rebase_audio(audio_samples, samples);
                    audio_samples = audio_samples.saturating_add(samples);
                    let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                        .unwrap_or(output);
                    let frame =
                        Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, pts)
                            .expect("audio frame allocates");
                    audio_encoder
                        .send_frame(Some(&frame))
                        .expect("libfdk_aac accepts the frame");
                    drain_encoded(
                        &mut audio_encoder,
                        &mut mux,
                        PacketTimestamps::audio(&mut packet_clock, pts, samples),
                    )
                    .expect("audio packet writes");
                }
            }
            audio_encoder
                .send_frame(None)
                .expect("encoder accepts the final flush frame");
            drain_encoded(
                &mut audio_encoder,
                &mut mux,
                PacketTimestamps::audio(&mut packet_clock, audio_samples, 1_024),
            )
            .expect("flushed audio packet writes");
            mux.write_trailer().expect("FLV trailer writes");

            let mut last_dts: Option<i64> = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Audio, "only audio was sent");
                if let Some(previous) = last_dts {
                    assert!(
                        dts > previous,
                        "audio DTS went backward across the epoch reset: {previous} -> {dts}"
                    );
                }
                assert!(pts >= dts, "audio PTS {pts} < DTS {dts}");
                last_dts = Some(dts);
            }
            assert!(
                mux.timestamps.len() >= 16,
                "expected both epochs' audio, saw {} packets",
                mux.timestamps.len()
            );
            drop(mux);
            peer.join().expect("peer thread exits");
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

        #[test]
        fn offline_eof_epoch_drain_respects_an_exact_timer_cut() {
            const FRAME_TICKS: i64 = OUTPUT_TIME_BASE / VIDEO_FPS as i64;
            const FRAMES: i64 = 6;
            const CUT: i64 = FRAME_TICKS * 3;

            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let sink_tb = resources.source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut sink_tb = sink_tb;

            for index in 0..FRAMES {
                let mut frame = Frame::new_video(
                    64,
                    64,
                    AV_PIX_FMT_YUV420P,
                    index * FRAME_TICKS,
                )
                .expect("video frame allocates");
                resources
                    .source
                    .video_filter
                    .push_frame(&mut frame)
                    .expect("filter accepts the frame");
            }

            finish_epoch(
                &mut resources,
                &mut mux,
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                Some(CUT),
                0,
            )
            .expect("the EOF epoch drain completes");

            let video_outputs: Vec<i64> = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Video)
                .map(|&(_, _, pts)| {
                    rescale(pts, VIDEO_ENCODER_TIME_BASE, OUTPUT_90K).unwrap_or(pts)
                })
                .collect();
            assert!(
                !video_outputs.is_empty(),
                "the drain must write the pre-boundary frames"
            );
            assert!(
                video_outputs.iter().all(|&pts| pts < CUT),
                "the EOF drain wrote a frame at/after the timer boundary: {video_outputs:?}"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d91_video_dts_stays_monotonic_across_two_reordering_epochs() {
            use std::io::Read;
            use std::sync::Mutex;

            const FRAMES_PER_EPOCH: i64 = 24;
            const MAX_B_FRAMES: i32 = 2;
            const SOURCE_TICKS_PER_FRAME: i64 = 90_000 / VIDEO_FPS as i64;

            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let (_unused_video, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let mut video_encoder =
                software_reordering_video_encoder(36, MAX_B_FRAMES, MAX_B_FRAMES);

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
                .add_video_stream(&video_encoder)
                .expect("video stream is configured");
            inner.write_header().expect("FLV header writes");
            let mut mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };

            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut epoch_packet_counts = Vec::new();
            let mut boundary_preserved_timeline = false;

            for _epoch in 0..2 {
                let mut sink_tb = source.video_filter.sink_time_base();
                for index in 0..FRAMES_PER_EPOCH {
                    let mut frame = Frame::new_video(
                        64,
                        64,
                        AV_PIX_FMT_YUV420P,
                        index * SOURCE_TICKS_PER_FRAME,
                    )
                    .expect("video frame allocates");
                    source
                        .video_filter
                        .push_frame(&mut frame)
                        .expect("filter accepts the frame");
                    while let Some(mut filtered) =
                        source.video_filter.pull_frame().expect("filter pull")
                    {
                        let input = rescale(filtered.pts(), sink_tb, OUTPUT_90K).unwrap_or(0);
                        let output = rebaser.rebase_video(input);
                        let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                            .unwrap_or(output);
                        filtered.set_pts(pts);
                        apply_forced_idr(&mut filtered, &mut force_idr);
                        video_encoder
                            .send_frame(Some(&filtered))
                            .expect("video frame accepted");
                        drain_encoded(&mut video_encoder, &mut mux, PacketTimestamps::video())
                            .expect("video packet writes");
                    }
                }

                let recorded_before = video_encoder.video_dts_last_input_pts();
                drain_epoch_pipeline(
                    &mut DrainTargets {
                        video_filter: &mut source.video_filter,
                        audio_filter: &mut source.audio_filter,
                        video_encoder: &mut video_encoder,
                        audio_encoder: &mut audio_encoder,
                        mux: &mut mux,
                        telemetry: &strimserver_v2::telemetry::TelemetryHandle::disabled(),
                        gpu_timing_queue: None,
                        pending_encode: None,
                        pending_audio_encode: None,
                        trace_source: SOURCE_OFFLINE,
                    },
                    &mut EpochState {
                        rebaser: &mut rebaser,
                        audio_packet_clock: &mut audio_packet_clock,
                        audio_samples: &mut audio_samples,
                        video_sink_tb: &mut sink_tb,
                        force_idr: &mut force_idr,
                        video_tracker: &mut video_tracker,
                        audio_tracker: &mut audio_tracker,
                        generation: &mut generation,
                        audio_presence: AudioPresence::Present,
                    },
                    None,
                    0,
                )
                .expect("the production epoch drain completes");
                boundary_preserved_timeline = video_encoder
                    .video_dts_last_input_pts()
                    .is_some_and(|last| recorded_before.is_some_and(|before| last >= before));
                source
                    .rebuild_filters(None)
                    .expect("fresh video graph rebuilds after the boundary");
                rebaser.on_discontinuity();
                epoch_packet_counts.push(mux.timestamps.len());
            }

            assert!(
                epoch_packet_counts[0] > 0,
                "the first epoch must emit video packets"
            );
            assert!(
                epoch_packet_counts[1] > epoch_packet_counts[0],
                "the second epoch must add video packets: {epoch_packet_counts:?}"
            );
            assert!(
                !video_encoder.video_dts_warned(),
                "the session-global generator must not warn across the boundary"
            );

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "video DTS must strictly increase across the epoch boundary: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            assert!(
                boundary_preserved_timeline,
                "the in-run boundary must not reset the session-global DTS generator"
            );
            assert!(
                !captured.lock().expect("capture lock").is_empty(),
                "the real FLV/TCP peer must receive bytes"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d91_supervisor_restart_clock_reset_restores_monotonic_video_dts() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 2, 2));

            for pts in [1000, 1001, 1002] {
                resources
                    .video_encoder
                    .fill_video_dts(pts)
                    .expect("the first session generates DTS");
            }

            resources.video_encoder.flush();
            let stale: Vec<i64> = [0, 3, 1, 2]
                .into_iter()
                .map(|pts| {
                    resources
                        .video_encoder
                        .fill_video_dts(pts)
                        .expect("the retained generator still fills")
                })
                .collect();
            assert!(
                stale.windows(2).any(|pair| pair[1] < pair[0]),
                "a retained window fed a restarted clock must be non-monotonic: {stale:?}"
            );
            assert!(
                resources.video_encoder.video_dts_warned(),
                "the stale retained window must raise the non-increasing-DTS warning"
            );

            let _rebaser = begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("the run-start reset succeeds");
            let fresh: Vec<i64> = [0, 3, 1, 2, 6, 4, 5]
                .into_iter()
                .map(|pts| {
                    resources
                        .video_encoder
                        .fill_video_dts(pts)
                        .expect("the reset generator fills")
                })
                .collect();
            assert!(
                fresh.windows(2).all(|pair| pair[1] >= pair[0]),
                "reset_video_dts at the clock restart must restore monotonic DTS: {fresh:?}"
            );
            assert!(
                !resources.video_encoder.video_dts_warned(),
                "a reset new session must not inherit the stale warning"
            );
        }

        fn encode_audio_frames(
            encoder: &mut Encoder,
            mux: &mut RecordingMux,
            rebaser: &mut OutputRebaser,
            packet_clock: &mut AudioPacketClock,
            audio_samples: &mut i64,
            count: usize,
        ) {
            for _ in 0..count {
                let samples = 1_024i64;
                let output = rebaser.rebase_audio(*audio_samples, samples);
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

        #[test]
        fn d95_graceful_stop_drains_aac_tail_before_trailer_and_reuses_encoder() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;

            encode_audio_frames(
                &mut resources.audio_encoder,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                8,
            );
            let before_tail = mux.timestamps.len();
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let pipeline = &mut resources.pipeline;
            finish_graceful_tail_if_ok(
                &Ok(()),
                &mut DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: Some(&mut pipeline.pending_encode),
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                None,
                0,
            )
            .expect("a graceful stop drains the tail");
            let after_tail = mux.timestamps.len();
            assert!(
                after_tail > before_tail,
                "libfdk_aac's delayed tail must be drained"
            );
            assert!(
                mux.trailer_at.is_none(),
                "the tail must be written before the trailer"
            );

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Audio, "only audio was sent");
                assert!(dts <= pts, "audio PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "audio DTS must strictly increase across the tail: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }

            let _rebaser =
                begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("run start tolerates a drained encoder");
            let tail_pts = audio_packet_clock.next_out();
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, tail_pts)
                .expect("new audio frame allocates");
            resources
                .audio_encoder
                .send_frame(Some(&frame))
                .expect("the encoder is reusable after the tail drain");
            drain_encoded(
                &mut resources.audio_encoder,
                &mut mux,
                PacketTimestamps::audio(
                    &mut audio_packet_clock,
                    tail_pts,
                    AUDIO_TAIL_FRAME_SAMPLES,
                ),
            )
            .expect("new audio still encodes");
            assert!(
                mux.timestamps.len() > after_tail,
                "the reused encoder must write new packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            assert_eq!(
                mux.trailer_at,
                Some(mux.timestamps.len()),
                "every tail/new packet precedes the trailer"
            );
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d95_non_flush_encoder_is_not_eos_and_remains_usable() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            assert!(
                !resources.video_encoder.advertises_encoder_flush(),
                "mpeg4 must not advertise AV_CODEC_CAP_ENCODER_FLUSH"
            );
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;

            for index in 0..4i64 {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, index)
                    .expect("video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("mpeg4 accepts frames");
                drain_encoded(
                    &mut resources.video_encoder,
                    &mut mux,
                    PacketTimestamps::video(),
                )
                .expect("video packet writes");
            }
            let before = mux.timestamps.len();

            let pipeline = &mut resources.pipeline;
            finish_graceful_tail_if_ok(
                &Ok(()),
                &mut DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: Some(&mut pipeline.pending_encode),
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                None,
                0,
            )
            .expect("the graceful stop skips the non-flush video tail");
            let video_after_tail = mux
                .timestamps
                .iter()
                .skip(before)
                .filter(|(stream, _, _)| *stream == StreamKind::Video)
                .count();
            assert_eq!(
                video_after_tail, 0,
                "a non-flush encoder must not receive EOS and emit a video tail"
            );

            let _rebaser =
                begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("run start tolerates the reused encoder");
            let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, 1_000)
                .expect("new video frame allocates");
            resources
                .video_encoder
                .send_frame(Some(&frame))
                .expect("mpeg4 is still usable after the graceful stop");
            drain_encoded(
                &mut resources.video_encoder,
                &mut mux,
                PacketTimestamps::video(),
            )
            .expect("mpeg4 still encodes after the graceful stop");
            assert!(
                mux.timestamps.iter().skip(before).any(|(stream, _, _)| *stream == StreamKind::Video),
                "the next run must write video again"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d95_restartable_error_does_not_attempt_the_tail_drain() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            encode_audio_frames(
                &mut resources.audio_encoder,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                4,
            );
            let before = mux.timestamps.len();
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let error: Result<(), TaskError> =
                Err(restartable(RestartableError::EncodeDied("boom".to_owned())));

            let pipeline = &mut resources.pipeline;
            finish_graceful_tail_if_ok(
                &error,
                &mut DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: Some(&mut pipeline.pending_encode),
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                None,
                0,
            )
            .expect("the restartable path skips the tail drain");
            assert_eq!(
                mux.timestamps.len(),
                before,
                "a restartable error must not write a tail"
            );

            let _rebaser =
                begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            ).expect("run start tolerates an un-drained encoder");
            let tail_pts = audio_packet_clock.next_out();
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, tail_pts)
                .expect("new audio frame allocates");
            resources
                .audio_encoder
                .send_frame(Some(&frame))
                .expect("the encoder was never EOF'd");
            drain_encoded(
                &mut resources.audio_encoder,
                &mut mux,
                PacketTimestamps::audio(
                    &mut audio_packet_clock,
                    tail_pts,
                    AUDIO_TAIL_FRAME_SAMPLES,
                ),
            )
            .expect("audio still encodes after the restartable path");

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        fn run_audio_packet<S: RtmpSession>(
            resources: &mut PipelineResources,
            mux: &mut S,
            rebaser: &mut OutputRebaser,
            audio_packet_clock: &mut AudioPacketClock,
            audio_samples: &mut i64,
            tracker: &mut DecodeErrorTracker,
            timer: &mut MediaTimerRun,
            packet: &Packet,
            timing: PacketTiming,
        ) -> Result<(), TaskError> {
            let mut sink_tb = resources.source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut force_idr = true;
            let mut last_video_output = 0i64;
            let mut pacer = IdentityPacer;
            let cancelled = AtomicBool::new(false);
            let mut audio_liveness = AudioLivenessTracker::new();
            let mut audio_presence = AudioPresence::Present;
            let mut audio_stall_recoveries = MAX_AUDIO_STALL_RECOVERIES;
            let mut generation = 1u64;
            let mut packet_spans = Vec::new();
            let mut run = MediaRun {
                resources,
                mux,
                video_tracker: &mut video_tracker,
                audio_tracker: tracker,
                audio_liveness: &mut audio_liveness,
                audio_presence: &mut audio_presence,
                audio_stall_recoveries: &mut audio_stall_recoveries,
                generation: &mut generation,
                rebaser,
                video_sink_tb: &mut sink_tb,
                force_idr: &mut force_idr,
                audio_packet_clock,
                audio_samples,
                last_video_output: &mut last_video_output,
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
            let mut sink_tb = resources.pipeline.source.video_filter.sink_time_base();
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);
            let mut pacer = IdentityPacer;
            let mut packet_spans = Vec::new();
            let mut run = MediaRun {
                resources: &mut resources.pipeline,
                mux,
                video_tracker: &mut state.video_tracker,
                audio_tracker: &mut state.audio_tracker,
                audio_liveness: &mut state.audio_liveness,
                audio_presence: &mut state.audio_presence,
                audio_stall_recoveries: &mut state.audio_stall_recoveries,
                generation: &mut state.generation,
                rebaser: &mut state.rebaser,
                video_sink_tb: &mut sink_tb,
                force_idr: &mut state.force_idr,
                audio_packet_clock: &mut state.audio_clock,
                audio_samples: &mut state.audio_samples,
                last_video_output: &mut state.last_video_output,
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

        #[test]
        fn audio_liveness_fires_once_when_media_advances_without_audio() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut mux = AudioRecordingMux::default();
            let mut state = PumpState::new();

            for media_us in [
                0,
                1_000_000,
                LIVENESS_WINDOW - 1,
                LIVENESS_WINDOW + 1,
                3_000_000,
                4_000_000,
            ] {
                drive_item(
                    &mut resources,
                    &mut mux,
                    &mut state,
                    &advancing_media_item(media_us),
                )
                .expect("a video-only media item dispatches");
            }

            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                1,
                "the stall must fire exactly once per episode, not per packet"
            );
            assert!(
                mux.audio.is_empty(),
                "no audio frame was produced, so nothing may be written"
            );
        }

        #[test]
        fn audio_liveness_ignores_an_unstamped_packet_without_rewinding() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut mux = AudioRecordingMux::default();
            let mut state = PumpState::new();

            state.audio_liveness.note_frame(4_000_000);
            drive_item(&mut resources, &mut mux, &mut state, &unstamped_media_item())
                .expect("an unselected packet dispatches");
            drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(5_000_000),
            )
            .expect("media keeps advancing");

            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                0,
                "an unstamped packet must not rewind the liveness high-water mark"
            );
        }

        #[test]
        fn audio_liveness_does_not_false_positive_on_continuous_audio() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut mux = AudioRecordingMux::default();
            let mut state = PumpState::new();
            let mut last_media_us = 0i64;

            let (selection, video_tb, audio_tb) = {
                let offline = resources.offline.as_ref().expect("offline demux");
                let selection =
                    select_streams(&offline.stream_descriptors()).expect("strict selection");
                let video_tb = offline
                    .stream_info(selection.video)
                    .expect("video stream info")
                    .time_base;
                let audio_tb = offline
                    .stream_info(selection.audio)
                    .expect("audio stream info")
                    .time_base;
                (selection, video_tb, audio_tb)
            };
            assert!(selection.video != selection.audio);

            while last_media_us <= LIVENESS_WINDOW + 500_000 {
                let item =
                    match next_tagged(resources.offline.as_mut().expect("offline demux"))
                        .expect("offline demux reads")
                    {
                        Some(item) => item,
                        None => break,
                    };
                let expected_tb = match item.kind {
                    PacketKind::Video => video_tb,
                    PacketKind::Audio => audio_tb,
                    PacketKind::Other => continue,
                };
                assert_eq!(
                    item.packet.time_base(),
                    expected_tb,
                    "a demuxed packet must carry its selected stream's time base"
                );
                assert!(
                    expected_tb.num > 0 && expected_tb.den > 0,
                    "a selected stream must advertise a real time base"
                );
                if item.kind != PacketKind::Audio {
                    continue;
                }
                last_media_us = packet_media_time_us(&item.packet);
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("continuous audio dispatches");
            }

            assert!(
                last_media_us > LIVENESS_WINDOW,
                "the run must span more than one liveness window (last={last_media_us}, written={})",
                mux.audio.len()
            );
            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                0,
                "produced audio frames must never look stalled"
            );
            assert!(!mux.audio.is_empty(), "audio must actually be written");
            assert_eq!(
                resources.pipeline.metrics.pipeline_discontinuities(),
                0,
                "continuous audio must not trigger a recovery epoch reset"
            );
            assert_eq!(
                state.generation, 1,
                "no recovery may bump the generation on a healthy stream"
            );
        }

        #[test]
        fn audio_liveness_reset_at_epoch_prevents_an_inherited_stall() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut tracker = AudioLivenessTracker::new();
            tracker.note_frame(0);
            assert_eq!(tracker.observe_media(1_000_000), Liveness::Alive);

            let mut sink_tb = resources.pipeline.source.video_filter.sink_time_base();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut rebaser = OutputRebaser::new();
            let mut audio_presence = AudioPresence::Absent;
            begin_source_epoch(
                &mut resources.pipeline,
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Absent,
                },
                &mut tracker,
                &mut audio_presence,
            );
            assert_eq!(
                audio_presence,
                AudioPresence::Present,
                "a fresh source epoch assumes real audio resumes"
            );

            let new_epoch_media = 1_000_000 + LIVENESS_WINDOW + 1;
            assert_eq!(
                tracker.observe_media(new_epoch_media),
                Liveness::Alive,
                "a fresh epoch must not inherit the previous high-water mark"
            );
        }

        #[test]
        fn phase4b_recovers_once_then_resumes_audio() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut mux = AudioRecordingMux::default();
            let mut state = PumpState::new();
            let discontinuities = resources.pipeline.metrics.pipeline_discontinuities();

            drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(0),
            )
            .expect("a healthy media item dispatches");
            assert_eq!(state.generation, 1);
            state.force_idr = false;
            drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(STALL_STEP),
            )
            .expect("a detected stall recovers in-run, not as an error");

            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                1,
                "the stall is reported once"
            );
            assert_eq!(
                resources.pipeline.metrics.pipeline_discontinuities(),
                discontinuities + 1,
                "recovery is exactly one source-epoch discontinuity"
            );
            assert_eq!(state.generation, 2, "recovery bumps the generation once");
            assert_eq!(state.audio_samples, 0, "the new epoch restarts audio PTS");
            assert!(state.force_idr, "the new epoch forces an IDR");
            assert_eq!(
                state.audio_stall_recoveries,
                MAX_AUDIO_STALL_RECOVERIES - 1,
                "one attempt is spent"
            );
            assert_eq!(
                mux.trailers, 0,
                "in-run recovery must not write a mux trailer"
            );

            let mut last_audio_media = 0i64;
            let mut fed = 0usize;
            while mux.audio.is_empty() && fed < 240 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                if item.kind != PacketKind::Audio {
                    continue;
                }
                last_audio_media = packet_media_time_us(&item.packet);
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("audio resumes after recovery");
                fed += 1;
            }
            assert!(
                !mux.audio.is_empty(),
                "audio must decode and write after the recovery reset"
            );
            assert_eq!(
                state.audio_stall_recoveries, MAX_AUDIO_STALL_RECOVERIES,
                "a produced audio frame refreshes the budget"
            );

            drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(last_audio_media + STALL_STEP),
            )
            .expect("an independent stall recovers with the refreshed budget");
            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                2,
                "the independent stall is a new episode"
            );
            assert_eq!(state.generation, 3);
            assert_eq!(
                state.audio_stall_recoveries,
                MAX_AUDIO_STALL_RECOVERIES - 1,
                "the refreshed budget was spent once"
            );
        }

        #[test]
        fn phase4b_persistent_stall_exhausts_budget_then_decode_died() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut mux = AudioRecordingMux::default();
            let mut state = PumpState::new();
            let discontinuities = resources.pipeline.metrics.pipeline_discontinuities();

            let mut media = 0i64;
            drive_item(&mut resources, &mut mux, &mut state, &advancing_media_item(media))
                .expect("baseline seeds");
            for recovery in 1..=MAX_AUDIO_STALL_RECOVERIES {
                media += STALL_STEP;
                drive_item(&mut resources, &mut mux, &mut state, &advancing_media_item(media))
                    .expect("stall within budget recovers");
                assert_eq!(state.generation, 1 + u64::from(recovery));
                media += STALL_STEP;
                drive_item(
                    &mut resources,
                    &mut mux,
                    &mut state,
                    &advancing_media_item(media),
                )
                .expect("a fresh baseline after recovery is alive");
            }

            media += STALL_STEP;
            let error = drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(media),
            )
            .expect_err("an unrecovered persistent stall must escalate");
            assert!(
                matches!(
                    error,
                    TaskError::Restartable(RestartableError::DecodeDied(_))
                ),
                "escalation must be a restartable DecodeDied, got {error:?}"
            );
            assert_eq!(state.audio_stall_recoveries, 0);
            assert_eq!(
                state.generation,
                1 + u64::from(MAX_AUDIO_STALL_RECOVERIES),
                "only successful recoveries bump the generation"
            );
            assert_eq!(
                resources.pipeline.metrics.pipeline_discontinuities(),
                discontinuities + u64::from(MAX_AUDIO_STALL_RECOVERIES)
            );
            assert_eq!(
                resources.pipeline.metrics.audio_liveness_stalls(),
                u64::from(MAX_AUDIO_STALL_RECOVERIES) + 1,
                "each detection is reported, including the escalating one"
            );
        }

        #[test]
        fn phase4b_video_continues_across_the_recovery_epoch() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut state = PumpState::new();
            let discontinuities = resources.pipeline.metrics.pipeline_discontinuities();

            let video_written = |mux: &RecordingMux| {
                mux.timestamps
                    .iter()
                    .filter(|(stream, _, _)| *stream == StreamKind::Video)
                    .count()
            };

            let mut last_media = 0i64;
            while video_written(&mux) < 2 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                last_media = packet_media_time_us(&item.packet);
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("the initial video/audio flow dispatches");
            }
            assert!(video_written(&mux) >= 2, "video must flow before recovery");

            drive_item(
                &mut resources,
                &mut mux,
                &mut state,
                &advancing_media_item(last_media + STALL_STEP),
            )
            .expect("the stall recovers in-run");
            assert_eq!(
                resources.pipeline.metrics.pipeline_discontinuities(),
                discontinuities + 1,
                "the recovery discontinuity is observable"
            );
            let video_before = video_written(&mux);

            let mut fed = 0usize;
            while video_written(&mux) == video_before && fed < 400 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                if item.kind != PacketKind::Video {
                    continue;
                }
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("video keeps dispatching across the reset");
                fed += 1;
            }
            assert!(
                video_written(&mux) > video_before,
                "video must resume after the epoch reset (fed {fed} packets)"
            );

            mux.write_trailer().expect("test trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d127_corrupt_aac_packet_mid_stream_keeps_audio_output() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut tracker = DecodeErrorTracker::new();
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);

            let mut audio_items = Vec::new();
            while audio_items.len() < 8 {
                match next_tagged(resources.offline.as_mut().expect("offline demux")).expect("offline demux reads") {
                    Some(item) if item.kind == PacketKind::Audio => audio_items.push(item),
                    Some(_) => continue,
                    None => break,
                }
            }
            assert!(
                audio_items.len() >= 5,
                "the offline fixture must expose enough AAC packets"
            );

            for item in &audio_items[..3] {
                run_audio_packet(
                    &mut resources.pipeline,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    &mut timer,
                    &item.packet,
                    item.timing,
                )
                .expect("healthy AAC decodes");
            }
            let before = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();

            let packet = &audio_items[3].packet;
            let corrupt = Packet::new_with_payload(64, packet.pts(), packet.dts(), false)
                .expect("corrupt AAC packet allocates");
            run_audio_packet(
                &mut resources.pipeline,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                &mut tracker,
                &mut timer,
                &corrupt,
                audio_items[3].timing,
            )
            .expect("a recoverable AAC fault must not abort egress");
            assert!(
                tracker.errors() >= 1,
                "the corrupt AAC packet must be counted as a recoverable decode error"
            );

            for item in &audio_items[3..] {
                run_audio_packet(
                    &mut resources.pipeline,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    &mut timer,
                    &item.packet,
                    item.timing,
                )
                .expect("audio continues after a corrupt packet");
            }
            let after = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();
            assert!(
                after > before,
                "audio output must continue after a corrupt AAC packet: {before} -> {after}"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn process_audio_drops_frames_at_or_after_the_boundary() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut tracker = DecodeErrorTracker::new();
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);

            let mut audio_items = Vec::new();
            while audio_items.len() < 16 {
                match next_tagged(resources.offline.as_mut().expect("offline demux")).expect("offline demux reads") {
                    Some(item) if item.kind == PacketKind::Audio => audio_items.push(item),
                    Some(_) => continue,
                    None => break,
                }
            }
            assert!(
                audio_items.len() >= 4,
                "the offline fixture must expose enough AAC packets"
            );

            let audio_written = |mux: &RecordingMux| {
                mux.timestamps
                    .iter()
                    .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                    .count()
            };

            let mut fed = 0usize;
            while fed < audio_items.len() {
                run_audio_packet(
                    &mut resources.pipeline,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    &mut timer,
                    &audio_items[fed].packet,
                    audio_items[fed].timing,
                )
                .expect("healthy AAC decodes");
                fed += 1;
                if audio_written(&mux) > 0 && fed < audio_items.len() {
                    break;
                }
            }
            let before = audio_written(&mux);
            assert!(before > 0, "audio must be written before the boundary");

            let boundary = rebaser.next_audio_out();
            timer.phase = super::super::timer::RunPhase::Finishing {
                mode: super::super::timer::FinishMode::Exact(boundary),
                boundary_seen: false,
            };
            for item in &audio_items[fed..] {
                run_audio_packet(
                    &mut resources.pipeline,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    &mut timer,
                    &item.packet,
                    item.timing,
                )
                .expect("a boundary cut is not an error");
            }
            assert_eq!(
                audio_written(&mux),
                before,
                "audio at/after the exact boundary must not be written"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d131_interleaved_video_and_audio_faults_do_not_share_a_restart_window() {
            fn corrupt_packet(kind: PacketKind, pts_90k: i64) -> DemuxedPacket {
                let mut packet = Packet::new_with_payload(
                    64,
                    pts_90k,
                    pts_90k,
                    kind == PacketKind::Video,
                )
                .expect("corrupt packet allocates");
                packet.set_time_base(AVRational { num: 1, den: 90_000 });
                DemuxedPacket::new(kind, packet)
            }

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let (mut pacing, _clock, _calls, _slept) = fake_pacing_controller();
            pacing.reset();
            let mut rebaser = OutputRebaser::new();
            let mut audio_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut audio_liveness = AudioLivenessTracker::new();
            let mut audio_presence = AudioPresence::Present;
            let mut audio_stall_recoveries = MAX_AUDIO_STALL_RECOVERIES;
            let mut generation = 1u64;
            let cancelled = AtomicBool::new(false);
            let mut last_video_output = 0i64;
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);

            let mut dispatch = |item: &DemuxedPacket,
                                video_tracker: &mut DecodeErrorTracker,
                                audio_tracker: &mut DecodeErrorTracker,
                                audio_liveness: &mut AudioLivenessTracker,
                                resources: &mut PipelineResources,
                                mux: &mut RecordingMux| {
                let mut sink_tb = resources.source.video_filter.sink_time_base();
                let mut packet_spans = Vec::new();
                let mut run = MediaRun {
                    resources,
                    mux,
                    video_tracker,
                    audio_tracker,
                    audio_liveness,
                    audio_presence: &mut audio_presence,
                    audio_stall_recoveries: &mut audio_stall_recoveries,
                    generation: &mut generation,
                    rebaser: &mut rebaser,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    audio_packet_clock: &mut audio_clock,
                    audio_samples: &mut audio_samples,
                    last_video_output: &mut last_video_output,
                    pacer: &mut pacing,
                    cancelled: &cancelled,
                    timer: &mut timer,
                    packet_spans: &mut packet_spans,
                };
                run.process_item(item)
            };

            dispatch(
                &corrupt_packet(PacketKind::Video, 0),
                &mut video_tracker,
                &mut audio_tracker,
                &mut audio_liveness,
                &mut resources.pipeline,
                &mut mux,
            )
            .expect("a single video fault continues");
            assert!(
                video_tracker.errors() >= 1,
                "the corrupt video packet must be counted"
            );

            dispatch(
                &corrupt_packet(PacketKind::Audio, 135_000),
                &mut video_tracker,
                &mut audio_tracker,
                &mut audio_liveness,
                &mut resources.pipeline,
                &mut mux,
            )
            .expect("a single audio fault continues");

            audio_liveness.note_frame(2_500_000);
            dispatch(
                &corrupt_packet(PacketKind::Video, 234_000),
                &mut video_tracker,
                &mut audio_tracker,
                &mut audio_liveness,
                &mut resources.pipeline,
                &mut mux,
            )
            .expect("isolated cross-stream faults must not trigger DecodeDied");
            assert_eq!(
                video_tracker.errors(),
                1,
                "the isolated video fault must start a fresh window"
            );
            assert_eq!(
                audio_tracker.errors(),
                1,
                "the audio window must be untouched by video faults"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn d127_tracker_restarts_only_after_the_sustained_window() {
            let mut tracker = DecodeErrorTracker::new();
            tolerate_audio_decode_error(&mut tracker, 0, "test", "one")
                .expect("a single recoverable audio fault continues");
            assert_eq!(tracker.errors(), 1);
            tolerate_audio_decode_error(&mut tracker, 1_500_000, "test", "two")
                .expect("a second fault inside the window continues");
            let sustained = tolerate_audio_decode_error(&mut tracker, 3_000_000, "test", "three");
            assert!(
                sustained.is_err(),
                "errors sustained past the window must return DecodeDied"
            );
        }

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
            rebaser: OutputRebaser,
            clock: AudioPacketClock,
            samples: i64,
            tracker: DecodeErrorTracker,
            video_tracker: DecodeErrorTracker,
            audio_liveness: AudioLivenessTracker,
            audio_presence: AudioPresence,
            audio_stall_recoveries: u32,
            force_idr: bool,
            last_video_output: i64,
            cancelled: AtomicBool,
            pacer: IdentityPacer,
            timer: MediaTimerRun,
            generation: u64,
        }

        impl AudioProbe {
            fn new() -> Self {
                Self {
                    mux: AudioRecordingMux::default(),
                    rebaser: OutputRebaser::new(),
                    clock: AudioPacketClock::new(),
                    samples: 0,
                    tracker: DecodeErrorTracker::new(),
                    video_tracker: DecodeErrorTracker::new(),
                    audio_liveness: AudioLivenessTracker::new(),
                    audio_presence: AudioPresence::Present,
                    audio_stall_recoveries: MAX_AUDIO_STALL_RECOVERIES,
                    force_idr: true,
                    last_video_output: 0,
                    cancelled: AtomicBool::new(false),
                    pacer: IdentityPacer,
                    timer: MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND),
                    generation: 1,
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
                let mut sink_tb = resources.source.video_filter.sink_time_base();
                let mut packet_spans = Vec::new();
                let mut run = MediaRun {
                    resources,
                    mux: &mut self.mux,
                    video_tracker: &mut self.video_tracker,
                    audio_tracker: &mut self.tracker,
                    audio_liveness: &mut self.audio_liveness,
                    audio_presence: &mut self.audio_presence,
                    audio_stall_recoveries: &mut self.audio_stall_recoveries,
                    generation: &mut self.generation,
                    rebaser: &mut self.rebaser,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut self.force_idr,
                    audio_packet_clock: &mut self.clock,
                    audio_samples: &mut self.samples,
                    last_video_output: &mut self.last_video_output,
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
                let mut sink_tb = resources.source.video_filter.sink_time_base();
                let mut packet_spans = Vec::new();
                let mut run = MediaRun {
                    resources,
                    mux: &mut self.mux,
                    video_tracker: &mut self.video_tracker,
                    audio_tracker: &mut self.tracker,
                    audio_liveness: &mut self.audio_liveness,
                    audio_presence: &mut self.audio_presence,
                    audio_stall_recoveries: &mut self.audio_stall_recoveries,
                    generation: &mut self.generation,
                    rebaser: &mut self.rebaser,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut self.force_idr,
                    audio_packet_clock: &mut self.clock,
                    audio_samples: &mut self.samples,
                    last_video_output: &mut self.last_video_output,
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

        #[test]
        fn audio_zero_frame_packet_is_ok_and_silent() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            resources
                .source
                .audio_decoder
                .inject_send_result(Ok(()));
            resources
                .source
                .audio_decoder
                .inject_receive_result(Ok(None));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("a zero-frame packet is not an error");

            assert!(probe.mux.audio.is_empty(), "no audio packet is written");
            assert_eq!(probe.tracker.errors(), 0, "no decode error is counted");
            assert_eq!(audio_drop_count(&resources.pipeline, "decode"), 0);
            assert_eq!(audio_drop_count(&resources.pipeline, "filter"), 0);
            assert!(
                traces.try_iter().next().is_none(),
                "a zero-frame packet must not emit a trace"
            );
        }

        #[test]
        fn audio_receive_eagain_stops_without_drop_metric() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            let mut probe = AudioProbe::new();

            let outcomes = [
                Ok(None),
                Err(AvError::new(AVERROR_EAGAIN, "avcodec_receive_frame")),
                Err(AvError::new(AVERROR_EOF, "avcodec_receive_frame")),
            ];
            for outcome in outcomes {
                resources.source.audio_decoder.inject_send_result(Ok(()));
                resources.source.audio_decoder.inject_receive_result(outcome);
                probe
                    .process(&mut resources.pipeline, &packet)
                    .expect("EAGAIN/EOF is not an error");
            }

            assert!(probe.mux.audio.is_empty(), "nothing is written");
            assert_eq!(
                audio_drop_count(&resources.pipeline, "decode"),
                0,
                "EAGAIN/EOF must not be counted as a dropped frame"
            );
            assert_eq!(probe.tracker.errors(), 0);
        }

        #[test]
        fn audio_tolerated_receive_error_stops_after_one_drop() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            resources
                .source
                .audio_decoder
                .inject_send_result(Ok(()));
            resources.source.audio_decoder.inject_receive_result(Err(
                AvError::new(
                    strimserver_v2::ffi::av::AVERROR_INVALIDDATA,
                    "avcodec_receive_frame",
                ),
            ));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("one recoverable receive error is tolerated");

            assert!(probe.mux.audio.is_empty(), "no frame reaches the mux");
            assert_eq!(
                audio_drop_count(&resources.pipeline, "decode"),
                1,
                "exactly one decode drop is counted"
            );
            assert_eq!(probe.tracker.errors(), 1);
        }

        #[test]
        fn audio_error_window_escalates_to_decode_died() {
            use strimserver_v2::media::decode::DECODE_ERROR_WINDOW_US;

            let mut tracker = DecodeErrorTracker::new();
            tolerate_audio_decode_error(&mut tracker, 0, "receive_frame", "one")
                .expect("the first fault is tolerated");
            tolerate_audio_decode_error(
                &mut tracker,
                DECODE_ERROR_WINDOW_US / 2,
                "receive_frame",
                "two",
            )
            .expect("a fault inside the window is tolerated");
            let outcome = tolerate_audio_decode_error(
                &mut tracker,
                DECODE_ERROR_WINDOW_US + 1,
                "receive_frame",
                "three",
            );

            match outcome {
                Err(TaskError::Restartable(RestartableError::DecodeDied(message))) => {
                    assert!(
                        message.contains("error window exceeded"),
                        "unexpected DecodeDied message: {message}"
                    );
                }
                other => panic!("expected Restartable(DecodeDied), got {other:?}"),
            }
        }

        #[test]
        fn audio_packet_traces_written_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;

            let mut probe = AudioProbe::new();
            for index in 0..8i64 {
                let frame = injected_audio_frame(index * 1_024);
                let decoder = &mut resources.source.audio_decoder;
                decoder.inject_send_result(Ok(()));
                decoder.inject_receive_result(Ok(Some(frame)));
                decoder.inject_receive_result(Ok(None));
                let packet =
                    Packet::new_with_payload(16, index, index, false).expect("packet allocates");
                probe
                    .process(&mut resources.pipeline, &packet)
                    .expect("a decodable audio packet succeeds");
            }

            let written_pts: Vec<i64> = probe.mux.audio.iter().map(|(_, pts)| *pts).collect();
            assert!(
                !written_pts.is_empty(),
                "the encoder must have produced at least one audio packet"
            );
            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(
                emitted.len(),
                written_pts.len(),
                "each written audio packet must yield exactly one trace"
            );
            let mut traced_pts: Vec<i64> = emitted.iter().map(|trace| trace.pts_us).collect();
            traced_pts.sort_unstable();
            let mut expected_pts = written_pts.clone();
            expected_pts.sort_unstable();
            assert_eq!(
                traced_pts, expected_pts,
                "traces must be keyed by the written packet PTS, one each"
            );
            for trace in &emitted {
                assert_eq!(trace.media, MEDIA_AUDIO);
                assert!(trace.stages[STAGE_ENCODE].present > 0);
                assert!(trace.stages[STAGE_MUX].present > 0);
            }
        }

        #[test]
        fn audio_filter_push_error_stops_packet() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let decoder = &mut resources.source.audio_decoder;
            decoder.inject_send_result(Ok(()));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(0))));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(1_024))));
            decoder.inject_receive_result(Ok(None));
            resources.source.audio_filter.inject_next_push_error(AvError::new(
                strimserver_v2::ffi::av::AVERROR_INVALIDDATA,
                "av_buffersrc_add_frame_flags",
            ));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("a tolerated push error keeps the run alive");

            assert!(probe.mux.audio.is_empty(), "no frame is written");
            assert_eq!(
                audio_drop_count(&resources.pipeline, "filter"),
                1,
                "the push failure counts one filter drop"
            );
            assert_eq!(audio_drop_count(&resources.pipeline, "decode"), 0);
            assert_eq!(probe.tracker.errors(), 1);
            assert_eq!(
                probe.tracker.successes(),
                1,
                "record_success runs before push_frame (characterized ordering)"
            );
        }

        #[test]
        fn audio_filter_pull_error_continues_to_next_frame() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let decoder = &mut resources.source.audio_decoder;
            decoder.inject_send_result(Ok(()));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(0))));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(1_024))));
            decoder.inject_receive_result(Ok(None));
            resources.source.audio_filter.inject_next_pull_error(AvError::new(
                strimserver_v2::ffi::av::AVERROR_INVALIDDATA,
                "av_buffersink_get_frame",
            ));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("a tolerated pull error keeps the run alive");

            assert_eq!(
                audio_drop_count(&resources.pipeline, "filter"),
                1,
                "the pull failure counts one filter drop"
            );
            assert!(
                !probe.mux.audio.is_empty(),
                "processing must continue to the next decoded frame and write it"
            );
            assert_eq!(probe.tracker.errors(), 1);
        }

        #[test]
        fn audio_send_error_tolerated_and_traced() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let decoder = &mut resources.source.audio_decoder;
            decoder.inject_send_result(Err(AvError::new(
                strimserver_v2::ffi::av::AVERROR_INVALIDDATA,
                "avcodec_send_packet",
            )));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(0))));
            decoder.inject_receive_result(Ok(None));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("one recoverable send error is tolerated");

            assert_eq!(
                audio_drop_count(&resources.pipeline, "decode"),
                1,
                "the failed send counts exactly one decode drop"
            );
            assert_eq!(probe.tracker.errors(), 1);
            assert!(
                !probe.mux.audio.is_empty(),
                "the receive loop must still run and emit the decoded frame"
            );

            let emitted: Vec<_> = traces.try_iter().collect();
            let failed: Vec<_> = emitted
                .iter()
                .filter(|trace| trace.dropped != 0)
                .collect();
            assert_eq!(failed.len(), 1, "the failed send emits exactly one failed trace");
            let failed = failed[0];
            assert_eq!(failed.media, MEDIA_AUDIO);
            assert_eq!(failed.dropped, 1, "the trace must be marked dropped");
            assert_eq!(failed.drop_stage, STAGE_DECODE as u8);
            assert_eq!(failed.drop_reason, DROP_DECODE_ERROR);
            assert!(
                failed.stages[STAGE_DECODE].present > 0,
                "the failed trace must carry the decode span"
            );
        }

        #[test]
        fn audio_send_eagain_is_silent() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let decoder = &mut resources.source.audio_decoder;
            decoder.inject_send_result(Err(AvError::new(
                AVERROR_EAGAIN,
                "avcodec_send_packet",
            )));
            decoder.inject_receive_result(Ok(None));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process(&mut resources.pipeline, &packet)
                .expect("EAGAIN is not an error");

            assert_eq!(
                audio_drop_count(&resources.pipeline, "decode"),
                0,
                "EAGAIN must not be counted as a dropped frame"
            );
            assert_eq!(probe.tracker.errors(), 0);
            assert!(probe.mux.audio.is_empty(), "no frame reaches the mux");
            assert!(
                traces.try_iter().next().is_none(),
                "EAGAIN must not emit a failed trace"
            );
        }

        #[test]
        fn audio_boundary_stops_call_and_freezes_samples() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let decoder = &mut resources.source.audio_decoder;
            decoder.inject_send_result(Ok(()));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(0))));
            decoder.inject_receive_result(Ok(Some(injected_audio_frame(1_024))));
            decoder.inject_receive_result(Ok(None));

            let mut probe = AudioProbe::new();
            let packet = Packet::new_with_payload(16, 0, 0, false).expect("packet allocates");
            probe
                .process_with_boundary(&mut resources.pipeline, &packet, Some(0))
                .expect("a boundary cut is not an error");

            assert_eq!(
                probe.samples, 1_024,
                "the boundary frame advances the sample clock exactly once; \
                 the queued second frame must never be processed"
            );
            assert_eq!(
                probe.tracker.successes(),
                1,
                "the whole call stops at the boundary, so the second decoded \
                 frame is never pulled"
            );
            assert!(
                probe.mux.audio.is_empty(),
                "no frame at/after the cut is written"
            );
            assert!(
                traces.try_iter().next().is_none(),
                "no trace is emitted for a frame that never reaches the encoder"
            );
        }

        #[test]
        fn d129_restart_after_live_death_restores_offline_source_and_emits_frames() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let offline_info = {
                let offline = resources.offline.as_ref().expect("offline demux");
                let selection = select_streams(&offline.stream_descriptors())
                    .expect("the offline clip passes the strict selector");
                offline
                    .stream_info(selection.video)
                    .expect("the offline clip has video")
            };

            resources.source =
                SourcePipeline::software_test(36).expect("stale live-shaped pipeline builds");
            assert_ne!(
                resources.source.video_params.width, offline_info.width,
                "the stale software pipeline has the wrong geometry"
            );

            let _rebaser = begin_media_run(
                &mut resources.pipeline,
                resources.offline.as_mut().expect("offline demux"),
            )
            .expect("restart restores the offline source pipeline");
            assert_eq!(
                resources.source.video_params.width, offline_info.width,
                "the restored pipeline must match the offline clip geometry"
            );

            let mut emitted = false;
            let mut read = 0usize;
            while !emitted && read < 30 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux")).expect("offline demux reads") {
                    Some(item) => item,
                    None => break,
                };
                read += 1;
                if item.kind != PacketKind::Video {
                    continue;
                }
                resources
                    .source
                    .video_decoder
                    .send_packet(&item.packet)
                    .expect("the restored offline decoder accepts the clip");
                loop {
                    match resources.source.video_decoder.receive_frame() {
                        Ok(Some(mut frame)) => {
                            resources
                                .source
                                .video_filter
                                .push_frame(&mut frame)
                                .expect("the restored filter accepts the decoded frame");
                            loop {
                                match resources.source.video_filter.pull_frame() {
                                    Ok(Some(_)) => {
                                        emitted = true;
                                        break;
                                    }
                                    Ok(None) => break,
                                    Err(error) => panic!(
                                        "restored filter pull failed: {}",
                                        error.description()
                                    ),
                                }
                            }
                            if emitted {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => panic!(
                            "restored offline decoder failed: {}",
                            error.description()
                        ),
                    }
                }
            }
            assert!(
                emitted,
                "a restarted run must emit frames from the restored offline source"
            );
        }

        #[test]
        fn d02_panic_restores_startup_resources_then_restart_can_take_them() {
            let (video_encoder, _audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let resources = Arc::new(Mutex::new(Some(software_startup_resources(
                video_encoder,
            ))));

            let result = run_with_media_task_resources(&resources, |_owned| -> Result<(), TaskError> {
                panic!("synthetic media-task panic");
            });
            let error = result.expect_err("the panic must become a task error");
            assert!(
                matches!(
                    &error,
                    TaskError::Restartable(RestartableError::Join(message))
                        if message.contains("media task panicked")
                ),
                "panic must stay restartable, got {error:?}"
            );
            let available = resources
                .lock()
                .expect("resources lock")
                .is_some();
            assert!(
                available,
                "panic dropped MediaTaskResources; the next start would operation_error"
            );
            let taken = resources.lock().expect("resources lock").take();
            assert!(
                taken.is_some(),
                "a restart must be able to take the restored resources"
            );
        }

        #[test]
        fn d128_decoder_config_flags_reach_the_decoder_context() {
            use strimserver_v2::ffi::av::{
                AV_CODEC_FLAG_LOW_DELAY, AV_CODEC_FLAG_OUTPUT_CORRUPT, AV_CODEC_FLAG2_SHOW_ALL,
                AV_EF_IGNORE_ERR,
            };

            let config = DecoderConfig::production();
            let mut decoder = Decoder::new("aac").expect("the AAC decoder descriptor resolves");
            decoder
                .apply_config(&config)
                .expect("the decoder policy applies before open");

            assert_eq!(
                decoder.flags() & (AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT),
                AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT,
                "LOW_DELAY and OUTPUT_CORRUPT must reach AVCodecContext.flags"
            );
            assert_eq!(
                decoder.flags2() & AV_CODEC_FLAG2_SHOW_ALL,
                AV_CODEC_FLAG2_SHOW_ALL,
                "SHOW_ALL must reach AVCodecContext.flags2"
            );
            assert_eq!(
                decoder.err_recognition() & AV_EF_IGNORE_ERR,
                AV_EF_IGNORE_ERR,
                "AV_EF_IGNORE_ERR must reach AVCodecContext.err_recognition"
            );

            let resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let video_flags = resources.source.video_decoder.flags();
            assert_eq!(
                video_flags & (AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT),
                AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT,
                "the pipeline's video decoder must be opened with the tolerant flags"
            );
            assert_eq!(
                resources.source.video_decoder.flags2() & AV_CODEC_FLAG2_SHOW_ALL,
                AV_CODEC_FLAG2_SHOW_ALL,
                "the pipeline's video decoder must be opened with SHOW_ALL"
            );
            let audio_decoder = &resources.source.audio_decoder;
            assert_eq!(
                audio_decoder.err_recognition() & AV_EF_IGNORE_ERR,
                AV_EF_IGNORE_ERR,
                "the pipeline's AAC decoder must be opened with ignore-errors"
            );
        }

        #[test]
        fn d128_generic_open_applies_transcode_fflags() {
            use strimserver_v2::ffi::av::{
                AVFMT_FLAG_DISCARD_CORRUPT, AVFMT_FLAG_GENPTS, AVFMT_FLAG_NOBUFFER,
            };

            let path = offline_clip_path();
            let demux = open_offline_demux(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let flags = demux.input_flags();
            assert_ne!(flags & AVFMT_FLAG_NOBUFFER, 0, "nobuffer missing: {flags:#x}");
            assert_ne!(
                flags & AVFMT_FLAG_DISCARD_CORRUPT,
                0,
                "discardcorrupt missing: {flags:#x}"
            );
            assert_ne!(flags & AVFMT_FLAG_GENPTS, 0, "genpts missing: {flags:#x}");
        }

        #[test]
        fn epoch_audio_filter_drain_traces_every_written_packet_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);

            let mut audio_filter = FilterGraph::audio(
                audio_filter_chain(),
                "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo",
            )
            .expect("test audio graph builds");
            let mut buffered =
                Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 512, 2, 0).expect("audio frame");
            buffered.fill_silence();
            audio_filter
                .push_frame(&mut buffered)
                .expect("the audio graph accepts the buffered frame");
            resources.source.audio_filter = audio_filter;

            let mut rebaser = OutputRebaser::new();
            let mut clock = AudioPacketClock::new();
            let mut samples = 0i64;
            let mut sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 7u64;
            let pipeline = &mut resources.pipeline;
            drain_epoch_pipeline(
                &mut DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: Some(&mut pipeline.pending_encode),
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut clock,
                    audio_samples: &mut samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Present,
                },
                None,
                0,
            )
            .expect("the epoch audio filter drain succeeds");

            let written = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();
            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(written, 1, "the padded filter tail writes one AAC packet");
            assert_eq!(
                emitted.len(),
                written,
                "each written epoch packet must produce exactly one trace"
            );
            assert!(
                resources.pending_audio_encode.is_empty(),
                "the matching packet consumes the pending audio trace"
            );
            for trace in &emitted {
                assert_eq!(trace.media, MEDIA_AUDIO);
                assert_eq!(trace.generation, 7);
                assert!(trace.stages[STAGE_ENCODE].present > 0);
                assert!(trace.stages[STAGE_MUX].present > 0);
                assert!(trace.stages[STAGE_RTMP].present > 0);
                assert!(trace.stages[STAGE_MUX].bytes > 0);
            }

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn epoch_audio_submit_without_a_packet_is_flushed_submit_only_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_OFFLINE, 7);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            {
                let pipeline = &mut resources.pipeline;
                stash_pending_audio(
                    &mut pipeline.pending_audio_encode,
                    &pipeline.telemetry,
                    7,
                    submit,
                );
            }

            let mut targets = {
                let pipeline = &mut resources.pipeline;
                DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: None,
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                }
            };
            flush_target_pending(&mut targets);
            drop(targets);

            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
            assert!(resources.pending_audio_encode.is_empty());
            assert!(mux.timestamps.is_empty());

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn epoch_audio_unmatched_packet_is_standalone_and_keeps_pending() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut pending = FrameTrace::new(MEDIA_AUDIO, SOURCE_OFFLINE, 7);
            pending.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending.trace_id;
            {
                let pipeline = &mut resources.pipeline;
                stash_pending_audio(
                    &mut pipeline.pending_audio_encode,
                    &pipeline.telemetry,
                    999,
                    pending,
                );
            }

            let mut targets = {
                let pipeline = &mut resources.pipeline;
                DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: None,
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                }
            };
            let unmatched = PacketSpan {
                receive_enter_ns: 160,
                receive_exit_ns: 210,
                write_enter_ns: 220,
                write_exit_ns: 230,
                pts: 42,
                dts: 42,
                size: 10,
                keyframe: false,
                stream: MEDIA_AUDIO,
            };
            trace_drained_spans(&mut targets, &[unmatched], 7);
            drop(targets);

            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert!(
                resources.pending_audio_encode.contains_key(&999),
                "an unmatched packet must not consume the pending frame"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        const SILENCE_FRAME_TICKS: i64 = 1_920;

        fn audio_dts(mux: &RecordingMux) -> Vec<i64> {
            mux.timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .map(|(_, dts, _)| *dts)
                .collect()
        }

        #[test]
        fn phase4c_gap_continuity_fills_silence_then_real_audio_resumes() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut state = PumpState::new();

            let mut established = false;
            let mut fed = 0usize;
            while !established && fed < 400 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("initial interleaved flow dispatches");
                established = !audio_dts(&mux).is_empty();
                fed += 1;
            }
            assert!(established, "real audio must flow before the gap");
            let audio_before = audio_dts(&mux).len();

            let stalls_before = resources.pipeline.metrics.audio_liveness_stalls();
            let mut video_fed = 0usize;
            while resources.pipeline.metrics.audio_liveness_stalls() == stalls_before
                && video_fed < 900
            {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                if item.kind != PacketKind::Video {
                    continue;
                }
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("video-only dispatch succeeds");
                video_fed += 1;
            }
            assert!(
                resources.pipeline.metrics.audio_liveness_stalls() > stalls_before,
                "the video-only gap must trigger a stall"
            );
            assert!(
                state.audio_presence == AudioPresence::Absent,
                "the stall marks audio absent"
            );
            assert!(
                audio_dts(&mux).len() > audio_before,
                "synthetic silence must be written during the gap"
            );

            let mut previous_dts = None;
            for dts in audio_dts(&mux) {
                if let Some(previous) = previous_dts {
                    assert!(
                        dts >= previous,
                        "audio DTS regressed across the fallback: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            let audio_after_gap = audio_dts(&mux).len();

            let mut resumed = 0usize;
            while state.audio_presence != AudioPresence::Present && resumed < 400 {
                let item = match next_tagged(resources.offline.as_mut().expect("offline demux"))
                    .expect("offline demux reads")
                {
                    Some(item) => item,
                    None => break,
                };
                drive_item(&mut resources, &mut mux, &mut state, &item)
                    .expect("audio resumes after the fallback");
                resumed += 1;
            }
            assert_eq!(
                state.audio_presence,
                AudioPresence::Present,
                "a produced real audio frame must restore presence"
            );
            assert!(
                audio_dts(&mux).len() > audio_after_gap,
                "real audio must keep writing after resume"
            );

            let mut previous_dts = None;
            for dts in audio_dts(&mux) {
                if let Some(previous) = previous_dts {
                    assert!(dts >= previous, "audio DTS regressed on resume");
                }
                previous_dts = Some(dts);
            }

            mux.write_trailer().expect("test trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn phase4c_silence_advances_the_one_audio_clock() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut probe = AudioProbe::new();
            probe.audio_presence = AudioPresence::Absent;
            let frames = 8i64;
            let target = frames * SILENCE_FRAME_TICKS;
            probe
                .fill_to(&mut resources.pipeline, target)
                .expect("synthetic silence encodes");

            assert_eq!(
                probe.samples,
                frames * AAC_FRAME_SAMPLES as i64,
                "the shared audio clock advances exactly once per frame"
            );
            let dts = probe.mux.audio.iter().map(|(dts, _)| *dts).collect::<Vec<_>>();
            assert!(!dts.is_empty(), "the encoder must write audio packets");
            assert!(
                dts.windows(2).all(|window| window[1] >= window[0]),
                "synthetic DTS must never regress: {dts:?}"
            );
        }

        #[test]
        fn phase4c_gap_stops_at_the_timer_boundary() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut probe = AudioProbe::new();
            probe.audio_presence = AudioPresence::Absent;
            let cut = 3_000;
            probe.timer.phase = super::super::timer::RunPhase::Finishing {
                mode: super::super::timer::FinishMode::Exact(cut),
                boundary_seen: false,
            };
            probe
                .fill_to(&mut resources.pipeline, 90_000)
                .expect("a boundary cut is not an error");

            assert!(
                probe.mux.audio.len() <= 2,
                "the fill must stop at the cut, not fill the whole target"
            );
            assert!(
                probe.mux.audio.iter().all(|(dts, _)| *dts < cut),
                "no synthetic packet may be written at/after the boundary"
            );
        }

        #[test]
        fn phase4c_epoch_drain_fills_silence_to_the_cut() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.pipeline.telemetry = telemetry;
            let mut mux = AudioRecordingMux::default();

            let mut rebaser = OutputRebaser::new();
            let mut clock = AudioPacketClock::new();
            let mut samples = 0i64;
            let mut sink_tb = resources.pipeline.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 7u64;
            let cut = 2 * SILENCE_FRAME_TICKS;
            let pipeline = &mut resources.pipeline;
            drain_epoch_pipeline(
                &mut DrainTargets {
                    video_filter: &mut pipeline.source.video_filter,
                    audio_filter: &mut pipeline.source.audio_filter,
                    video_encoder: &mut pipeline.video_encoder,
                    audio_encoder: &mut pipeline.audio_encoder,
                    mux: &mut mux,
                    telemetry: &pipeline.telemetry,
                    gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
                    pending_encode: Some(&mut pipeline.pending_encode),
                    pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut clock,
                    audio_samples: &mut samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: AudioPresence::Absent,
                },
                Some(cut),
                0,
            )
            .expect("the epoch drain fills synthetic silence");

            assert_eq!(
                samples,
                2 * AAC_FRAME_SAMPLES as i64,
                "the drain fills exactly to the cut"
            );
            assert!(
                mux.audio.iter().all(|(dts, _)| *dts < cut),
                "no epoch-tail synthetic packet may reach the cut"
            );
            let written = mux.audio.len();
            let emitted: Vec<_> = traces.try_iter().collect();
            assert!(written > 0, "the drain must write audio packets");
            assert_eq!(
                emitted.iter().filter(|t| t.media == MEDIA_AUDIO).count(),
                written,
                "each synthetic epoch packet yields exactly one trace"
            );
        }

        #[test]
        fn phase4c_present_audio_emits_no_silence() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut probe = AudioProbe::new();
            assert_eq!(probe.audio_presence, AudioPresence::Present);
            probe
                .fill_to(&mut resources.pipeline, 90_000)
                .expect("present audio is a no-op");
            assert!(probe.mux.audio.is_empty(), "no synthetic packet is written");
            assert_eq!(probe.samples, 0, "the audio clock does not move");
        }

        #[test]
        fn phase4c_epoch_starts_present_without_silence() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut sink_tb = resources.pipeline.source.video_filter.sink_time_base();
            let mut rebaser = OutputRebaser::new();
            let mut clock = AudioPacketClock::new();
            let mut samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut liveness = AudioLivenessTracker::new();
            let mut presence = AudioPresence::Absent;
            begin_source_epoch(
                &mut resources.pipeline,
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut clock,
                    audio_samples: &mut samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                    audio_presence: presence,
                },
                &mut liveness,
                &mut presence,
            );
            assert_eq!(presence, AudioPresence::Present);

            let mut probe = AudioProbe::new();
            probe.audio_presence = presence;
            probe
                .fill_to(&mut resources.pipeline, 90_000)
                .expect("a fresh epoch does not fill");
            assert!(probe.mux.audio.is_empty());
        }

        #[test]
        fn phase4c_synthetic_packets_are_traced_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.pipeline.telemetry = telemetry;
            let mut probe = AudioProbe::new();
            probe.audio_presence = AudioPresence::Absent;
            probe
                .fill_to(&mut resources.pipeline, 8 * SILENCE_FRAME_TICKS)
                .expect("synthetic silence encodes");

            let written = probe.mux.audio.len();
            let emitted: Vec<_> = traces.try_iter().collect();
            assert!(written > 0, "frames must be written");
            assert_eq!(
                emitted.len(),
                written,
                "each written synthetic packet must produce exactly one trace"
            );
            assert!(emitted.iter().all(|trace| trace.media == MEDIA_AUDIO));
        }

        #[test]
        fn phase4c_fill_is_capped_per_observation() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let mut probe = AudioProbe::new();
            probe.audio_presence = AudioPresence::Absent;
            probe
                .fill_to(&mut resources.pipeline, 90_000_000)
                .expect("a long gap is filled in bounded batches");
            assert_eq!(
                probe.samples,
                MAX_SILENCE_FRAMES_PER_OBSERVATION as i64 * AAC_FRAME_SAMPLES as i64,
                "one observation stops at the cap"
            );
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

        #[test]
        fn gpu_pending_trace_is_queued_until_poll_resolves_it() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.pipeline.telemetry = telemetry;
            let backend = FakeGpuBackend::new();
            let (pending, start_handle, end_handle) =
                pending_with_filter_pair(&backend, 7);
            backend.set_query(start_handle, GpuQuery::NotReady);

            resources.pipeline.emit_pending_trace(pending);
            assert_eq!(resources.pipeline.gpu_timing_queue.len(), 1);
            assert!(traces.try_iter().next().is_none());

            resources.pipeline.poll_gpu_timing_queue();
            assert_eq!(resources.pipeline.gpu_timing_queue.len(), 1);

            backend.set_query(start_handle, GpuQuery::Complete);
            backend.set_elapsed(start_handle, Ok(321));
            resources.pipeline.poll_gpu_timing_queue();
            assert!(resources.pipeline.gpu_timing_queue.is_empty());

            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].pts_us, 7);
            assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_exit_ns, 321);
            assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_present, 1);
            assert_eq!(backend.destroy_count(start_handle), 1);
            assert_eq!(backend.destroy_count(end_handle), 1);

            let direct = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 1);
            resources
                .pipeline
                .emit_pending_trace(PendingTrace::new(direct));
            assert!(resources.pipeline.gpu_timing_queue.is_empty());
            assert_eq!(traces.try_iter().count(), 1);
        }

        #[test]
        fn pending_encode_flush_drains_gpu_queue_fifo_and_destroys_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.pipeline.telemetry = telemetry;
            let backend = FakeGpuBackend::new();

            let (queued, queued_start, queued_end) =
                pending_with_filter_pair(&backend, 1);
            backend.set_elapsed(queued_start, Ok(555));
            let (pending_encode, pending_start, pending_end) =
                pending_with_filter_pair(&backend, 42);
            backend.set_query(pending_start, GpuQuery::NotReady);

            let pipeline = &mut resources.pipeline;
            pipeline.emit_pending_trace(queued);
            pipeline.stash_pending_encode(42, pending_encode);
            assert_eq!(pipeline.gpu_timing_queue.len(), 1);

            pipeline.flush_pending_encode_traces();
            assert!(pipeline.pending_encode.is_empty());
            assert!(pipeline.gpu_timing_queue.is_empty());

            let emitted: Vec<_> = traces.try_iter().collect();
            let tags: Vec<i64> = emitted.iter().map(|trace| trace.pts_us).collect();
            assert_eq!(tags, vec![1, 42], "queued traces stay FIFO");
            assert_eq!(emitted[0].stages[STAGE_FILTER].gpu_exit_ns, 555);
            assert_eq!(emitted[1].stages[STAGE_FILTER].gpu_present, 0);

            assert_eq!(backend.destroy_count(queued_start), 1);
            assert_eq!(backend.destroy_count(queued_end), 1);
            assert_eq!(backend.destroy_count(pending_start), 1);
            assert_eq!(backend.destroy_count(pending_end), 1);
        }

    }

    #[cfg(test)]
    mod timer_expiry_desired_tests {
        use super::super::*;

        #[test]
        fn settling_timer_expiry_clears_desired_and_reports_stopped() {
            let mut supervisor =
                Supervisor::new(Vec::<TaskSpec>::new()).expect("empty supervisor");
            let _ = supervisor.apply_desired(DesiredCommand::StartEgress);
            assert!(supervisor.egress_desired());

            settle_timer_expiry(&mut supervisor);

            assert!(
                !supervisor.egress_desired(),
                "timer expiry must commit desired=stopped so /status cannot lie"
            );
            assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
        }
    }

    #[cfg(test)]
    mod media_time_timer_tests {
        use super::attribute_packet_spans;
        use super::super::*;
        use std::collections::VecDeque;

        use strimserver_v2::media::mux_rtmp::MuxError;
        use strimserver_v2::media::video_ledger::LedgerDecision;

        fn secs(n: i64) -> i64 {
            n.saturating_mul(TIMER_TICKS_PER_SECOND)
        }

        fn clock_with_program(
            generation: u64,
            target_ticks: i64,
            policy: AnchorPolicy,
            not_before_pts: i64,
        ) -> MediaTimerClock {
            let clock = MediaTimerClock::new();
            clock
                .program
                .publish(generation, true, target_ticks, policy, not_before_pts);
            clock
        }

        #[test]
        fn aligned_target_stops_exactly_before_the_deadline_frame() {
            let clock = clock_with_program(1, secs(2), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));

            assert_eq!(timer.before_submit(0, true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.anchor_generation, 1);
            assert_eq!(state.deadline_pts, secs(2));

            assert_eq!(timer.before_submit(secs(2) - 1, false), VideoGate::Submit);

            assert_eq!(
                timer.before_submit(secs(2), true),
                VideoGate::StopBeforeSubmit
            );
            assert!(timer.is_done());
            assert_eq!(timer.tail_cut_pts(), Some(secs(2)));
            assert_eq!(
                timer.cause(),
                StopCause::TimerExpired { generation: 1 }
            );
        }

        #[test]
        fn non_aligned_target_completes_the_current_gop() {
            let target = secs(2).saturating_add(TIMER_TICKS_PER_SECOND / 2);
            let clock = clock_with_program(3, target, AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));

            assert_eq!(timer.before_submit(0, true), VideoGate::Submit);
            let deadline = clock.state_snapshot().deadline_pts;
            assert_eq!(deadline, target);

            assert_eq!(timer.before_submit(deadline + 1, false), VideoGate::Submit);
            assert!(
                timer.is_finishing(),
                "a non-aligned target enters GOP completion, not an exact cut"
            );
            assert_eq!(
                timer.before_submit(secs(3), true),
                VideoGate::SubmitBoundary
            );
            assert!(timer.is_done());
            assert_eq!(timer.tail_cut_pts(), None);
            assert_eq!(
                timer.cause(),
                StopCause::TimerExpired { generation: 3 }
            );
        }

        #[test]
        fn soft_stop_finishes_the_gop_and_reports_completed() {
            let clock = clock_with_program(1, secs(10), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock, 0, secs(1));
            timer.request_stop();
            assert!(timer.is_finishing());

            assert_eq!(timer.before_submit(secs(1), false), VideoGate::Submit);
            assert_eq!(
                timer.before_submit(secs(2), true),
                VideoGate::SubmitBoundary
            );
            assert!(timer.is_done());
            assert_eq!(timer.cause(), StopCause::Completed);
            assert_eq!(timer.tail_cut_pts(), None);
        }

        #[test]
        fn rearm_next_keyframe_waits_for_not_before_pts() {
            let clock = clock_with_program(1, secs(5), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));
            assert_eq!(timer.before_submit(secs(1), true), VideoGate::Submit);
            assert_eq!(clock.state_snapshot().anchor_generation, 1);

            clock
                .program
                .publish(2, true, secs(5), AnchorPolicy::NextKeyframe, secs(10));
            assert_eq!(timer.before_submit(secs(5), true), VideoGate::Submit);
            assert_eq!(
                clock.state_snapshot().anchor_generation,
                1,
                "a keyframe before not_before_pts must not latch the re-arm"
            );

            assert_eq!(timer.before_submit(secs(12), true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.anchor_generation, 2);
            assert_eq!(state.anchor_pts, secs(12));
            assert_eq!(state.deadline_pts, secs(17));
        }

        #[test]
        fn media_time_offset_is_added_to_every_published_pts() {
            let clock = clock_with_program(1, secs(2), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), secs(100), secs(1));
            assert_eq!(timer.media_pts(0), secs(100));

            assert_eq!(timer.before_submit(secs(100), true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.media_pts, secs(100));
            assert_eq!(state.anchor_pts, secs(100));
            assert_eq!(state.deadline_pts, secs(102));
        }

        struct FakeSource {
            packets: VecDeque<Packet>,
        }

        impl EncodedPacketSource for FakeSource {
            fn receive_encoded(&mut self) -> Result<Option<Packet>, strimserver_v2::media::av::AvError>
            {
                Ok(self.packets.pop_front())
            }

            fn classify_video(&mut self, _pts: i64, _size: usize, _is_key: bool) -> LedgerDecision {
                LedgerDecision::Accept
            }

            fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
                Some(pts)
            }

            fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
                None
            }
        }

        #[derive(Default)]
        struct FakeMux {
            written_keys: Vec<bool>,
            trailer: bool,
        }

        impl RtmpSession for FakeMux {
            fn write_header(&mut self) -> Result<(), MuxError> {
                Ok(())
            }

            fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
                self.written_keys.push(packet.packet().is_key());
                Ok(())
            }

            fn write_trailer(&mut self) -> Result<(), MuxError> {
                self.trailer = true;
                Ok(())
            }
        }

        fn packet(pts: i64, key: bool) -> Packet {
            Packet::new_with_payload(16, pts, pts, key).expect("fake packet allocates")
        }

        #[test]
        fn drain_stops_at_the_next_keyframe_and_never_writes_it() {
            let mut source = FakeSource {
                packets: VecDeque::from(vec![
                    packet(0, false),
                    packet(1, false),
                    packet(2, true),
                    packet(3, false),
                ]),
            };
            let mut mux = FakeMux::default();
            let mut spans = Vec::new();
            let outcome = drain_encoded_limited(
                &mut source,
                &mut mux,
                PacketTimestamps::video(),
                usize::MAX,
                DrainBoundary::StopAtNextKeyframe,
                &mut spans,
            )
            .expect("boundary drain succeeds");

            assert!(outcome.boundary_keyframe);
            assert_eq!(
                mux.written_keys,
                vec![false, false],
                "the next GOP keyframe must never reach the mux"
            );
            assert_eq!(source.packets.len(), 1, "the drain stops at the boundary");

            mux.write_trailer().expect("trailer writes");
            assert!(mux.trailer);
        }

        #[test]
        fn drain_without_a_boundary_writes_every_packet() {
            let mut source = FakeSource {
                packets: VecDeque::from(vec![
                    packet(0, false),
                    packet(1, true),
                    packet(2, false),
                ]),
            };
            let mut mux = FakeMux::default();
            let mut spans = Vec::new();
            let outcome = drain_encoded_limited(
                &mut source,
                &mut mux,
                PacketTimestamps::video(),
                usize::MAX,
                DrainBoundary::None,
                &mut spans,
            )
            .expect("plain drain succeeds");
            assert!(!outcome.boundary_keyframe);
            assert_eq!(mux.written_keys, vec![false, true, false]);
            assert_eq!(spans.len(), 3);
            for span in &spans {
                assert!(span.receive_exit_ns >= span.receive_enter_ns);
                assert!(span.write_enter_ns >= span.receive_exit_ns);
                assert!(span.write_exit_ns >= span.write_enter_ns);
                assert_eq!(span.stream, MEDIA_VIDEO);
            }
        }

        fn span(pts: i64, size: u64) -> PacketSpan {
            PacketSpan {
                receive_enter_ns: 160,
                receive_exit_ns: 210,
                write_enter_ns: 220,
                write_exit_ns: 230,
                pts,
                dts: pts - 2,
                size,
                keyframe: true,
                stream: MEDIA_VIDEO,
            }
        }

        #[test]
        fn pending_frame_attaches_encode_and_mux_spans_by_encoder_pts() {
            let mut submit = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(42, PendingTrace::new(submit))]);
            let spans = [span(42, 777)];
            let mut emitted = Vec::new();
            attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |pending| {
                emitted.push(pending.finish())
            });

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            let trace = &emitted[0];
            assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
            assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
            assert_eq!(trace.stages[STAGE_MUX].enter_ns, 220);
            assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
            assert_eq!(trace.stages[STAGE_MUX].bytes, 777);
            assert_eq!(trace.stages[STAGE_RTMP].bytes, 777);
            assert_eq!(trace.out_bytes, 777);
            assert_eq!(trace.pts_us, 42);
        }

        #[test]
        fn unmatched_packet_gets_its_own_trace_and_keeps_pending_frames() {
            let mut pending_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending_trace.trace_id;
            let mut pending = BTreeMap::from([(999, PendingTrace::new(pending_trace))]);
            let spans = [span(42, 10)];
            let mut emitted = Vec::new();
            attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |pending| {
                emitted.push(pending.finish())
            });

            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 160);
            assert!(pending.contains_key(&999));
        }

        #[test]
        fn audio_packet_never_consumes_video_pending() {
            let mut pending_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(42, PendingTrace::new(pending_trace))]);
            let mut audio = span(42, 10);
            audio.stream = MEDIA_AUDIO;
            let mut emitted = Vec::new();
            attribute_packet_spans(&[audio], &mut pending, SOURCE_LIVE, 3, |pending| {
                emitted.push(pending.finish())
            });

            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert!(pending.contains_key(&42), "video pending frame survives");
        }

        #[test]
        fn zero_packet_frame_is_flushed_with_submit_only() {
            let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(7, PendingTrace::new(trace))]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |pending| emitted.push(pending.finish()));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
        }

        fn audio_span(pts: i64, size: u64) -> PacketSpan {
            let mut span = span(pts, size);
            span.dts = pts;
            span.keyframe = false;
            span.stream = MEDIA_AUDIO;
            span
        }

        #[test]
        fn audio_packet_attaches_encode_and_mux_spans_by_encoder_pts() {
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = submit.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(42, submit)]);
            let spans = [audio_span(42, 500)];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                Some(&mut audio),
                SOURCE_LIVE,
                3,
                |pending| emitted.push(pending.finish()),
            );

            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 1);
            let trace = &emitted[0];
            assert_eq!(trace.trace_id, pending_id);
            assert_eq!(trace.media, MEDIA_AUDIO);
            assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
            assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
            assert_eq!(trace.stages[STAGE_MUX].enter_ns, 220);
            assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
            assert_eq!(trace.stages[STAGE_MUX].bytes, 500);
            assert_eq!(trace.stages[STAGE_RTMP].bytes, 500);
            assert_eq!(trace.out_bytes, 500);
            assert_eq!(trace.out_stream_index, 1);
            assert_eq!(trace.pts_us, 42);
            assert_eq!(trace.dts_us, 42);
        }

        #[test]
        fn audio_zero_packet_frame_is_flushed_with_submit_only() {
            let mut trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(7, trace)]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |trace| emitted.push(trace));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
        }

        #[test]
        fn audio_multiple_packets_first_attaches_extras_standalone() {
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = submit.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(42, submit)]);
            let spans = [
                audio_span(42, 10),
                audio_span(42, 11),
                audio_span(43, 12),
            ];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                Some(&mut audio),
                SOURCE_LIVE,
                3,
                |pending| emitted.push(pending.finish()),
            );

            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 3);
            assert_eq!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert_ne!(emitted[1].trace_id, pending_id);
            assert_eq!(emitted[1].stages[STAGE_MUX].bytes, 11);
            assert_eq!(emitted[1].stages[STAGE_ENCODE].enter_ns, 160);
            assert_ne!(emitted[2].trace_id, pending_id);
            assert_eq!(emitted[2].stages[STAGE_MUX].bytes, 12);
        }

        #[test]
        fn audio_unmatched_packet_gets_standalone_trace() {
            let mut pending_trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending_trace.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(999, pending_trace)]);
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &[audio_span(42, 10)],
                &mut video,
                Some(&mut audio),
                SOURCE_LIVE,
                3,
                |pending| emitted.push(pending.finish()),
            );

            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert!(audio.contains_key(&999), "pending audio frame survives");
        }

        #[test]
        fn audio_and_video_pending_never_consume_each_other() {
            let mut video_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            video_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let video_id = video_trace.trace_id;
            let mut audio_trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            audio_trace.stage_mut(STAGE_ENCODE).mark(200, 250);
            let audio_id = audio_trace.trace_id;
            let mut video = BTreeMap::from([(42, PendingTrace::new(video_trace))]);
            let mut audio = BTreeMap::from([(42, audio_trace)]);
            let spans = [span(42, 10), audio_span(42, 11)];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                Some(&mut audio),
                SOURCE_LIVE,
                3,
                |pending| emitted.push(pending.finish()),
            );

            assert!(video.is_empty());
            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 2);
            assert_eq!(emitted[0].trace_id, video_id);
            assert_eq!(emitted[0].media, MEDIA_VIDEO);
            assert_eq!(emitted[1].trace_id, audio_id);
            assert_eq!(emitted[1].media, MEDIA_AUDIO);
        }

        #[test]
        fn audio_epoch_flush_emits_pending_audio_traces() {
            let mut first = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            first.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut second = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            second.stage_mut(STAGE_ENCODE).mark(200, 250);
            let mut pending = BTreeMap::from([(7, first), (8, second)]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |trace| emitted.push(trace));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 2);
            assert!(emitted.iter().all(|trace| trace.media == MEDIA_AUDIO));
            assert!(emitted
                .iter()
                .all(|trace| trace.stages[STAGE_MUX].present == 0));
            assert!(emitted
                .iter()
                .all(|trace| trace.stages[STAGE_RTMP].present == 0));
        }
    }
