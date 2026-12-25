use super::*;

#[test]
fn d127_corrupt_aac_packet_mid_stream_keeps_audio_output() {
    let mut resources =
        real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let (mut mux, peer, _captured) =
        tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );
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
            &mut segment,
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
        &mut segment,
        &mut timer,
        &corrupt,
        audio_items[3].timing,
    )
    .expect("a recoverable AAC fault must not abort egress");
    assert!(
        segment.audio_tracker.errors() >= 1,
        "the corrupt AAC packet must be counted as a recoverable decode error"
    );

    for item in &audio_items[3..] {
        run_audio_packet(
            &mut resources.pipeline,
            &mut mux,
            &mut segment,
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
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );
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
            &mut segment,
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

    let boundary = segment.timeline.next_audio_out();
    timer.phase = super::super::timer::RunPhase::Finishing {
        mode: super::super::timer::FinishMode::Exact(boundary),
        boundary_seen: false,
    };
    for item in &audio_items[fed..] {
        run_audio_packet(
            &mut resources.pipeline,
            &mut mux,
            &mut segment,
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
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );
    let cancelled = AtomicBool::new(false);
    let mut timer =
        MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);

    let mut dispatch = |item: &DemuxedPacket,
                        segment: &mut SourceSegment,
                        resources: &mut PipelineResources,
                        mux: &mut RecordingMux| {
        let mut packet_spans = Vec::new();
        let mut run = MediaRun {
            resources,
            mux,
            segment,
            pacer: &mut pacing,
            cancelled: &cancelled,
            timer: &mut timer,
            packet_spans: &mut packet_spans,
        };
        run.process_item(item)
    };

    dispatch(
        &corrupt_packet(PacketKind::Video, 0),
        &mut segment,
        &mut resources.pipeline,
        &mut mux,
    )
    .expect("a single video fault continues");
    assert!(
        segment.video_tracker.errors() >= 1,
        "the corrupt video packet must be counted"
    );

    dispatch(
        &corrupt_packet(PacketKind::Audio, 135_000),
        &mut segment,
        &mut resources.pipeline,
        &mut mux,
    )
    .expect("a single audio fault continues");

    segment.audio_liveness.note_frame(2_500_000);
    dispatch(
        &corrupt_packet(PacketKind::Video, 234_000),
        &mut segment,
        &mut resources.pipeline,
        &mut mux,
    )
    .expect("isolated cross-stream faults must not trigger DecodeDied");
    assert_eq!(
        segment.video_tracker.errors(),
        1,
        "the isolated video fault must start a fresh window"
    );
    assert_eq!(
        segment.audio_tracker.errors(),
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
    assert_eq!(probe.segment.audio_tracker.errors(), 0, "no decode error is counted");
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
    assert_eq!(probe.segment.audio_tracker.errors(), 0);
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
    assert_eq!(probe.segment.audio_tracker.errors(), 1);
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
    assert_eq!(probe.segment.audio_tracker.errors(), 1);
    assert_eq!(
        probe.segment.audio_tracker.successes(),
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
    assert_eq!(probe.segment.audio_tracker.errors(), 1);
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
    assert_eq!(probe.segment.audio_tracker.errors(), 1);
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
    assert_eq!(probe.segment.audio_tracker.errors(), 0);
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
        probe.segment.audio_samples, 1_024,
        "the boundary frame advances the sample clock exactly once; \
         the queued second frame must never be processed"
    );
    assert_eq!(
        probe.segment.audio_tracker.successes(),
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
