use super::*;
use strimserver_v2::ffi::av::gpu::GpuEvent;
use strimserver_v2::media::av::VideoFrame;

struct DecodeStamps {
    enter_ns: u64,
    exit_ns: u64,
    wait_ns: u64,
}

struct DecodedFrames {
    frames: Vec<VideoFrame>,
    stamps: DecodeStamps,
}

enum FrameFlow {
    Continue,
    Stop,
}

fn stamp_decode_filter(trace: &mut FrameTrace, stamps: &DecodeStamps, filter_enter_ns: u64) {
    trace
        .stage_mut(STAGE_DECODE)
        .mark(stamps.enter_ns, stamps.exit_ns);
    trace.stages[STAGE_DECODE].wait_ns = stamps.wait_ns;
    trace
        .stage_mut(STAGE_FILTER)
        .mark(filter_enter_ns, trace::monotonic_ns());
}

impl<S: RtmpSession> MediaRun<'_, S> {
    fn record_gpu_event(&self) -> Option<GpuEvent> {
        self.resources.hw.as_ref().and_then(|hw| hw.record_gpu_event())
    }

    pub(super) fn process_item(&mut self, item: &DemuxedPacket) -> Result<(), TaskError> {
        let media_time_us = packet_media_time_us(&item.packet);
        let time_base = item.packet.time_base();
        let media_time_is_known = time_base.num > 0 && time_base.den > 0;
        let source = item.source().unwrap_or(SourceId::Offline);
        let outcome = match item.kind {
            PacketKind::Video => {
                let obs = strimserver_v2::media::sei::parse_obs_sei_from_hevc_payload(
                    item.packet.payload(),
                    &self.resources.obs_sei_uuid,
                );
                self.process_video(&item.packet, item.timing, source, obs)
            }
            PacketKind::Audio => self.process_audio(&item.packet, item.timing, source),
            PacketKind::Other => Ok(()),
        };
        if media_time_is_known && outcome.is_ok() {
            self.observe_audio_liveness(media_time_us, source)?;
        }
        outcome
    }

    fn observe_audio_liveness(
        &mut self,
        media_time_us: i64,
        source: SourceId,
    ) -> Result<(), TaskError> {
        match self.segment.audio_liveness.observe_media(media_time_us) {
            Liveness::Alive => {
                if self.segment.audio_presence == AudioPresence::Absent {
                    self.fill_silence_to(self.segment.last_video_output, source)?;
                }
                Ok(())
            }
            Liveness::Stalled { silent_for_us } => {
                self.segment.audio_presence = AudioPresence::Absent;
                self.resources.metrics.inc_audio_liveness_stalls();
                log::warn!(
                    target: "media",
                    "audio liveness stalled: no audio frame for {} us of media time",
                    silent_for_us
                );
                self.fill_silence_to(self.segment.last_video_output, source)?;
                if self.segment.audio_stall_recoveries == 0 {
                    return Err(restartable(RestartableError::DecodeDied(format!(
                        "audio stalled for {silent_for_us} us of media time after \
                         {MAX_AUDIO_STALL_RECOVERIES} in-run recoveries"
                    ))));
                }
                self.segment.audio_stall_recoveries -= 1;
                self.recover_audio_stall(silent_for_us)
            }
        }
    }

    pub(super) fn fill_silence_to(
        &mut self,
        target_output_90k: i64,
        source: SourceId,
    ) -> Result<(), TaskError> {
        if self.segment.audio_presence == AudioPresence::Present {
            return Ok(());
        }
        self.emit_silence_until(target_output_90k, source)
    }

    fn emit_silence_until(
        &mut self,
        target_output_90k: i64,
        source: SourceId,
    ) -> Result<(), TaskError> {
        let generator = SilenceGenerator::new();
        let mut emitted = 0usize;
        while self.segment.timeline.next_audio_out() < target_output_90k
            && emitted < MAX_SILENCE_FRAMES_PER_OBSERVATION
        {
            let frame = generator.next_frame().map_err(|error| {
                restartable(RestartableError::EncodeDied(error.description()))
            })?;
            let trace = FrameTrace::new(
                MEDIA_AUDIO,
                trace_source_id(source),
                self.segment.id.get(),
            );
            if let FrameEmit::AtBoundary =
                self.emit_pcm_frame(frame, AAC_FRAME_SAMPLES as i64, trace)?
            {
                break;
            }
            emitted += 1;
        }
        Ok(())
    }

    fn fill_audio_source_gap(&mut self, gap_90k: i64) {
        self.segment.audio_samples = self
            .segment
            .audio_samples
            .saturating_add(OutputTimeline::audio_samples_for_output(gap_90k));
    }

    fn recover_audio_stall(&mut self, silent_for_us: i64) -> Result<(), TaskError> {
        self.segment
            .start_source_segment(self.resources, SourceTransition::AudioStallRecovery)
            .map_err(|error| {
                restartable(RestartableError::DecodeDied(format!(
                    "audio stall recovery source segment: {error}"
                )))
            })?;
        log::warn!(
            target: "media",
            "audio stall recovery: resetting source segment after {} us without audio ({}) attempts left",
            silent_for_us,
            self.segment.audio_stall_recoveries
        );
        Ok(())
    }

    pub(super) fn process_audio(
        &mut self,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
    ) -> Result<(), TaskError> {
        let media_time_us = packet_media_time_us(packet);
        let time_base = packet.time_base();
        if time_base.num > 0 && time_base.den > 0 {
            let gap_90k = self
                .segment
                .timeline
                .audio_source_gap_output_90k(media_time_us, AAC_FRAME_SAMPLES as i64);
            if gap_90k > 0 {
                self.fill_audio_source_gap(gap_90k);
            }
        }
        let decode = self.audio_send_packet(packet, timing, source, media_time_us)?;
        while let Some(frame) = self.audio_next_decoded_frame(media_time_us)? {
            let filter_enter_ns = trace::monotonic_ns();
            match self.audio_emit_frame(
                frame,
                packet,
                timing,
                source,
                decode,
                filter_enter_ns,
                media_time_us,
            )? {
                FrameEmit::Continue => {}
                FrameEmit::StopPacket => return Ok(()),
                FrameEmit::AtBoundary => return Ok(()),
            }
        }
        Ok(())
    }

    pub(super) fn audio_send_packet(
        &mut self,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        media_time_us: i64,
    ) -> Result<DecodeSpan, TaskError> {
        let source = trace_source_id(source);
        let decode_enter_ns = trace::monotonic_ns();
        let send_result = self.resources.source.audio_decoder.send_packet(packet);
        let decode_exit_ns = trace::monotonic_ns();
        if let Err(error) = send_result {
            if error.code != AVERROR_EAGAIN {
                self.resources.metrics.inc_audio_frames_dropped("decode");
                let mut failed =
                    trace_base(
                        timing,
                        MEDIA_AUDIO,
                        source,
                        self.segment.id.get(),
                        packet,
                        None,
                    );
                failed
                    .stage_mut(STAGE_DECODE)
                    .mark(decode_enter_ns, decode_exit_ns);
                failed.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
                self.resources.telemetry.record(failed);
                tolerate_audio_decode_error(
                    &mut self.segment.audio_tracker,
                    media_time_us,
                    "send_packet",
                    &error.description(),
                )?;
            }
        }
        Ok(DecodeSpan {
            enter_ns: decode_enter_ns,
            exit_ns: decode_exit_ns,
        })
    }

    pub(super) fn audio_next_decoded_frame(
        &mut self,
        media_time_us: i64,
    ) -> Result<Option<Frame>, TaskError> {
        match self.resources.source.audio_decoder.receive_frame() {
            Ok(Some(frame)) => {
                self.segment.audio_tracker.record_success();
                self.segment.audio_liveness.note_frame(media_time_us);
                self.segment.audio_presence = AudioPresence::Present;
                self.segment.audio_stall_recoveries = MAX_AUDIO_STALL_RECOVERIES;
                Ok(Some(frame))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                if error.code == AVERROR_EAGAIN || error.code == AVERROR_EOF {
                    return Ok(None);
                }
                self.resources.metrics.inc_audio_frames_dropped("decode");
                tolerate_audio_decode_error(
                    &mut self.segment.audio_tracker,
                    media_time_us,
                    "receive_frame",
                    &error.description(),
                )?;
                Ok(None)
            }
        }
    }

    pub(super) fn audio_emit_frame(
        &mut self,
        mut frame: Frame,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        decode: DecodeSpan,
        filter_enter_ns: u64,
        media_time_us: i64,
    ) -> Result<FrameEmit, TaskError> {
        if let Err(error) = self.resources.source.audio_filter.push_frame(&mut frame) {
            self.resources.metrics.inc_audio_frames_dropped("filter");
            tolerate_audio_decode_error(
                &mut self.segment.audio_tracker,
                media_time_us,
                "filter push_frame",
                &error.description(),
            )?;
            return Ok(FrameEmit::StopPacket);
        }
        loop {
            let pulled = self.resources.source.audio_filter.pull_frame();
            match pulled {
                Ok(Some(filtered)) => {
                    let samples = filtered.nb_samples().max(0) as i64;
                    if let FrameEmit::AtBoundary = self.audio_emit_filtered(
                        filtered,
                        samples,
                        packet,
                        timing,
                        source,
                        decode,
                        filter_enter_ns,
                        media_time_us,
                    )? {
                        return Ok(FrameEmit::AtBoundary);
                    }
                }
                Ok(None) => return Ok(FrameEmit::Continue),
                Err(error) => {
                    self.resources.metrics.inc_audio_frames_dropped("filter");
                    tolerate_audio_decode_error(
                        &mut self.segment.audio_tracker,
                        media_time_us,
                        "filter pull_frame",
                        &error.description(),
                    )?;
                    return Ok(FrameEmit::Continue);
                }
            }
        }
    }

    pub(super) fn audio_emit_filtered(
        &mut self,
        filtered: Frame,
        samples: i64,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        decode: DecodeSpan,
        filter_enter_ns: u64,
        _media_time_us: i64,
    ) -> Result<FrameEmit, TaskError> {
        let mut audio_trace = trace_base(
            timing,
            MEDIA_AUDIO,
            trace_source_id(source),
            self.segment.id.get(),
            packet,
            None,
        );
        audio_trace
            .stage_mut(STAGE_DECODE)
            .mark(decode.enter_ns, decode.exit_ns);
        audio_trace
            .stage_mut(STAGE_FILTER)
            .mark(filter_enter_ns, trace::monotonic_ns());
        self.emit_pcm_frame(filtered, samples, audio_trace)
    }

    fn emit_pcm_frame(
        &mut self,
        mut frame: Frame,
        samples: i64,
        mut audio_trace: FrameTrace,
    ) -> Result<FrameEmit, TaskError> {
        let output = self
            .segment
            .timeline
            .audio_output_from_samples(self.segment.audio_samples, samples);
        self.segment.audio_samples = self.segment.audio_samples.saturating_add(samples);
        if self
            .timer
            .tail_cut_pts()
            .is_some_and(|cut| self.timer.offset.saturating_add(output) >= cut)
        {
            return Ok(FrameEmit::AtBoundary);
        }
        let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE).unwrap_or(output);
        frame.set_pts(pts);
        let encode_enter_ns = trace::monotonic_ns();
        self.resources
            .audio_encoder
            .send_frame(Some(&frame))
            .map_err(|error| {
                restartable(RestartableError::EncodeDied(error.description()))
            })?;
        let encode_submit_exit_ns = trace::monotonic_ns();
        self.resources.metrics.inc_audio_frames_encoded();
        audio_trace
            .stage_mut(STAGE_ENCODE)
            .mark(encode_enter_ns, encode_submit_exit_ns);
        let packet_pts = self.segment.audio_packet_clock.next_out().max(pts);
        let trace_source = audio_trace.source;
        stash_pending_audio(
            &mut self.resources.pending_audio_encode,
            &self.resources.telemetry,
            packet_pts,
            audio_trace,
        );
        drain_encoded_limited(
            &mut self.resources.audio_encoder,
            self.mux,
            PacketTimestamps::audio(&mut self.segment.audio_packet_clock, pts, samples),
            usize::MAX,
            DrainBoundary::None,
            &mut *self.packet_spans,
        )?;
        let telemetry = &self.resources.telemetry;
        let gpu_timing_queue = &mut self.resources.gpu_timing_queue;
        attribute_audio_spans(
            self.packet_spans.as_slice(),
            &mut self.resources.pending_audio_encode,
            trace_source,
            self.segment.id.get(),
            |pending| {
                route_pending_trace(
                    pending,
                    telemetry,
                    Some(gpu_timing_queue),
                )
            },
        );
        Ok(FrameEmit::Continue)
    }

    fn decode_video_frames(
        &mut self,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        obs: Option<ObsSei>,
    ) -> Result<DecodedFrames, TaskError> {
        let source_id = source;
        let source_label = match source_id {
            SourceId::Live => "live",
            SourceId::Offline => "offline",
        };
        let decode_errors_before = self.segment.video_tracker.total_errors();
        let mut frames = Vec::new();
        let mut decode_timing = DecodeTiming::default();
        let action = decode_packet_timed(
            &mut self.resources.source.video_decoder,
            packet,
            source_id,
            self.segment.id.get(),
            &mut self.segment.video_tracker,
            &mut frames,
            &mut decode_timing,
            &mut trace::monotonic_ns,
        );
        let stamps = DecodeStamps {
            enter_ns: decode_timing.decode_enter_ns(),
            exit_ns: decode_timing.decode_exit_ns(),
            wait_ns: decode_timing.wait_ns(),
        };
        let decode_errors = self
            .segment
            .video_tracker
            .total_errors()
            .saturating_sub(decode_errors_before);
        for _ in 0..decode_errors {
            self.resources
                .metrics
                .inc_video_frames_dropped("decode", "decode-error");
            let mut failed = trace_base(
                timing,
                MEDIA_VIDEO,
                trace_source_id(source),
                self.segment.id.get(),
                packet,
                obs,
            );
            failed
                .stage_mut(STAGE_DECODE)
                .mark(stamps.enter_ns, stamps.exit_ns);
            failed.stages[STAGE_DECODE].wait_ns = stamps.wait_ns;
            failed.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
            self.resources.telemetry.record(failed);
        }
        if action == DecodeAction::Restart {
            self.resources.metrics.inc_video_decode_errors(source_label);
            return Err(restartable(RestartableError::DecodeDied(
                "decode error window exceeded".to_owned(),
            )));
        }
        for _ in &frames {
            self.resources
                .metrics
                .inc_video_frames_decoded(source_label);
        }
        Ok(DecodedFrames { frames, stamps })
    }

    fn push_frame_to_filter(
        &mut self,
        mut frame: VideoFrame,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        stamps: &DecodeStamps,
        filter_enter_ns: u64,
        obs: Option<ObsSei>,
    ) -> Result<(), TaskError> {
        self.resources
            .source
            .video_filter
            .push_frame(frame.frame_mut())
            .map_err(|error| {
                self.resources
                    .metrics
                    .inc_video_frames_dropped("filter", "filter-error");
                let mut failed = trace_base(
                    timing,
                    MEDIA_VIDEO,
                    trace_source_id(source),
                    self.segment.id.get(),
                    packet,
                    obs,
                );
                stamp_decode_filter(&mut failed, stamps, filter_enter_ns);
                failed.mark_drop(STAGE_FILTER, DROP_FILTER_ERROR);
                self.resources.telemetry.record(failed);
                restartable(RestartableError::DecodeDied(error.description()))
            })
    }

    fn process_filtered_frame(
        &mut self,
        mut filtered: Frame,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        stamps: &DecodeStamps,
        filter_enter_ns: u64,
        filter_gpu_start: &mut Option<GpuEvent>,
        obs: Option<ObsSei>,
    ) -> Result<FrameFlow, TaskError> {
        let input =
            rescale(filtered.pts(), self.segment.video_sink_tb, OUTPUT_90K).unwrap_or(0);
        let output = self.segment.timeline.video_output_from_source_pts(input);
        self.segment.last_video_output = output;
        let frame_is_key = filtered.is_key() || self.segment.force_idr;
        let gate = self
            .timer
            .before_submit(self.timer.media_pts(output), frame_is_key);
        if gate == VideoGate::StopBeforeSubmit {
            drop(filter_gpu_start.take());
            let mut failed = trace_base(
                timing,
                MEDIA_VIDEO,
                trace_source_id(source),
                self.segment.id.get(),
                packet,
                obs,
            );
            stamp_decode_filter(&mut failed, stamps, filter_enter_ns);
            failed.mark_drop(STAGE_ENCODE, DROP_BOUNDARY);
            self.resources.telemetry.record(failed);
            return Ok(FrameFlow::Stop);
        }
        let boundary = if gate == VideoGate::SubmitBoundary {
            DrainBoundary::StopAtNextKeyframe
        } else {
            DrainBoundary::None
        };
        let mut frame_trace = trace_base(
            timing,
            MEDIA_VIDEO,
            trace_source_id(source),
            self.segment.id.get(),
            packet,
            obs,
        );
        stamp_decode_filter(&mut frame_trace, stamps, filter_enter_ns);
        let mut pending = PendingTrace::new(frame_trace);
        if let Some(start) = filter_gpu_start.take() {
            pending.set_filter_gpu_start(Some(start));
            pending.set_filter_gpu_end(self.record_gpu_event());
        }
        if self.pace_video(output) {
            return Ok(FrameFlow::Stop);
        }
        let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE).unwrap_or(output);
        filtered.set_pts(pts);
        if self.segment.force_idr {
            self.resources.metrics.inc_force_idr("reconnect");
        }
        apply_forced_idr(&mut filtered, &mut self.segment.force_idr);
        let encode_enter_ns = trace::monotonic_ns();
        pending.set_encode_gpu_start(self.record_gpu_event());
        self.resources
            .video_encoder
            .send_frame(Some(&filtered))
            .map_err(|error| {
                restartable(RestartableError::EncodeDied(error.description()))
            })?;
        let encode_submit_exit_ns = trace::monotonic_ns();
        self.resources.metrics.inc_video_frames_encoded();
        pending
            .stage_mut(STAGE_ENCODE)
            .mark(encode_enter_ns, encode_submit_exit_ns);
        pending.set_encode_gpu_end(self.record_gpu_event());
        self.resources.stash_pending_encode(pts, pending);
        if self.drain_video_encoder(boundary, source)? {
            self.timer.note_boundary();
            return Ok(FrameFlow::Stop);
        }
        Ok(FrameFlow::Continue)
    }

    fn pace_video(&mut self, output: i64) -> bool {
        match self.pacer.pace(output, self.cancelled) {
            PaceResult::Cancelled { .. } => return true,
            PaceResult::Behind { lag, warned: true } => log::warn!(
                target: "media",
                "offline pacing is behind real time by {} ms; not sleeping",
                lag.as_millis()
            ),
            PaceResult::Reanchored { requested } => log::warn!(
                target: "media",
                "offline pacing re-anchored: a {} ms wait exceeded the sanity bound",
                requested.as_millis()
            ),
            PaceResult::NotPaced
            | PaceResult::OnTime
            | PaceResult::Anchored
            | PaceResult::Slept(_)
            | PaceResult::Behind { warned: false, .. } => {}
        }
        false
    }

    fn drain_video_encoder(
        &mut self,
        boundary: DrainBoundary,
        source: SourceId,
    ) -> Result<bool, TaskError> {
        let before = self.resources.video_encoder.video_ledger_counters();
        let outcome = drain_encoded_limited(
            &mut self.resources.video_encoder,
            self.mux,
            PacketTimestamps::video(),
            usize::MAX,
            boundary,
            &mut *self.packet_spans,
        )?;
        let telemetry = &self.resources.telemetry;
        let gpu_timing_queue = &mut self.resources.gpu_timing_queue;
        attribute_packet_spans_split(
            self.packet_spans.as_slice(),
            &mut self.resources.pending_encode,
            None,
            trace_source_id(source),
            self.segment.id.get(),
            |pending| {
                route_pending_trace(
                    pending,
                    telemetry,
                    Some(gpu_timing_queue),
                )
            },
        );
        let after = self.resources.video_encoder.video_ledger_counters();
        let ledger_dropped = (after
            .dropped_empty
            .saturating_sub(before.dropped_empty)
            + after
                .dropped_duplicate
                .saturating_sub(before.dropped_duplicate)
            + after
                .dropped_stale
                .saturating_sub(before.dropped_stale)
            + after.expired.saturating_sub(before.expired)) as u64;
        if ledger_dropped > 0 {
            self.resources.metrics.add_video_frames_dropped(
                "encoder",
                "ledger",
                ledger_dropped,
            );
        }
        if outcome.request_idr {
            self.resources.metrics.inc_drop_windows();
            self.segment.force_idr = true;
        }
        Ok(outcome.boundary_keyframe)
    }

    pub(super) fn process_video(
        &mut self,
        packet: &Packet,
        timing: PacketTiming,
        source: SourceId,
        obs: Option<ObsSei>,
    ) -> Result<(), TaskError> {
        let DecodedFrames { frames, stamps } =
            self.decode_video_frames(packet, timing, source, obs)?;
        for frame in frames {
            let filter_enter_ns = trace::monotonic_ns();
            let mut filter_gpu_start = self.record_gpu_event();
            self.push_frame_to_filter(
                frame,
                packet,
                timing,
                source,
                &stamps,
                filter_enter_ns,
                obs,
            )?;
            loop {
                match self.resources.source.video_filter.pull_frame() {
                    Ok(Some(filtered)) => {
                        match self.process_filtered_frame(
                            filtered,
                            packet,
                            timing,
                            source,
                            &stamps,
                            filter_enter_ns,
                            &mut filter_gpu_start,
                            obs,
                        )? {
                            FrameFlow::Continue => {}
                            FrameFlow::Stop => return Ok(()),
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        self.resources
                            .metrics
                            .inc_video_frames_dropped("filter", "filter-error");
                        return Err(restartable(RestartableError::DecodeDied(
                            error.description(),
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
