use super::*;

#[test]
fn d95_graceful_stop_drains_aac_tail_before_trailer_and_reuses_encoder() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let (mut mux, peer, _captured) =
        tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
    let mut timeline = OutputTimeline::new();
    let mut audio_packet_clock = AudioPacketClock::new();
    let mut audio_samples = 0i64;

    encode_audio_frames(
        &mut resources.audio_encoder,
        &mut mux,
        &mut timeline,
        &mut audio_packet_clock,
        &mut audio_samples,
        8,
    );
    let before_tail = mux.timestamps.len();
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        timeline,
        resources.source.video_filter.sink_time_base(),
    );
    segment.audio_packet_clock = audio_packet_clock;
    segment.audio_samples = audio_samples;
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
        &mut segment,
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
    let tail_pts = segment.audio_packet_clock.next_out();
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
            &mut segment.audio_packet_clock,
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
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );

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
        &mut segment,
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
    let mut timeline = OutputTimeline::new();
    let mut audio_packet_clock = AudioPacketClock::new();
    let mut audio_samples = 0i64;
    encode_audio_frames(
        &mut resources.audio_encoder,
        &mut mux,
        &mut timeline,
        &mut audio_packet_clock,
        &mut audio_samples,
        4,
    );
    let before = mux.timestamps.len();
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        timeline,
        resources.source.video_filter.sink_time_base(),
    );
    segment.audio_packet_clock = audio_packet_clock;
    segment.audio_samples = audio_samples;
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
        &mut segment,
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

    state.segment.audio_liveness.note_frame(4_000_000);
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
        "continuous audio must not trigger a recovery segment reset"
    );
    assert_eq!(
        state.segment.id.get(), 1,
        "no recovery may bump the generation on a healthy stream"
    );
}

#[test]
fn audio_liveness_reset_at_segment_prevents_an_inherited_stall() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.pipeline.source.video_filter.sink_time_base(),
    );
    segment.audio_liveness.note_frame(0);
    assert_eq!(segment.audio_liveness.observe_media(1_000_000), Liveness::Alive);
    segment.audio_presence = AudioPresence::Absent;
    segment
        .start_source_segment(&mut resources.pipeline, SourceTransition::LiveSourceEnd)
        .expect("source segment start resets the liveness window");
    assert_eq!(
        segment.audio_presence,
        AudioPresence::Present,
        "a fresh source segment assumes real audio resumes"
    );

    let new_segment_media = 1_000_000 + LIVENESS_WINDOW + 1;
    assert_eq!(
        segment.audio_liveness.observe_media(new_segment_media),
        Liveness::Alive,
        "a fresh segment must not inherit the previous high-water mark"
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
    assert_eq!(state.segment.id.get(), 1);
    state.segment.force_idr = false;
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
        "recovery is exactly one source-segment discontinuity"
    );
    assert_eq!(state.segment.id.get(), 2, "recovery bumps the generation once");
    assert_eq!(state.segment.audio_samples, 0, "the new segment restarts audio PTS");
    assert!(state.segment.force_idr, "the new segment forces an IDR");
    assert_eq!(
        state.segment.audio_stall_recoveries,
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
        state.segment.audio_stall_recoveries, MAX_AUDIO_STALL_RECOVERIES,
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
    assert_eq!(state.segment.id.get(), 3);
    assert_eq!(
        state.segment.audio_stall_recoveries,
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
        assert_eq!(state.segment.id.get(), 1 + u64::from(recovery));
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
    assert_eq!(state.segment.audio_stall_recoveries, 0);
    assert_eq!(
        state.segment.id.get(),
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
fn phase4b_video_continues_across_the_recovery_segment() {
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
        "video must resume after the segment reset (fed {fed} packets)"
    );

    mux.write_trailer().expect("test trailer writes");
    drop(mux);
    peer.join().expect("peer thread exits");
}
