use super::*;

pub(super) fn flush_pending_map<T, F: FnMut(T)>(pending: &mut BTreeMap<i64, T>, mut emit: F) {
    for (_, trace) in std::mem::take(pending) {
        emit(trace);
    }
}

pub(super) fn stash_pending_audio(
    pending: &mut BTreeMap<i64, FrameTrace>,
    telemetry: &strimserver_v2::telemetry::TelemetryHandle,
    packet_pts: i64,
    trace: FrameTrace,
) {
    if pending.len() >= MAX_PENDING_ENCODE_TRACES {
        if let Some((_, oldest)) = pending.pop_first() {
            telemetry.record(oldest);
        }
    }
    pending.insert(packet_pts, trace);
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PacketSpan {
    pub(super) receive_enter_ns: u64,
    pub(super) receive_exit_ns: u64,
    pub(super) write_enter_ns: u64,
    pub(super) write_exit_ns: u64,
    pub(super) pts: i64,
    pub(super) dts: i64,
    pub(super) size: u64,
    pub(super) keyframe: bool,
    pub(super) stream: u8,
}

pub(super) fn apply_packet_output(trace: &mut FrameTrace, span: &PacketSpan) {
    trace.stage_mut(STAGE_MUX).mark(span.write_enter_ns, span.write_exit_ns);
    trace.stages[STAGE_MUX].bytes = span.size;
    trace.stage_mut(STAGE_RTMP).mark(span.write_enter_ns, span.write_exit_ns);
    trace.stages[STAGE_RTMP].bytes = span.size;
    trace.out_bytes = span.size;
    trace.out_stream_index = if span.stream == MEDIA_AUDIO { 1 } else { 0 };
    trace.media = span.stream;
    trace.keyframe = u8::from(span.keyframe);
    trace.pts_us = span.pts;
    trace.dts_us = span.dts;
    if trace.stages[STAGE_SRT].present != 0 {
        trace.residence_ns = Some(
            trace.stages[STAGE_MUX]
                .exit_ns
                .saturating_sub(trace.stages[STAGE_SRT].enter_ns),
        );
    }
}

pub(super) fn standalone_packet_trace(span: &PacketSpan, source: u8, generation: u64) -> FrameTrace {
    let mut trace = FrameTrace::new(span.stream, source, generation);
    trace
        .stage_mut(STAGE_ENCODE)
        .mark(span.receive_enter_ns, span.receive_exit_ns);
    trace.stages[STAGE_ENCODE].wait_ns = span
        .receive_exit_ns
        .saturating_sub(span.receive_enter_ns);
    trace.encode_output_ns = Some(span.receive_exit_ns);
    trace
}

pub(super) fn route_pending_trace(
    pending: PendingTrace,
    telemetry: &strimserver_v2::telemetry::TelemetryHandle,
    gpu_timing_queue: Option<&mut GpuTimingQueue>,
) {
    match gpu_timing_queue {
        Some(queue) if pending.has_gpu_events() => {
            queue.push(pending, trace::monotonic_ns(), &mut |trace| {
                telemetry.record(trace)
            });
        }
        _ => telemetry.record(pending.finish()),
    }
}

pub(super) fn attribute_span(
    span: &PacketSpan,
    matched: Option<PendingTrace>,
    source: u8,
    generation: u64,
) -> PendingTrace {
    let mut pending = match matched {
        Some(mut pending) => {
            let submit_exit_ns = pending.stages[STAGE_ENCODE].exit_ns;
            let encode_enter = pending.stages[STAGE_ENCODE].enter_ns;
            pending.encode_output_ns = Some(span.receive_exit_ns);
            pending.encode_latency_ns =
                Some(span.receive_exit_ns.saturating_sub(submit_exit_ns));
            pending.encode_wait_ns =
                Some(span.receive_enter_ns.saturating_sub(submit_exit_ns));
            pending
                .stage_mut(STAGE_ENCODE)
                .mark(encode_enter, span.receive_exit_ns);
            pending.stages[STAGE_ENCODE].wait_ns = span
                .receive_exit_ns
                .saturating_sub(span.receive_enter_ns);
            pending
        }
        None => PendingTrace::new(standalone_packet_trace(span, source, generation)),
    };
    apply_packet_output(&mut pending, span);
    pending
}

pub(super) fn attribute_packet_spans_split<F: FnMut(PendingTrace)>(
    spans: &[PacketSpan],
    pending_video: &mut BTreeMap<i64, PendingTrace>,
    mut pending_audio: Option<&mut BTreeMap<i64, FrameTrace>>,
    source: u8,
    generation: u64,
    mut emit: F,
) {
    for span in spans {
        if span.stream == MEDIA_AUDIO {
            let matched = pending_audio
                .as_deref_mut()
                .and_then(|audio| audio.remove(&span.pts))
                .map(PendingTrace::new);
            emit(attribute_span(span, matched, source, generation));
        } else {
            let matched = pending_video.remove(&span.pts);
            emit(attribute_span(span, matched, source, generation));
        }
    }
}

pub(super) fn attribute_audio_spans<F: FnMut(PendingTrace)>(
    spans: &[PacketSpan],
    pending_audio: &mut BTreeMap<i64, FrameTrace>,
    source: u8,
    generation: u64,
    mut emit: F,
) {
    for span in spans {
        let matched = pending_audio.remove(&span.pts).map(PendingTrace::new);
        emit(attribute_span(span, matched, source, generation));
    }
}

pub(super) fn trace_drained_spans<S>(
    targets: &mut DrainTargets<'_, S>,
    spans: &[PacketSpan],
    generation: u64,
) {
    let telemetry = targets.telemetry.clone();
    let mut gpu_timing_queue = targets.gpu_timing_queue.as_deref_mut();
    let source = targets.trace_source;
    let mut fallback_video = BTreeMap::new();
    let mut fallback_audio = BTreeMap::new();
    let pending_video = match targets.pending_encode.as_deref_mut() {
        Some(pending) => pending,
        None => &mut fallback_video,
    };
    let pending_audio = match targets.pending_audio_encode.as_deref_mut() {
        Some(pending) => pending,
        None => &mut fallback_audio,
    };
    attribute_packet_spans_split(
        spans,
        pending_video,
        Some(pending_audio),
        source,
        generation,
        |pending| {
            route_pending_trace(
                pending,
                &telemetry,
                gpu_timing_queue.as_deref_mut(),
            )
        },
    );
}

pub(super) fn flush_target_pending<S>(targets: &mut DrainTargets<'_, S>) {
    let telemetry = targets.telemetry.clone();
    let DrainTargets {
        gpu_timing_queue,
        pending_encode,
        pending_audio_encode,
        ..
    } = targets;
    if let Some(pending) = pending_encode.as_deref_mut() {
        flush_pending_map(pending, |pending| {
            route_pending_trace(
                pending,
                &telemetry,
                gpu_timing_queue.as_deref_mut(),
            )
        });
    }
    if let Some(pending) = pending_audio_encode.as_deref_mut() {
        flush_pending_map(pending, |trace| telemetry.record(trace));
    }
}

pub(super) fn trace_base(
    timing: PacketTiming,
    media: u8,
    source: u8,
    generation: u64,
    packet: &Packet,
    obs: Option<ObsSei>,
) -> FrameTrace {
    let mut trace = FrameTrace::new(media, source, generation);
    trace.pts_us = packet.pts();
    trace.dts_us = packet.dts();
    trace.keyframe = u8::from(packet.is_key());
    if timing.read_exit_ns != 0 {
        let srt = trace.stage_mut(STAGE_SRT);
        srt.mark(timing.srt_enter_ns, timing.srt_exit_ns);
        srt.bytes = timing.srt_bytes;
        srt.wait_ns = timing.srt_wait_ns;
        srt.transport = timing.srt_recv;
        let demux = trace.stage_mut(STAGE_DEMUX);
        demux.mark(timing.read_enter_ns, timing.read_exit_ns);
        demux.bytes = packet.size() as u64;
    }
    if let Some(obs) = obs {
        let clock_offset_ns = match trace.unix_ns {
            Some(unix_ns) => {
                let delta = i128::from(obs.unix_ns) - i128::from(unix_ns);
                delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
            }
            None => 0,
        };
        trace.obs = Some(trace::ObsSeiFields {
            session_id: obs.session_id,
            frame_id: obs.frame_id,
            timeline_ns: obs.timeline_ns,
            unix_ns: obs.unix_ns,
            clock_offset_ns,
        });
    }
    trace
}

pub(super) fn trace_source_id(source: SourceId) -> u8 {
    match source {
        SourceId::Live => SOURCE_LIVE,
        SourceId::Offline => SOURCE_OFFLINE,
    }
}

pub(crate) fn apply_forced_idr(frame: &mut Frame, force_idr: &mut bool) {
    if *force_idr {
        frame.set_picture_type(AV_PICTURE_TYPE_I);
        frame.set_key(true);
        *force_idr = false;
    }
}
