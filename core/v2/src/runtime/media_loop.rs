use super::*;

pub(super) fn media_task(
    context: TaskCtx,
    resources: &mut MediaTaskResources,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    factory: &dyn SourceFactory,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError> {
    let config = RUNTIME_CONFIG.get().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "media runtime config not installed".to_owned(),
        ))
    })?;
    run_media(
        resources,
        config,
        &context,
        media_time_offset,
        timer_clock,
        factory,
        report_out,
    )
}

pub(super) fn begin_media_run(
    pipeline: &mut PipelineResources,
    offline: &mut InputDemuxer,
) -> Result<OutputTimeline, TaskError> {
    pipeline.restore_offline_source(offline).map_err(|error| {
        restartable(RestartableError::DecodeDied(format!(
            "offline pipeline rebuild at run start: {error}"
        )))
    })?;
    strimserver_v2::media::source::seek_to_start(offline).map_err(|error| {
        restartable(RestartableError::OfflineDecode(error.description()))
    })?;
    pipeline.source.video_decoder.flush();
    pipeline.source.audio_decoder.flush();
    pipeline.flush_pending_encode_traces();
    pipeline.force_flush_gpu_timing_queue();
    pipeline.video_encoder.discard_pending();
    pipeline.audio_encoder.discard_pending();
    pipeline
        .rebuild_filters()
        .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
    pipeline.video_encoder.reset_video_dts();
    pipeline.video_encoder.reset_video_ledger();
    Ok(OutputTimeline::new())
}

pub(super) fn handle_offline_eof<S: RtmpSession>(
    pipeline: &mut PipelineResources,
    offline: &mut InputDemuxer,
    mux: &mut S,
    segment: &mut SourceSegment,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    finish_source_segment(pipeline, mux, segment, cut_output_pts, media_time_offset)?;
    strimserver_v2::media::source::seek_to_start(offline).map_err(|error| {
        restartable(RestartableError::OfflineDecode(error.description()))
    })?;
    segment
        .start_source_segment(pipeline, SourceTransition::OfflineEofLoop)
        .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
    Ok(())
}

pub(super) fn run_media(
    resources: &mut MediaTaskResources,
    config: &RuntimeConfig,
    context: &TaskCtx,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    factory: &dyn SourceFactory,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError> {
    run_media_with_session(
        resources,
        config,
        context,
        factory,
        open_session,
        media_time_offset,
        timer_clock,
        report_out,
    )
}

pub(super) enum HandoffAction {
    Proceed,
    Continue,
    BreakOk,
}

pub(super) enum NextItemAction {
    Item(DemuxedPacket),
    Continue,
    BreakOk,
}

pub(super) struct MediaLoop<'a, S> {
    pub(super) pipeline: &'a mut PipelineResources,
    pub(super) mux: S,
    pub(super) active: ActiveSource<'a>,
    pub(super) context: &'a TaskCtx,
    pub(super) sessions: &'a LiveSessionSource,
    pub(super) factory: &'a dyn SourceFactory,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) segment: SourceSegment,
    pub(super) timer: MediaTimerRun,
    pub(super) packet_spans: Vec<PacketSpan>,
    pub(super) stats_last: Instant,
    pub(super) stats_interval: Duration,
}

impl<'a, S: RtmpSession> MediaLoop<'a, S> {
    pub(super) fn start_source_segment(&mut self, transition: SourceTransition) -> Result<(), String> {
        self.segment
            .start_source_segment(self.pipeline, transition)
    }

    pub(super) fn run(&mut self) -> Result<(), TaskError> {
        loop {
            self.pipeline.poll_gpu_timing_queue();
            if self.stats_last.elapsed() >= self.stats_interval {
                self.publish_stats();
                self.stats_last = Instant::now();
            }
            if self.context.shutdown.is_cancelled() {
                return Ok(());
            }
            if self.context.shutdown.is_stop_requested() {
                self.timer.request_stop();
            }
            if self.timer.is_done() {
                return Ok(());
            }

            match self.handle_handoff() {
                Ok(HandoffAction::Proceed) => {}
                Ok(HandoffAction::Continue) => continue,
                Ok(HandoffAction::BreakOk) => return Ok(()),
                Err(error) => return Err(error),
            }

            let item = match self.next_item() {
                Ok(NextItemAction::Item(item)) => item,
                Ok(NextItemAction::Continue) => continue,
                Ok(NextItemAction::BreakOk) => return Ok(()),
                Err(error) => return Err(error),
            };

            if let Err(error) = self.dispatch_item(&item) {
                return Err(error);
            }
            self.pipeline.poll_gpu_timing_queue();
            std::thread::yield_now();
            if self.timer.is_done() {
                return Ok(());
            }
        }
    }

    pub(super) fn publish_stats(&mut self) {
        if let Some(session) = self.active.live().and_then(|live| live.session_mut()) {
            if let Some(stats) = session.demux().srt_stats() {
                self.pipeline.metrics.set_srt_snapshot(&[
                    stats.ms_rtt.round() as u64,
                    (stats.mbps_bandwidth * 1000.0).round() as u64,
                    (stats.mbps_recv_rate * 1000.0).round() as u64,
                    stats.pkt_flight_size.max(0) as u64,
                    stats.byte_avail_rcv_buf.max(0) as u64,
                    stats.byte_rcv_buf.max(0) as u64,
                    stats.ms_rcv_buf.max(0) as u64,
                    stats.ms_rcv_tsbpd_delay.max(0) as u64,
                    stats.pkt_recv_total.max(0) as u64,
                    stats.pkt_rcv_loss_total.max(0) as u64,
                    stats.pkt_retrans_total.max(0) as u64,
                    stats.byte_recv_total,
                    stats.byte_rcv_loss_total,
                ]);
            }
        }
        if let Some(info) = self.mux.tcp_info() {
            self.pipeline.metrics.set_rtmp_tcp(&[
                info.rtt_us,
                info.rttvar_us,
                info.min_rtt_us,
                info.snd_cwnd,
                info.snd_ssthresh,
                info.unacked,
                info.retransmits,
                info.total_retrans,
                info.sndbuf,
                info.notsent_bytes,
                info.rcv_space,
                info.segs_out,
                info.bytes_acked,
                info.delivery_rate,
            ]);
            if info.delivery_rate != 0 {
                self.pipeline
                    .metrics
                    .set_telemetry_egress_bitrate_bps(info.delivery_rate.saturating_mul(8));
            }
        }
    }

    pub(super) fn handle_handoff(&mut self) -> Result<HandoffAction, TaskError> {
        let handoff = if self.timer.is_finishing() {
            None
        } else if let Some(handoff) = self.sessions.try_take() {
            Some(handoff)
        } else if self.sessions.has_current() {
            self.sessions
                .take_with_sequence(self.cancelled.clone(), SRT_HANDOFF_TIMEOUT)
        } else {
            None
        };
        let Some((mut demux, sequence)) = handoff else {
            return Ok(HandoffAction::Proceed);
        };
        demux.set_cancel(self.cancelled.clone());
        let handoff =
            HandoffGuard::new(self.sessions, LiveSession::new(demux, sequence));
        if self.cancelled.load(Ordering::Acquire) {
            log::info!(
                target: "srt",
                "live handoff completed after cancellation; retaining publisher"
            );
            match self.factory.adopt_live(self.sessions, handoff) {
                Ok(live) => self.active.install_live(live),
                Err(error) => log::warn!(
                    target: "srt",
                    "cancelled live handoff failed validation: {error}; publisher retained in drain"
                ),
            }
            return Ok(HandoffAction::BreakOk);
        }
        if let Err(error) = self.pipeline.validate_live_source(handoff.source().demux()) {
            log::warn!(
                target: "srt",
                "rejecting live publisher: {error}; offline fallback remains active"
            );
            return Ok(HandoffAction::Continue);
        }
        if let Err(error) = self.pipeline.install_live_source(handoff.source().demux()) {
            log::error!(
                target: "srt",
                "live source reconfigure failed: {error}; rebuilding the offline pipeline"
            );
            if let Err(rebuild) =
                self.pipeline
                    .restore_offline_source(self.active.offline().demux_mut())
            {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "offline pipeline rebuild after live reconfigure failure: {rebuild}"
                ))));
            }
            if let Err(error) =
                self.start_source_segment(SourceTransition::LiveSourceFallback)
            {
                return Err(restartable(RestartableError::DecodeDied(error)));
            }
            self.active.offline().pacer().request_reanchor();
            return Ok(HandoffAction::Continue);
        }
        if let Err(error) =
            self.start_source_segment(SourceTransition::LivePublisherHandoff)
        {
            return Err(restartable(RestartableError::DecodeDied(error)));
        }
        log::info!(target: "srt", "live publisher connected");
        self.sessions.confirm_authority(sequence);
        let live = self
            .factory
            .adopt_live(self.sessions, handoff)
            .map_err(|error| {
                restartable(RestartableError::DecodeDied(format!(
                    "live source adopt: {error}"
                )))
            })?;
        self.active.install_live(live);
        Ok(HandoffAction::Proceed)
    }

    pub(super) fn next_item(&mut self) -> Result<NextItemAction, TaskError> {
        let was_live = self.active.is_live();
        let read = match self.active.next_packet(self.cancelled.as_ref()) {
            Ok(read) => read,
            Err(error) => {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "{error:?}"
                ))));
            }
        };
        let reconnects = self.active.take_dropped_audio_before_keyframe();
        for _ in 0..reconnects {
            self.pipeline.metrics.inc_audio_frames_dropped("reconnect");
        }

        if was_live && !self.active.is_live() {
            if self.timer.is_finishing() {
                return Ok(NextItemAction::BreakOk);
            }
            if let Err(error) =
                self.pipeline
                    .restore_offline_source(self.active.offline().demux_mut())
            {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "offline pipeline rebuild after live end: {error}"
                ))));
            }
            if let Err(error) = self.start_source_segment(SourceTransition::LiveSourceEnd) {
                return Err(restartable(RestartableError::DecodeDied(error)));
            }
        }

        match read {
            ActiveRead::Packet(item) => Ok(NextItemAction::Item(item)),
            ActiveRead::LiveStopped => Ok(NextItemAction::BreakOk),
            ActiveRead::OfflineEof => {
                handle_offline_eof(
                    self.pipeline,
                    self.active.offline().demux_mut(),
                    &mut self.mux,
                    &mut self.segment,
                    self.timer.tail_cut_pts(),
                    self.timer.offset,
                )?;
                Ok(NextItemAction::Continue)
            }
        }
    }

    pub(super) fn dispatch_item(&mut self, item: &DemuxedPacket) -> Result<(), TaskError> {
        if item.source() == Some(SourceId::Live) {
            self.pipeline
                .metrics
                .add_srt_bytes_in(item.packet.size().max(0) as u64);
        }
        let mut run = MediaRun {
            resources: &mut *self.pipeline,
            mux: &mut self.mux,
            segment: &mut self.segment,
            pacer: self.active.pacer(),
            cancelled: self.cancelled.as_ref(),
            timer: &mut self.timer,
            packet_spans: &mut self.packet_spans,
        };
        run.process_item(item)
    }

    pub(super) fn finish(
        &mut self,
        result: &Result<(), TaskError>,
        report_out: &mut MediaRunReport,
        media_time_offset: i64,
    ) {
        *report_out = MediaRunReport {
            produced_ticks: self.segment.timeline.next_video_out(),
            cause: match result {
                Ok(()) => Some(self.timer.cause()),
                Err(_) => None,
            },
        };

        self.active.return_to_drain();

        if let Err(error) = finish_graceful_tail_if_ok(
            result,
            &mut DrainTargets {
                video_filter: &mut self.pipeline.source.video_filter,
                audio_filter: &mut self.pipeline.source.audio_filter,
                video_encoder: &mut self.pipeline.video_encoder,
                audio_encoder: &mut self.pipeline.audio_encoder,
                mux: &mut self.mux,
                telemetry: &self.pipeline.telemetry,
                gpu_timing_queue: Some(&mut self.pipeline.gpu_timing_queue),
                pending_encode: Some(&mut self.pipeline.pending_encode),
                pending_audio_encode: Some(&mut self.pipeline.pending_audio_encode),
                trace_source: SOURCE_OFFLINE,
            },
            &mut self.segment,
            self.timer.tail_cut_pts(),
            media_time_offset,
        ) {
            log::warn!(target: "media", "graceful stop tail drain failed: {error}");
        }

        // Teardown safety on both success and error exits: emit any pending
        // encode traces and drain the deferred GPU timing queue exactly once.
        self.pipeline.flush_pending_encode_traces();
        self.pipeline.force_flush_gpu_timing_queue();

        report_out.produced_ticks = self.segment.timeline.next_video_out();

        if let Err(error) = self.mux.write_trailer() {
            log::warn!(target: "media", "egress trailer failed: {error}");
        }
        let ledger = self.pipeline.video_encoder.video_ledger_counters();
        let pacer = self.active.pacer();
        log::info!(
            target: "media",
            "media pipeline ledger submitted={} accepted={} dropped_empty={} \
             dropped_duplicate={} dropped_stale={} expired={} pacing_sleeps={} \
             pacing_slept_ms={} pacing_behind={}",
            ledger.submitted,
            ledger.accepted,
            ledger.dropped_empty,
            ledger.dropped_duplicate,
            ledger.dropped_stale,
            ledger.expired,
            pacer.sleeps(),
            pacer.total_slept().as_millis(),
            pacer.behind_count()
        );
        self.pipeline.metrics.set_rtmp_connected(false);
        log::info!(target: "media", "media pipeline stopped");
    }
}

pub(super) fn run_media_with_session<S, F>(
    resources: &mut MediaTaskResources,
    config: &RuntimeConfig,
    context: &TaskCtx,
    factory: &dyn SourceFactory,
    open: F,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError>
where
    S: RtmpSession,
    F: FnOnce(
        &PipelineResources,
        &RuntimeConfig,
        Arc<WriteDeadline>,
    ) -> Result<S, TaskError>,
{
    let sessions = SRT_SESSIONS.get().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "SRT session source not installed".to_owned(),
        ))
    })?;
    let cancelled = context.shutdown.shared_flag();

    let MediaTaskResources { pipeline, offline: offline_slot } = resources;
    let offline = offline_slot.as_mut().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "offline demuxer missing at media run start".to_owned(),
        ))
    })?;

    let offline_descriptors = offline.stream_descriptors();
    let offline_has_video = offline_descriptors
        .iter()
        .any(|stream| stream.codec_type == strimserver_v2::ffi::av::AVMEDIA_TYPE_VIDEO);
    log::info!(
        target: "media",
        "wrappers ready: offline_video={} filter_configured={} software={}",
        offline_has_video,
        pipeline.source.video_filter.is_configured(),
        pipeline.profile.is_software()
    );

    let deadline = Arc::new(WriteDeadline::new());
    let mux = open(pipeline, config, deadline)?;
    log::info!(target: "media", "egress started url={}", config.ingest_url);

    let timeline = begin_media_run(pipeline, offline)?;
    let offline = factory.open_offline(offline_slot).map_err(|error| {
        TaskError::Fatal(FatalError::Config(format!(
            "offline source selection: {error}"
        )))
    })?;
    let mut active = ActiveSource::new(offline);
    active.pacer().reset();
    let video_sink_tb = pipeline.source.video_filter.sink_time_base();
    let gop_ticks = i64::from(config.video_encoder.gop())
        .saturating_mul(TIMER_TICKS_PER_SECOND / i64::from(VIDEO_FPS));
    let timer = MediaTimerRun::new(timer_clock.clone(), media_time_offset, gop_ticks);
    let mut media = MediaLoop {
        pipeline,
        mux,
        active,
        context,
        sessions,
        factory,
        cancelled,
        segment: SourceSegment::new(
            SourceSegmentId::FIRST,
            timeline,
            video_sink_tb,
        ),
        timer,
        packet_spans: Vec::new(),
        stats_last: Instant::now() - Duration::from_secs(2),
        stats_interval: Duration::from_secs(1),
    };
    let result = media.run();
    media.finish(&result, report_out, media_time_offset);
    result
}

pub(super) fn finish_source_segment<S: RtmpSession>(
    pipeline: &mut PipelineResources,
    mux: &mut S,
    segment: &mut SourceSegment,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    let mut targets = DrainTargets {
        video_filter: &mut pipeline.source.video_filter,
        audio_filter: &mut pipeline.source.audio_filter,
        video_encoder: &mut pipeline.video_encoder,
        audio_encoder: &mut pipeline.audio_encoder,
        mux,
        telemetry: &pipeline.telemetry,
        gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
        pending_encode: Some(&mut pipeline.pending_encode),
        pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
        trace_source: SOURCE_OFFLINE,
    };
    drain_source_segment_pipeline(&mut targets, segment, cut_output_pts, media_time_offset)
}

pub(super) fn drain_filtered_video_segment<S: RtmpSession>(
    targets: &mut DrainTargets<'_, S>,
    segment: &mut SourceSegment,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    targets
        .video_filter
        .finish()
        .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
    let mut spans = Vec::new();
    loop {
        match targets.video_filter.pull_frame() {
            Ok(Some(mut filtered)) => {
                let input =
                    rescale(filtered.pts(), segment.video_sink_tb, OUTPUT_90K).unwrap_or(0);
                let output = segment.timeline.video_output_from_source_pts(input);
                if cut_output_pts
                    .is_some_and(|cut| media_time_offset.saturating_add(output) >= cut)
                {
                    break;
                }
                let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE).unwrap_or(output);
                filtered.set_pts(pts);
                apply_forced_idr(&mut filtered, &mut segment.force_idr);
                targets.video_encoder.send_frame(Some(&filtered)).map_err(|error| {
                    restartable(RestartableError::EncodeDied(error.description()))
                })?;
                let outcome = drain_encoded_limited(
                    targets.video_encoder,
                    targets.mux,
                    PacketTimestamps::video(),
                    usize::MAX,
                    DrainBoundary::None,
                    &mut spans,
                )?;
                trace_drained_spans(targets, &spans, segment.id.get());
                if outcome.request_idr {
                    segment.force_idr = true;
                }
            }
            Ok(None) => break,
            Err(error) => {
                return Err(restartable(RestartableError::DecodeDied(
                    error.description(),
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn drain_source_segment_pipeline<S: RtmpSession>(
    targets: &mut DrainTargets<'_, S>,
    segment: &mut SourceSegment,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    drain_filtered_video_segment(targets, segment, cut_output_pts, media_time_offset)?;

    {
        let DrainTargets {
            audio_filter,
            audio_encoder,
            mux,
            telemetry,
            gpu_timing_queue,
            pending_audio_encode,
            trace_source,
            ..
        } = targets;
        audio_filter
            .finish()
            .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
        let generation = segment.id.get();
        let mut spans = Vec::new();
        let synthetic_target = cut_output_pts
            .map(|cut| cut.saturating_sub(media_time_offset))
            .unwrap_or_else(|| segment.timeline.next_video_out());
        let mut synthetic_emitted = 0usize;
        loop {
            let (mut filtered, samples, synthetic) = match audio_filter.pull_frame() {
                Ok(Some(filtered)) => {
                    let samples = filtered.nb_samples().max(0) as i64;
                    (filtered, samples, false)
                }
                Ok(None) => {
                    let may_fill = segment.audio_presence == AudioPresence::Absent
                        && segment.timeline.next_audio_out() < synthetic_target
                        && synthetic_emitted < MAX_SILENCE_FRAMES_PER_OBSERVATION;
                    if !may_fill {
                        break;
                    }
                    let frame =
                        SilenceGenerator::new().next_frame().map_err(|error| {
                            restartable(RestartableError::EncodeDied(error.description()))
                        })?;
                    (frame, AAC_FRAME_SAMPLES as i64, true)
                }
                Err(error) => {
                    return Err(restartable(RestartableError::DecodeDied(
                        error.description(),
                    )));
                }
            };
            let output = segment
                .timeline
                .audio_output_from_samples(segment.audio_samples, samples);
            segment.audio_samples = segment.audio_samples.saturating_add(samples);
            if cut_output_pts.is_some_and(|cut| {
                media_time_offset.saturating_add(output) >= cut
            }) {
                break;
            }
            let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                .unwrap_or(output);
            filtered.set_pts(pts);
            let mut audio_trace =
                FrameTrace::new(MEDIA_AUDIO, *trace_source, generation);
            let encode_enter_ns = trace::monotonic_ns();
            audio_encoder.send_frame(Some(&filtered)).map_err(|error| {
                restartable(RestartableError::EncodeDied(error.description()))
            })?;
            let encode_submit_exit_ns = trace::monotonic_ns();
            audio_trace.stage_mut(STAGE_ENCODE).mark(
                encode_enter_ns,
                encode_submit_exit_ns,
            );
            let packet_pts = segment.audio_packet_clock.next_out().max(pts);
            let mut submit_only_trace = Some(audio_trace);
            if let Some(pending) = pending_audio_encode.as_deref_mut() {
                if let Some(trace) = submit_only_trace.take() {
                    stash_pending_audio(pending, telemetry, packet_pts, trace);
                }
            }
            let outcome = drain_encoded_limited(
                *audio_encoder,
                *mux,
                PacketTimestamps::audio(&mut segment.audio_packet_clock, pts, samples),
                usize::MAX,
                DrainBoundary::None,
                &mut spans,
            )?;
            if let Some(trace) = submit_only_trace.take() {
                if outcome.packets_written == 0 {
                    telemetry.record(trace);
                }
            }
            let mut unused_video_pending = BTreeMap::new();
            let mut fallback_audio_pending = BTreeMap::new();
            let pending_audio = match pending_audio_encode.as_deref_mut() {
                Some(pending) => pending,
                None => &mut fallback_audio_pending,
            };
            attribute_packet_spans_split(
                &spans,
                &mut unused_video_pending,
                Some(pending_audio),
                *trace_source,
                generation,
                |pending| {
                    route_pending_trace(
                        pending,
                        telemetry,
                        gpu_timing_queue.as_deref_mut(),
                    )
                },
            );
            if synthetic {
                synthetic_emitted += 1;
            }
        }
    }

    flush_target_pending(targets);

    Ok(())
}

pub(super) fn finish_graceful_tail_if_ok<S: RtmpSession>(
    result: &Result<(), TaskError>,
    targets: &mut DrainTargets<'_, S>,
    segment: &mut SourceSegment,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    if result.is_err() {
        return Ok(());
    }

    drain_source_segment_pipeline(targets, segment, cut_output_pts, media_time_offset)?;

    let video_boundary = if cut_output_pts.is_some() {
        DrainBoundary::StopAtNextKeyframe
    } else {
        DrainBoundary::None
    };
    let mut spans = Vec::new();
    drain_encoder_tail(
        targets.video_encoder,
        targets.mux,
        PacketTimestamps::video(),
        "video",
        video_boundary,
        &mut spans,
    )?;
    trace_drained_spans(targets, &spans, segment.id.get());

    let audio_tail_pts = segment.audio_packet_clock.next_out();
    let mut spans = Vec::new();
    drain_encoder_tail(
        targets.audio_encoder,
        targets.mux,
        PacketTimestamps::audio(
            &mut segment.audio_packet_clock,
            audio_tail_pts,
            AUDIO_TAIL_FRAME_SAMPLES,
        ),
        "audio",
        DrainBoundary::None,
        &mut spans,
    )?;
    trace_drained_spans(targets, &spans, segment.id.get());
    flush_target_pending(targets);
    Ok(())
}

pub(super) fn drain_encoder_tail<S: RtmpSession>(
    encoder: &mut Encoder,
    mux: &mut S,
    clock: PacketTimestamps<'_>,
    stream: &'static str,
    boundary: DrainBoundary,
    spans: &mut Vec<PacketSpan>,
) -> Result<(), TaskError> {
    if !encoder.advertises_encoder_flush() {
        log::info!(
            target: "media",
            "graceful stop: {stream} encoder does not advertise AV_CODEC_CAP_ENCODER_FLUSH; skipping tail drain"
        );
        return Ok(());
    }
    encoder.send_frame(None).map_err(|error| {
        restartable(RestartableError::EncodeDied(error.description()))
    })?;
    drain_encoded_limited(encoder, mux, clock, MAX_TAIL_PACKETS, boundary, spans)?;
    log::info!(target: "media", "graceful stop: {stream} encoder tail drained");
    Ok(())
}
