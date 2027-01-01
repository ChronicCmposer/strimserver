use super::*;

#[test]
fn d78_finish_segment_drains_and_rebuild_filters_recreates_the_software_graph() {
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

    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        source.video_filter.sink_time_base(),
    );
    drain_source_segment_pipeline(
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
        &mut segment,
        None,
        0,
    )
    .expect("finish_source_segment drains the software pipeline");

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

#[test]
fn offline_probe_rejects_a_video_only_source() {
    let path = write_fixture(
        "video-only-probe",
        include_bytes!("../../../tests/data/video_only_fixture.ts"),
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
        obs_sei_uuid: strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID,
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
        include_bytes!("../../../tests/data/video_only_fixture.ts"),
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

#[test]
fn d138_run_media_adopts_and_retains_a_live_publisher() {
    const LIVE_TS: &[u8] = include_bytes!("../../../tests/data/live_loop_fixture.ts");
    let offline_fixture = write_fixture(
        "d138-offline",
        include_bytes!("../../../tests/data/ingest_fixture.ts"),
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
        obs_sei_uuid: strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID,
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

#[test]
fn d92_bogus_encoder_packet_is_dropped_and_egress_continues() {
    const FRAMES: i64 = 60;
    const SOURCE_TICKS_PER_FRAME: i64 = 90_000 / VIDEO_FPS as i64;

    let mut source =
        SourcePipeline::software_test(36).expect("software source pipeline builds");
    let mut encoder = software_reordering_video_encoder(36, 2, 2);
    let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);

    let mut timeline = OutputTimeline::new();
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
            let output = timeline.video_output_from_source_pts(input);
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
