use super::*;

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
        let paced_end = state.segment.timeline.next_video_out();
        let media = if loop_index == 0 {
            output_ticks_to_duration(paced_end - FRAME_TICKS)
        } else {
            output_ticks_to_duration(paced_end - previous_paced_end)
        };
        loop_media.push(media);
        loop_slept.push(pacing.total_slept() - slept_before);
        previous_paced_end = paced_end;

        handle_offline_eof(
            &mut resources.pipeline,
            resources.offline.as_mut().expect("offline demux"),
            &mut mux,
            &mut state.segment,
            None,
            0,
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
fn d88_audio_dts_stay_monotonic_across_encoder_segments() {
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

    let mut timeline = OutputTimeline::new();
    let mut packet_clock = AudioPacketClock::new();
    let mut audio_samples = 0i64;
    for segment in 0..2 {
        if segment > 0 {
            timeline = OutputTimeline::new();
            audio_samples = 0;
        }
        for _ in 0..8 {
            let samples = 1_024i64;
            let output = timeline.audio_output_from_samples(audio_samples, samples);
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
                "audio DTS went backward across the segment reset: {previous} -> {dts}"
            );
        }
        assert!(pts >= dts, "audio PTS {pts} < DTS {dts}");
        last_dts = Some(dts);
    }
    assert!(
        mux.timestamps.len() >= 16,
        "expected both segments' audio, saw {} packets",
        mux.timestamps.len()
    );
    drop(mux);
    peer.join().expect("peer thread exits");
}

#[test]
fn offline_eof_segment_drain_respects_an_exact_timer_cut() {
    const FRAME_TICKS: i64 = OUTPUT_TIME_BASE / VIDEO_FPS as i64;
    const FRAMES: i64 = 6;
    const CUT: i64 = FRAME_TICKS * 3;

    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let (mut mux, peer, _captured) =
        tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );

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

    finish_source_segment(
        &mut resources,
        &mut mux,
        &mut segment,
        Some(CUT),
        0,
    )
    .expect("the EOF segment drain completes");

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
fn d91_video_dts_stays_monotonic_across_two_reordering_segments() {
    use std::io::Read;
    use std::sync::Mutex;

    const FRAMES_PER_SEGMENT: i64 = 24;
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

    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        source.video_filter.sink_time_base(),
    );
    let mut segment_packet_counts = Vec::new();
    let mut boundary_preserved_timeline = false;

    for _segment in 0..2 {
        for index in 0..FRAMES_PER_SEGMENT {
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
                let input =
                    rescale(filtered.pts(), segment.video_sink_tb, OUTPUT_90K)
                        .unwrap_or(0);
                let output = segment.timeline.video_output_from_source_pts(input);
                let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                    .unwrap_or(output);
                filtered.set_pts(pts);
                apply_forced_idr(&mut filtered, &mut segment.force_idr);
                video_encoder
                    .send_frame(Some(&filtered))
                    .expect("video frame accepted");
                drain_encoded(&mut video_encoder, &mut mux, PacketTimestamps::video())
                    .expect("video packet writes");
            }
        }

        let recorded_before = video_encoder.video_dts_last_input_pts();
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
        .expect("the production segment drain completes");
        boundary_preserved_timeline = video_encoder
            .video_dts_last_input_pts()
            .is_some_and(|last| recorded_before.is_some_and(|before| last >= before));
        source
            .rebuild_filters(None)
            .expect("fresh video graph rebuilds after the boundary");
        segment.timeline.reset_for_source_segment();
        segment_packet_counts.push(mux.timestamps.len());
    }

    assert!(
        segment_packet_counts[0] > 0,
        "the first segment must emit video packets"
    );
    assert!(
        segment_packet_counts[1] > segment_packet_counts[0],
        "the second segment must add video packets: {segment_packet_counts:?}"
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
                "video DTS must strictly increase across the segment boundary: {previous} -> {dts}"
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
