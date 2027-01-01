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
fn audio_segment_flush_emits_pending_audio_traces() {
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

#[test]
fn trace_base_attaches_srt_transport_and_obs_sei_fields() {
    let packet = Packet::new_with_payload(16, 10, 9, true).expect("packet alloc");
    let transport = strimserver_v2::ffi::srt::SrtRecvTiming {
        first_srctime: 100,
        last_srctime: 200,
        first_pktseq: 3,
        last_pktseq: 4,
        first_msgno: 5,
        last_msgno: 6,
        recv_msgs: 2,
        recv_start_ns: 7,
        recv_end_ns: 8,
    };
    let timing = PacketTiming {
        srt_enter_ns: 1,
        srt_exit_ns: 2,
        srt_wait_ns: 3,
        srt_bytes: 4,
        srt_recv: transport,
        read_enter_ns: 5,
        read_exit_ns: 6,
    };
    let obs = ObsSei {
        session_id: 11,
        frame_id: 22,
        timeline_ns: 33,
        unix_ns: 44,
    };
    let trace = trace_base(
        timing,
        MEDIA_VIDEO,
        SOURCE_LIVE,
        7,
        &packet,
        Some(obs),
    );
    assert_eq!(trace.stages[STAGE_SRT].transport, transport);
    assert_eq!(trace.stages[STAGE_SRT].bytes, 4);
    let fields = trace.obs.expect("obs fields attached");
    assert_eq!(fields.session_id, 11);
    assert_eq!(fields.frame_id, 22);
    assert_eq!(fields.timeline_ns, 33);
    assert_eq!(fields.unix_ns, 44);
    let unix_ns = trace.unix_ns.expect("trace unix anchor present");
    let expected = (i128::from(44u64) - i128::from(unix_ns))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    assert_eq!(fields.clock_offset_ns, expected);

    let without_obs = trace_base(timing, MEDIA_VIDEO, SOURCE_LIVE, 7, &packet, None);
    assert!(without_obs.obs.is_none());
    assert_eq!(without_obs.stages[STAGE_SRT].transport, transport);
}

#[test]
fn matched_frame_records_encode_output_latency_wait_and_residence() {
    let mut submit = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
    submit.stage_mut(STAGE_SRT).mark(40, 50);
    submit.stage_mut(STAGE_ENCODE).mark(100, 150);
    let mut pending = BTreeMap::from([(42, PendingTrace::new(submit))]);
    let spans = [span(42, 777)];
    let mut emitted = Vec::new();
    attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |pending| {
        emitted.push(pending.finish());
    });

    assert_eq!(emitted.len(), 1);
    let trace = &emitted[0];
    assert_eq!(trace.encode_output_ns, Some(210));
    assert_eq!(trace.encode_latency_ns, Some(60));
    assert_eq!(trace.encode_wait_ns, Some(10));
    assert_eq!(trace.residence_ns, Some(190));
    assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 100);
    assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
    assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
    assert_eq!(trace.stages[STAGE_MUX].enter_ns, 220);
    assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
}

#[test]
fn unmatched_packet_records_output_without_submit_latency_or_residence() {
    let spans = [span(42, 10)];
    let mut pending = BTreeMap::new();
    let mut emitted = Vec::new();
    attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |pending| {
        emitted.push(pending.finish());
    });

    assert_eq!(emitted.len(), 1);
    let trace = &emitted[0];
    assert_eq!(trace.encode_output_ns, Some(210));
    assert!(trace.encode_latency_ns.is_none());
    assert!(trace.encode_wait_ns.is_none());
    assert!(trace.residence_ns.is_none());
    assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 160);
    assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
    assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
    assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
}

#[test]
fn flushed_zero_packet_frame_has_no_output_or_residence_timing() {
    let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
    trace.stage_mut(STAGE_SRT).mark(10, 20);
    trace.stage_mut(STAGE_ENCODE).mark(100, 150);
    let mut pending = BTreeMap::from([(42, PendingTrace::new(trace))]);
    let mut emitted = Vec::new();
    flush_pending_map(&mut pending, |pending| emitted.push(pending.finish()));

    assert_eq!(emitted.len(), 1);
    assert!(emitted[0].encode_output_ns.is_none());
    assert!(emitted[0].encode_latency_ns.is_none());
    assert!(emitted[0].encode_wait_ns.is_none());
    assert!(emitted[0].residence_ns.is_none());
    assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
}
