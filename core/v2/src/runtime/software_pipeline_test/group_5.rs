use super::*;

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
fn segment_audio_filter_drain_traces_every_written_packet_once() {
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

    let mut segment = SourceSegment::new(
        SourceSegmentId::new(7),
        OutputTimeline::new(),
        resources.source.video_filter.sink_time_base(),
    );
    let pipeline = &mut resources.pipeline;
    drain_source_segment_pipeline(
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
    .expect("the segment audio filter drain succeeds");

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
        "each written segment packet must produce exactly one trace"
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
fn segment_audio_submit_without_a_packet_is_flushed_submit_only_once() {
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
fn segment_audio_unmatched_packet_is_standalone_and_keeps_pending() {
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
        state.segment.audio_presence == AudioPresence::Absent,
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
    while state.segment.audio_presence != AudioPresence::Present && resumed < 400 {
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
        state.segment.audio_presence,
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
    probe.segment.audio_presence = AudioPresence::Absent;
    let frames = 8i64;
    let target = frames * SILENCE_FRAME_TICKS;
    probe
        .fill_to(&mut resources.pipeline, target)
        .expect("synthetic silence encodes");

    assert_eq!(
        probe.segment.audio_samples,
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
    probe.segment.audio_presence = AudioPresence::Absent;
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
fn phase4c_segment_drain_fills_silence_to_the_cut() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let (telemetry, traces) =
        strimserver_v2::telemetry::TelemetryHandle::recording();
    resources.pipeline.telemetry = telemetry;
    let mut mux = AudioRecordingMux::default();

    let mut segment = SourceSegment::new(
        SourceSegmentId::new(7),
        OutputTimeline::new(),
        resources.pipeline.source.video_filter.sink_time_base(),
    );
    segment.audio_presence = AudioPresence::Absent;
    let cut = 2 * SILENCE_FRAME_TICKS;
    let pipeline = &mut resources.pipeline;
    drain_source_segment_pipeline(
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
        Some(cut),
        0,
    )
    .expect("the segment drain fills synthetic silence");

    assert_eq!(
        segment.audio_samples,
        2 * AAC_FRAME_SAMPLES as i64,
        "the drain fills exactly to the cut"
    );
    assert!(
        mux.audio.iter().all(|(dts, _)| *dts < cut),
        "no segment-tail synthetic packet may reach the cut"
    );
    let written = mux.audio.len();
    let emitted: Vec<_> = traces.try_iter().collect();
    assert!(written > 0, "the drain must write audio packets");
    assert_eq!(
        emitted.iter().filter(|t| t.media == MEDIA_AUDIO).count(),
        written,
        "each synthetic segment packet yields exactly one trace"
    );
}

#[test]
fn audio_source_pts_gap_inserts_silence_before_the_next_frame() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let mut probe = AudioProbe::new();
    let mut frame_index = 0i64;
    for packet_index in [0i64, 1, 10] {
        let frame = injected_audio_frame(frame_index * 1_024);
        frame_index += 1;
        let decoder = &mut resources.source.audio_decoder;
        decoder.inject_send_result(Ok(()));
        decoder.inject_receive_result(Ok(Some(frame)));
        decoder.inject_receive_result(Ok(None));
        let mut packet =
            Packet::new_with_payload(16, 90_000 + packet_index * 1_920, 0, false)
                .expect("packet allocates");
        packet.set_time_base(AVRational { num: 1, den: 90_000 });
        probe
            .process(&mut resources.pipeline, &packet)
            .expect("a packet after the gap succeeds");
    }

    assert_eq!(
        probe.segment.audio_samples,
        1_024 * 11,
        "the missing eight frames must be filled with silence on the shared audio clock"
    );
    let dts: Vec<i64> = probe.mux.audio.iter().map(|(dts, _)| *dts).collect();
    assert!(
        dts.windows(2).any(|window| window[1] - window[0] > 1_024),
        "the filled gap must appear in the encoded audio timestamps: {dts:?}"
    );
}

#[test]
fn phase4c_present_audio_emits_no_silence() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let mut probe = AudioProbe::new();
    assert_eq!(probe.segment.audio_presence, AudioPresence::Present);
    probe
        .fill_to(&mut resources.pipeline, 90_000)
        .expect("present audio is a no-op");
    assert!(probe.mux.audio.is_empty(), "no synthetic packet is written");
    assert_eq!(probe.segment.audio_samples, 0, "the audio clock does not move");
}

#[test]
fn phase4c_segment_starts_present_without_silence() {
    let mut resources =
        software_startup_resources(software_reordering_video_encoder(36, 0, 0));
    let mut segment = SourceSegment::new(
        SourceSegmentId::FIRST,
        OutputTimeline::new(),
        resources.pipeline.source.video_filter.sink_time_base(),
    );
    segment.audio_presence = AudioPresence::Absent;
    segment
        .start_source_segment(&mut resources.pipeline, SourceTransition::LiveSourceEnd)
        .expect("a fresh source segment starts the pipeline");
    assert_eq!(segment.audio_presence, AudioPresence::Present);

    let mut probe = AudioProbe::new();
    probe.segment.audio_presence = segment.audio_presence;
    probe
        .fill_to(&mut resources.pipeline, 90_000)
        .expect("a fresh segment does not fill");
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
    probe.segment.audio_presence = AudioPresence::Absent;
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
    probe.segment.audio_presence = AudioPresence::Absent;
    probe
        .fill_to(&mut resources.pipeline, 90_000_000)
        .expect("a long gap is filled in bounded batches");
    assert_eq!(
        probe.segment.audio_samples,
        MAX_SILENCE_FRAMES_PER_OBSERVATION as i64 * AAC_FRAME_SAMPLES as i64,
        "one observation stops at the cap"
    );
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
