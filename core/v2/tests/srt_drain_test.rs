//! D120: an accepted SRT publisher is continuously drained while egress is
//! stopped, then the same connection is handed to the media consumer.
//!
//! The real libsrt test drives the production listener path
//! (`run_srt_listener` → `InputDemuxer::open_srt` → `SessionSource`); the fake
//! tests exercise override and bounded shutdown deterministically.

use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use strimserver_v2::ffi::srt::{
    srt_close, srt_connect, srt_create_socket, srt_sendmsg2, srt_setsockflag, sockaddr_in,
    SrtListener, SRTT_LIVE, SRTO_LATENCY, SRTO_PASSPHRASE, SRTO_PBKEYLEN, SRTO_SNDTIMEO,
    SRTO_STREAMID, SRTO_TRANSTYPE, SRT_INVALID_SOCK,
};
use strimserver_v2::ffi::av::{
    AVFMT_FLAG_DISCARD_CORRUPT, AVFMT_FLAG_GENPTS, AVFMT_FLAG_NOBUFFER,
};
use strimserver_v2::media::av::{InputDemuxer, Packet};
use strimserver_v2::media::demux::{DemuxError, DemuxedPacket, PacketKind};
use strimserver_v2::media::ingest_srt::{ListenerConfig, PBKEYLEN, SEND_TIMEOUT_MS};
use strimserver_v2::media::session_source::{
    run_srt_listener, DrainSource, HandoffGuard, ListenerObserver, LiveReadEnd, LiveSession,
    LiveSessionGuard, SessionSource,
};

const PASSPHRASE: &str = "test-passphrase";
const INGEST_TS: &[u8] = include_bytes!("data/ingest_fixture.ts");
/// More than libsrt's default `SRTO_FC` flow-control window (~25600 packets),
/// not just its 8192-packet receive buffer. Below the flow window the sender
/// never blocks, so a parked/undrained session still lets this test pass; above
/// it the sender stalls unless production keeps draining (D121).
const BACKLOG_PACKETS: usize = 60_000;
const SEND_CHUNK: usize = 1_024;

fn free_port() -> u16 {
    let probe = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral probe");
    probe.local_addr().expect("local addr").port()
}

fn listener(port: u16) -> SrtListener {
    let config = ListenerConfig::new(port, 200, PASSPHRASE).expect("valid listener config");
    SrtListener::bind(&config).expect("real libsrt listener binds")
}

unsafe fn set_int(socket: i32, option: i32, value: i32) {
    // SAFETY: `value` is a live i32 and `socket` is an owned SRT socket.
    let rc = unsafe {
        srt_setsockflag(
            socket,
            option,
            (&value as *const i32).cast(),
            size_of::<i32>() as i32,
        )
    };
    assert_eq!(rc, 0, "srt_setsockflag({option}) failed");
}

unsafe fn set_str(socket: i32, option: i32, value: &str) {
    // SAFETY: the bytes outlive the call; SRT copies them.
    let rc = unsafe {
        srt_setsockflag(socket, option, value.as_ptr().cast(), value.len() as i32)
    };
    assert_eq!(rc, 0, "srt_setsockflag({option}) failed");
}

struct SenderResult {
    sent: usize,
    failed: bool,
}

/// Stream repeated MPEG-TS bytes until `stop`, recording send failures.
fn streaming_client(
    port: u16,
    stop: Arc<AtomicBool>,
    sent_target: usize,
    reached_target: Arc<AtomicBool>,
) -> SenderResult {
    streaming_client_observed(
        port,
        stop,
        sent_target,
        reached_target,
        Arc::new(AtomicUsize::new(0)),
    )
}

/// Like [`streaming_client`], also publishing the live sent count so a test can
/// prove an already-connected publisher keeps streaming through an egress
/// boundary (D132).
fn streaming_client_observed(
    port: u16,
    stop: Arc<AtomicBool>,
    sent_target: usize,
    reached_target: Arc<AtomicBool>,
    sent_counter: Arc<AtomicUsize>,
) -> SenderResult {
    let mut sent = 0usize;
    let mut failed = false;
    // SAFETY: SRT sockets are created and closed on this thread.
    unsafe {
        let socket = srt_create_socket();
        assert_ne!(socket, SRT_INVALID_SOCK, "srt_create_socket failed");
        set_int(socket, SRTO_TRANSTYPE, SRTT_LIVE);
        set_int(socket, SRTO_LATENCY, 200);
        set_int(socket, SRTO_PBKEYLEN, PBKEYLEN);
        set_int(socket, SRTO_SNDTIMEO, SEND_TIMEOUT_MS);
        set_str(socket, SRTO_PASSPHRASE, PASSPHRASE);
        set_str(socket, SRTO_STREAMID, "publish:ingress0");

        let addr = sockaddr_in::from_socket_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        let rc = srt_connect(
            socket,
            (&addr as *const sockaddr_in).cast(),
            size_of::<sockaddr_in>() as i32,
        );
        if rc < 0 {
            srt_close(socket);
            return SenderResult {
                sent,
                failed: true,
            };
        }

        let mut offset = 0usize;
        while !stop.load(Ordering::Acquire) {
            let end = (offset + SEND_CHUNK).min(INGEST_TS.len());
            let chunk = &INGEST_TS[offset..end];
            offset = if end == INGEST_TS.len() { 0 } else { end };
            let rc = srt_sendmsg2(
                socket,
                chunk.as_ptr().cast(),
                chunk.len() as i32,
                std::ptr::null_mut(),
            );
            if rc < 0 {
                failed = true;
                break;
            }
            sent += 1;
            sent_counter.fetch_add(1, Ordering::AcqRel);
            if sent >= sent_target {
                reached_target.store(true, Ordering::Release);
            }
            // Approximate a real publisher's pacing so the unbounded test
            // loop cannot outrun the receiver's flow-control window and turn a
            // healthy connection into a send timeout.
            if sent % 16 == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        srt_close(socket);
    }
    SenderResult { sent, failed }
}

/// Start sending fixture bytes on an already-connected SRT socket.
///
/// Used to release a publisher whose probe was deliberately kept silent, so
/// its probe can complete *after* a newer publisher has been installed.
fn send_fixture_bytes(socket: i32, chunks: usize, delay: Duration) -> usize {
    let mut sent = 0usize;
    let mut offset = 0usize;
    for _ in 0..chunks {
        let end = (offset + SEND_CHUNK).min(INGEST_TS.len());
        let chunk = &INGEST_TS[offset..end];
        offset = if end == INGEST_TS.len() { 0 } else { end };
        // SAFETY: `socket` is a live SRT socket owned by the caller.
        let rc = unsafe {
            srt_sendmsg2(socket, chunk.as_ptr().cast(), chunk.len() as i32, std::ptr::null_mut())
        };
        if rc < 0 {
            break;
        }
        sent += 1;
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
    sent
}

fn wait_for<F: Fn() -> bool>(timeout: Duration, condition: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    condition()
}

#[test]
fn live_publisher_is_drained_then_handed_off_without_reconnect() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let listener_cancel = Arc::new(AtomicBool::new(false));
    let listener_thread = {
        let source = source.clone();
        let cancel = listener_cancel.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_millis(5_000),
                Duration::from_secs(2),
                None,
            )
        })
    };

    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        std::thread::spawn(move || {
            streaming_client(port, stop, BACKLOG_PACKETS, reached_target)
        })
    };

    assert!(
        wait_for(Duration::from_secs(10), || source.len() == 1),
        "the accepted publisher must be installed in the drain source"
    );
    // More than libsrt's flow-control window must flow while egress is
    // stopped. If the listener parked the raw session, the sender blocks and
    // this bound expires (D121).
    assert!(
        wait_for(Duration::from_secs(20), || reached_target.load(Ordering::Acquire)),
        "the publisher must stream past the SRT buffer while egress is stopped"
    );

    // Egress starts: hand off the already-open, continuously drained demuxer.
    let media_cancel = Arc::new(AtomicBool::new(false));
    let mut demux = source
        .take(media_cancel, Duration::from_secs(5))
        .expect("the drained session must hand off to the media consumer");

    // D128: the SRT custom-IO open must carry the same input `fflags` as the
    // generic open and `core/transcode.sh`.
    let input_flags = demux.input_flags();
    assert_ne!(input_flags & AVFMT_FLAG_NOBUFFER, 0, "SRT nobuffer missing");
    assert_ne!(
        input_flags & AVFMT_FLAG_DISCARD_CORRUPT,
        0,
        "SRT discardcorrupt missing"
    );
    assert_ne!(input_flags & AVFMT_FLAG_GENPTS, 0, "SRT genpts missing");

    // Consume for a fixed window while the publisher keeps streaming. An
    // undrained handoff hits the 8192-packet backlog and libsrt's sequence
    // discrepancy inside this window; a drained one simply keeps reading.
    let mut packets = 0usize;
    let read_until = Instant::now() + Duration::from_millis(1_500);
    while Instant::now() < read_until {
        match demux.next_packet() {
            Ok(Some(_)) => packets += 1,
            Ok(None) => break,
            Err(error) => panic!("handoff must not see a sequence gap: {error}"),
        }
    }
    assert!(
        packets > 0,
        "the handed-off connection must keep producing packets"
    );

    stop.store(true, Ordering::Release);
    let result = sender.join().expect("sender thread exits");
    assert!(
        !result.failed,
        "the publisher connection must stay valid across handoff (sent={})",
        result.sent
    );

    drop(demux);
    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
    source.shutdown(Duration::from_secs(2));
}

/// D132: ending egress returns the live demuxer to the listener-owned drain on
/// the SAME SRT connection. The publisher must keep streaming past the SRT
/// flow window while egress is stopped, and a restart must reuse the session
/// without the sender reconnecting.
#[test]
fn live_publisher_survives_egress_end_and_resumes_on_the_same_connection() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let listener_cancel = Arc::new(AtomicBool::new(false));
    let listener_thread = {
        let source = source.clone();
        let cancel = listener_cancel.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_millis(5_000),
                Duration::from_secs(2),
                None,
            )
        })
    };

    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sent_counter = Arc::new(AtomicUsize::new(0));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        let sent_counter = sent_counter.clone();
        std::thread::spawn(move || {
            streaming_client_observed(
                port,
                stop,
                BACKLOG_PACKETS,
                reached_target,
                sent_counter,
            )
        })
    };

    assert!(
        wait_for(Duration::from_secs(10), || source.len() == 1),
        "the accepted publisher must be installed in the drain source"
    );
    assert!(
        wait_for(Duration::from_secs(20), || reached_target.load(Ordering::Acquire)),
        "the publisher must stream past the SRT buffer while egress is stopped"
    );

    // Egress starts: claim the already-drained demuxer.
    let (mut demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the drained session must hand off to the media consumer");
    let mut packets = 0usize;
    let read_until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < read_until {
        match demux.next_packet() {
            Ok(Some(_)) => packets += 1,
            Ok(None) => break,
            Err(error) => panic!("handoff must not see a sequence gap: {error}"),
        }
    }
    assert!(packets > 0, "the handed-off connection must produce packets");

    // Egress ends: return the SAME demuxer to the listener-owned Discard drain
    // with a fresh cancel flag; it must NOT be dropped/closed.
    let after_return = sent_counter.load(Ordering::Acquire);
    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, sequence));
    live.return_to_drain();
    assert!(
        !live.is_live(),
        "the end-of-run seam must transfer ownership out of the media task"
    );
    assert!(
        wait_for(Duration::from_secs(5), || source.len() == 1),
        "the current publisher must be retained, not rejected as stale"
    );

    // While egress is stopped the returned session must keep draining. The
    // sender proves it by pushing more than the SRT flow window again with no
    // reconnect; a closed socket would fail the send immediately.
    assert!(
        wait_for(Duration::from_secs(20), || {
            sent_counter.load(Ordering::Acquire) > after_return + BACKLOG_PACKETS
        }),
        "the retained publisher must keep streaming past the SRT flow window while egress is stopped"
    );

    // Egress restarts: the same accepted session hands off again.
    let (mut resumed, resumed_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the retained session must hand off again");
    assert_eq!(
        resumed_sequence, sequence,
        "the restarted egress must reuse the same accepted publisher"
    );
    let mut resumed_packets = 0usize;
    let read_until = Instant::now() + Duration::from_millis(1_000);
    while Instant::now() < read_until {
        match resumed.next_packet() {
            Ok(Some(_)) => resumed_packets += 1,
            Ok(None) => break,
            Err(error) => panic!("the retained session must stay healthy: {error}"),
        }
    }
    assert!(
        resumed_packets > 0,
        "the same publisher connection must keep delivering packets after restart"
    );

    stop.store(true, Ordering::Release);
    let result = sender.join().expect("sender thread exits");
    assert!(
        !result.failed,
        "the publisher must never reconnect or fail across egress end/restart (sent={})",
        result.sent
    );

    drop(resumed);
    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
    source.shutdown(Duration::from_secs(2));
}

/// D134: a live read interrupted by the media task's cancellation flag is a
/// graceful egress stop, not publisher loss. The same open connection must be
/// retained and reusable.
#[test]
fn cancelled_live_read_is_graceful_and_retains_the_publisher() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let listener_cancel = Arc::new(AtomicBool::new(false));
    let listener_thread = {
        let source = source.clone();
        let cancel = listener_cancel.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_millis(5_000),
                Duration::from_secs(2),
                None,
            )
        })
    };

    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        std::thread::spawn(move || streaming_client(port, stop, BACKLOG_PACKETS, reached_target))
    };
    assert!(
        wait_for(Duration::from_secs(10), || source.len() == 1),
        "the accepted publisher must be installed"
    );

    // The media task claims the live demuxer, installing its shutdown token.
    let media_cancel = Arc::new(AtomicBool::new(false));
    let (mut demux, sequence) = source
        .take_with_sequence(media_cancel.clone(), Duration::from_secs(5))
        .expect("the publisher must hand off");

    // StopEgress sets the same flag the live demuxer observes.
    media_cancel.store(true, Ordering::Release);

    // A read that observes cancellation surfaces as Err (Cancelled ->
    // AVERROR_EIO), never Ok(None).
    let mut read_error = None;
    for _ in 0..10_000 {
        match demux.next_packet() {
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(error) => {
                read_error = Some(error);
                break;
            }
        }
    }
    assert!(
        read_error.is_some(),
        "a cancelled live read must surface as an error, not end-of-stream"
    );

    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, sequence));
    assert_eq!(
        live.end_read_on_error(&media_cancel),
        LiveReadEnd::GracefulStop,
        "cancellation must classify the read as a graceful stop"
    );
    assert!(
        live.is_live() && live.session_mut().map(|session| session.sequence()) == Some(sequence),
        "a graceful stop must retain the live demuxer and its accept sequence"
    );

    // End of run: the same seam production uses re-arms the Discard drain.
    live.return_to_drain();
    assert!(!live.is_live());
    assert!(
        wait_for(Duration::from_secs(5), || source.len() == 1),
        "the graceful stop must retain the publisher in the drain"
    );

    // A later egress start reuses the same accepted connection.
    let (mut resumed, resumed_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the retained publisher must hand off again");
    assert_eq!(
        resumed_sequence, sequence,
        "the restarted egress must reuse the same accepted publisher"
    );
    let read_until = Instant::now() + Duration::from_millis(1_000);
    let mut packets = 0usize;
    while Instant::now() < read_until {
        match resumed.next_packet() {
            Ok(Some(_)) => packets += 1,
            Ok(None) => break,
            Err(error) => panic!("the retained publisher must stay healthy: {error}"),
        }
    }
    assert!(packets > 0, "the retained connection must produce packets");

    stop.store(true, Ordering::Release);
    let result = sender.join().expect("sender thread exits");
    assert!(
        !result.failed,
        "the publisher must never reconnect across a cancelled read (sent={})",
        result.sent
    );

    drop(resumed);
    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
    source.shutdown(Duration::from_secs(2));
}

/// D134: the handoff can complete after the stop token was set (take began
/// before cancellation). The already-cancelled source must still be retained.
#[test]
fn handoff_completed_after_cancellation_retains_the_publisher() {
    let source: Arc<SessionSource<GatedSource>> = Arc::new(SessionSource::new());
    let gate = Gate::new();
    source
        .offer(
            GatedSource {
                id: 9,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                gate: gate.clone(),
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("drain worker spawns");
    assert!(
        wait_for(Duration::from_secs(2), || gate.entered.load(Ordering::Acquire) >= 1),
        "the worker must block in its read"
    );

    let media_cancel = Arc::new(AtomicBool::new(false));
    let taker = {
        let source = source.clone();
        let media_cancel = media_cancel.clone();
        std::thread::spawn(move || {
            source.take_with_sequence(media_cancel, Duration::from_secs(3))
        })
    };
    assert!(
        wait_for(Duration::from_secs(2), || source.handoff_requested()),
        "the handoff must begin before cancellation"
    );

    // Cancellation lands while take is waiting; the handoff then completes
    // with an already-set token installed on the source.
    media_cancel.store(true, Ordering::Release);
    gate.release();
    let (demux, sequence) = taker
        .join()
        .expect("take thread exits")
        .expect("the handoff must complete across cancellation");

    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, sequence));
    assert_eq!(
        live.end_read_on_error(&media_cancel),
        LiveReadEnd::GracefulStop,
        "an already-cancelled handoff is still a graceful stop"
    );
    assert!(live.is_live(), "the cancelled handoff must be retained");

    live.return_to_drain();
    assert!(
        wait_for(Duration::from_secs(2), || source.len() == 1),
        "the cancelled handoff must return to the drain"
    );

    let (winner, winner_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the retained publisher must be reusable");
    assert_eq!(winner_sequence, sequence);
    assert_eq!(winner.id, 9);
    drop(winner);
    source.shutdown(Duration::from_secs(1));
}

/// D135: a local validate/install/reset failure after a handoff must retain the
/// publisher in the Discard drain instead of dropping and closing it. The
/// rejected accept is also not re-claimed until a newer publisher arrives.
#[test]
fn local_live_reconfigure_failures_retain_the_publisher() {
    for failure in ["validate", "install", "reset"] {
        let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
        let drained = Arc::new(AtomicUsize::new(0));
        source
            .offer(
                FakeSource {
                    id: 1,
                    drained: drained.clone(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    block_until_cancel: false,
                },
                Arc::new(AtomicBool::new(false)),
            )
            .expect("drain worker spawns");
        let (demux, sequence) = source
            .take_with_sequence(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .expect("the publisher must hand off");

        // Production owns the handoff through this guard from the moment it is
        // taken; a failed validate/install/reset just drops it, and `Drop`
        // returns the publisher as rejected.
        drop(HandoffGuard::new(
            source.as_ref(),
            LiveSession::new(demux, sequence),
        ));
        assert_eq!(
            source.len(),
            1,
            "{failure} failure must retain the publisher in the drain, not close it"
        );
        assert!(
            source
                .take_with_sequence(
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(1),
                )
                .is_none(),
            "{failure} failure must not busy-loop on the same rejected accept"
        );

        // A newer accepted publisher still takes authority.
        let newer_drained = Arc::new(AtomicUsize::new(0));
        source
            .offer(
                FakeSource {
                    id: 2,
                    drained: newer_drained.clone(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    block_until_cancel: false,
                },
                Arc::new(AtomicBool::new(false)),
            )
            .expect("newer drain worker spawns");
        let (newer, newer_sequence) = source
            .take_with_sequence(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(2),
            )
            .expect("a newer publisher must supersede the rejected one");
        assert_eq!(newer.id, 2, "{failure} failure must not block newer publishers");
        assert!(newer_sequence > sequence);
        drop(newer);

        source.shutdown(Duration::from_secs(1));
        assert_eq!(source.len(), 0, "shutdown must retire every worker");
    }
}

/// D138: `LiveSessionGuard::Drop` is the undefeatable retention backstop. A
/// non-empty guard dropped WITHOUT calling `return_to_drain` must retain and
/// reuse the publisher; deleting `impl Drop` makes the second take fail.
#[test]
fn dropping_a_non_empty_live_guard_retains_the_publisher() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    source
        .offer(
            FakeSource {
                id: 7,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("drain worker spawns");
    let (demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the publisher must hand off");

    {
        let mut live = LiveSessionGuard::new(source.as_ref());
        live.install(LiveSession::new(demux, sequence));
        // Deliberately no `return_to_drain`; only `Drop` can retain it.
    }

    assert_eq!(
        source.len(),
        1,
        "dropping a non-empty live guard must retain, not close, the publisher"
    );
    let (again, again_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the dropped guard's publisher must be reusable");
    assert_eq!(again_sequence, sequence);
    assert_eq!(again.id, 7);

    drop(again);
    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// D138: a non-empty `HandoffGuard` that is dropped without being installed into
/// the live guard retains the publisher as rejected. Removing `impl Drop` for
/// `HandoffGuard` makes the publisher vanish instead of staying in the drain.
#[test]
fn dropping_a_non_empty_handoff_guard_retains_the_publisher_as_rejected() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    source
        .offer(
            FakeSource {
                id: 8,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("drain worker spawns");
    let (demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the publisher must hand off");

    // Simulates a validate/install/reset branch that drops the handoff instead
    // of moving it into `live`.
    drop(HandoffGuard::new(
        source.as_ref(),
        LiveSession::new(demux, sequence),
    ));

    assert_eq!(
        source.len(),
        1,
        "a dropped handoff must retain, not close, the publisher (D135)"
    );
    assert!(
        source
            .take_with_sequence(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(1),
            )
            .is_none(),
        "the dropped handoff must be retained as rejected, not immediately re-claimed"
    );

    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// D136: a detached media task that returns a session after shutdown must not
/// re-arm a drain worker past the shutdown bound; the source is dropped/closed.
#[test]
fn return_after_shutdown_drops_the_source_instead_of_rearming() {
    let source: Arc<SessionSource<DroppingSource>> = Arc::new(SessionSource::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    source
        .offer(
            DroppingSource {
                dropped: dropped.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("drain worker spawns");
    let (demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the publisher must hand off");

    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");

    let accepted = source
        .return_source(demux, sequence, Arc::new(AtomicBool::new(false)))
        .expect("a post-shutdown return is handled");
    assert!(
        !accepted,
        "the shutdown latch must reject a late return instead of re-arming"
    );
    assert_eq!(source.len(), 0, "no drain worker may remain after shutdown");
    assert_eq!(
        dropped.load(Ordering::Acquire),
        1,
        "the late-returned source must be dropped (socket closed)"
    );
}

/// D136: force the exact return-vs-shutdown window. A return blocks in
/// `set_cancel` after passing the early latch check; shutdown drains and its
/// slow join keeps it busy; the return is then released. A correct
/// lock-scoped latch makes the return observe `stopped` and drop the source, so
/// no drain worker exists after shutdown returns. Removing the re-check under
/// `inner`, or moving the latch after the join, installs a worker and fails.
#[test]
fn return_racing_shutdown_never_installs_a_drain_worker() {
    let source: Arc<SessionSource<RaceSource>> = Arc::new(SessionSource::new());

    // A is the publisher egress owns; it is the newest accept.
    let a_block = Arc::new(AtomicBool::new(false));
    let a_gate = Gate::new();
    let a_sequence = source.accept();
    source
        .offer_sequenced(
            RaceSource {
                cancel: Arc::new(AtomicBool::new(false)),
                block_set_cancel: a_block.clone(),
                gate: a_gate.clone(),
                slow: None,
                drained: Arc::new(AtomicUsize::new(0)),
            },
            Arc::new(AtomicBool::new(false)),
            a_sequence,
        )
        .expect("A installs");
    let (a, taken_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off to egress");
    assert_eq!(taken_sequence, a_sequence);

    // A slow worker with the same (newest) accept order stays current so
    // shutdown's join is open while the late return is released. It is not
    // cancelled by an override here, so its first observed cancellation is
    // shutdown's.
    let slow_cancel_seen = Arc::new(AtomicBool::new(false));
    let slow_release = Arc::new(AtomicBool::new(false));
    let slow_entered = Arc::new(AtomicUsize::new(0));
    source
        .offer_sequenced(
            RaceSource {
                cancel: Arc::new(AtomicBool::new(false)),
                block_set_cancel: Arc::new(AtomicBool::new(false)),
                gate: Gate::new(),
                slow: Some((slow_cancel_seen.clone(), slow_release.clone())),
                drained: slow_entered.clone(),
            },
            Arc::new(AtomicBool::new(false)),
            a_sequence,
        )
        .expect("slow worker installs");
    assert!(
        wait_for(Duration::from_secs(2), || source.len() == 1
            && slow_entered.load(Ordering::Acquire) >= 1),
        "the slow worker must be tracked and blocked in its read"
    );

    // Arm the return to block in `set_cancel` before it takes `inner`.
    a_block.store(true, Ordering::Release);
    let returner = {
        let source: Arc<SessionSource<RaceSource>> = source.clone();
        std::thread::spawn(move || {
            source.return_source(a, a_sequence, Arc::new(AtomicBool::new(false)))
        })
    };
    assert!(
        wait_for(Duration::from_secs(2), || a_gate.entered.load(Ordering::Acquire) >= 1),
        "the return must reach the gated set_cancel"
    );

    let shutdown = {
        let source: Arc<SessionSource<RaceSource>> = source.clone();
        std::thread::spawn(move || source.shutdown(Duration::from_secs(3)))
    };
    assert!(
        wait_for(Duration::from_secs(2), || slow_cancel_seen.load(Ordering::Acquire)),
        "shutdown must release `inner` and start joining the slow worker"
    );

    // Shutdown has drained `inner`; release the late return now.
    a_gate.release();
    let accepted = returner
        .join()
        .expect("return thread exits")
        .expect("the racing return is handled");
    assert!(
        !accepted,
        "a return racing shutdown must be rejected by the lock-scoped latch"
    );

    slow_release.store(true, Ordering::Release);
    shutdown.join().expect("shutdown thread exits");
    assert_eq!(
        source.len(),
        0,
        "no drain worker may remain after shutdown returns"
    );
}

/// D140: a healthy publisher rejected by a local reconfigure is re-claimed when
/// the newer accept fails to materialize, and the rejected state survives a
/// `run_media` restart because it lives in `SessionSource`, not a run local.
#[test]
fn rejected_publisher_is_reclaimed_when_the_newer_probe_fails() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let drained_a = Arc::new(AtomicUsize::new(0));
    let sequence_a = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 1,
                drained: drained_a.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence_a,
        )
        .expect("publisher A installs");
    let (a, taken_a) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off");
    assert_eq!(taken_a, sequence_a);

    // A is healthy but its local reconfigure failed: return it as rejected.
    let live = LiveSessionGuard::new(source.as_ref());
    live.reject_for_retry(LiveSession::new(a, sequence_a));
    assert_eq!(source.len(), 1, "A must be retained in the drain");
    assert!(
        source
            .take_with_sequence(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(1),
            )
            .is_none(),
        "A must not be re-claimed before a newer accept resolves"
    );

    // A newer accept B is reserved but its probe never installs.
    let sequence_b = source.accept();
    assert!(sequence_b > sequence_a);
    assert!(
        source
            .take_with_sequence(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(1),
            )
            .is_none(),
        "A must stay rejected while B's probe is still in flight"
    );

    // B's probe fails to materialize: A becomes claimable again without a new
    // accept or a `run_media` restart.
    source.probe_failed(sequence_b);
    let (reclaimed, reclaimed_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A must be re-claimed after B fails");
    assert_eq!(reclaimed.id, 1);
    assert_eq!(reclaimed_sequence, sequence_a);
    // The re-claimed publisher must also be retentable at egress end: a failed
    // newer accept must not leave it permanently stale (D140).
    assert!(
        source
            .return_source(reclaimed, reclaimed_sequence, Arc::new(AtomicBool::new(false)))
            .expect("the re-claimed publisher returns to the drain"),
        "A must stay retentable after B's failed accept"
    );
    assert_eq!(source.len(), 1, "A must remain the retained publisher");

    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// D141: a newer publisher B that was only accepted (never installed) must not
/// make the live publisher A stale at egress end. A is retained on its existing
/// connection; B's accept alone never takes authority.
#[test]
fn a_live_b_accepted_not_installed_egress_end_retains_a() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let sequence_a = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 1,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence_a,
        )
        .expect("A installs");
    let (a, taken_a) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off to egress");
    assert_eq!(taken_a, sequence_a);

    // B is merely accepted; its probe never installs.
    let sequence_b = source.accept();
    assert!(sequence_b > sequence_a);

    assert!(
        source
            .return_source(a, taken_a, Arc::new(AtomicBool::new(false)))
            .expect("A returns to the drain"),
        "a merely-accepted B must not make live A stale at egress end (D141)"
    );
    assert_eq!(source.len(), 1, "A must remain retained, not closed");

    let (again, again_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the retained A must be reusable");
    assert_eq!(again_sequence, sequence_a);
    assert_eq!(again.id, 1);

    drop(again);
    source.shutdown(Duration::from_secs(1));
}

/// D141: once a newer publisher B is media-confirmed, it is authority; A is
/// superseded and closed at egress end.
#[test]
fn a_live_b_media_installed_egress_end_closes_a() {
    let source: Arc<SessionSource<DroppingSource>> = Arc::new(SessionSource::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    source
        .offer(
            DroppingSource {
                dropped: dropped.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("A installs");
    let (a, sequence_a) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off to egress");
    source.confirm_authority(sequence_a);

    // B is probe-installed into the drain and then confirmed by the media task
    // while A is still held by egress.
    let sequence_b = source.accept();
    source
        .offer_sequenced(
            DroppingSource {
                dropped: dropped.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            Arc::new(AtomicBool::new(false)),
            sequence_b,
        )
        .expect("B installs");
    source.confirm_authority(sequence_b);
    assert!(
        !source
            .return_source(a, sequence_a, Arc::new(AtomicBool::new(false)))
            .expect("A's return is handled"),
        "a media-confirmed newer B must supersede live A (D141)"
    );
    assert_eq!(
        dropped.load(Ordering::Acquire),
        1,
        "the superseded A must be closed exactly once at egress end"
    );

    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// D141: a newer publisher B that probe-installs and is then taken by the media
/// task but fails validate/install/reset must not supersede live A. A stays
/// authoritative and reusable; B is retained as rejected.
#[test]
fn a_live_b_materialized_then_validate_failed_retains_a() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());

    // A is accepted, probe-installed, taken, and confirmed by the media task.
    let sequence_a = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 1,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence_a,
        )
        .expect("A installs");
    let (a, taken_a) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off to egress");
    assert_eq!(taken_a, sequence_a);
    source.confirm_authority(sequence_a);

    // B is accepted and probe-installs into the drain while A is live, then the
    // media task takes B ...
    let sequence_b = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 2,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence_b,
        )
        .expect("B probe-installs");
    let (b, taken_b) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("B hands off to the media task");
    assert_eq!(taken_b, sequence_b);

    // ... and fails validate/install/reset, so the handoff guard returns it as
    // rejected. This must not make the still-serving A stale.
    source
        .return_rejected(b, sequence_b, Arc::new(AtomicBool::new(false)))
        .expect("B is retained as rejected");
    assert!(
        source
            .return_source(a, taken_a, Arc::new(AtomicBool::new(false)))
            .expect("A returns to the drain"),
        "healthy live A must be retained, not closed, because a materialized newer B failed reconfigure (D141)"
    );
    assert!(
        source.len() >= 1,
        "A must remain retained (B's rejected worker may still be retiring)"
    );

    let (again, again_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A must remain reusable after B's failed reconfigure");
    assert_eq!(again_sequence, sequence_a);
    assert_eq!(again.id, 1, "the retained publisher must be A, not the failed B");

    drop(again);
    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// D141/D140: B's probe failing while healthy A is live in the guard restores A
/// as the accept high-water mark, so A remains authoritative and retentable.
#[test]
fn a_live_b_probe_failed_remains_authority_and_retentable() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let sequence_a = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 1,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence_a,
        )
        .expect("A installs");
    let (a, taken_a) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A hands off to egress");
    assert_eq!(taken_a, sequence_a);

    // B is accepted but its probe fails; there is no rejected publisher in the
    // drain because healthy A is live in the guard.
    let sequence_b = source.accept();
    assert!(sequence_b > sequence_a);
    source.probe_failed(sequence_b);

    assert!(
        source
            .return_source(a, taken_a, Arc::new(AtomicBool::new(false)))
            .expect("A returns to the drain"),
        "a failed B must not make live A stale (D141/D140)"
    );
    let (again, again_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A must remain the authority after B's failed probe");
    assert_eq!(again_sequence, sequence_a);
    assert_eq!(again.id, 1);

    drop(again);
    source.shutdown(Duration::from_secs(1));
}

/// D139: the demuxer and its accept sequence are one value, and retention
/// preserves both. A non-zero sequence makes a lost/replaced sequence visible.
#[test]
fn live_session_retains_its_sequence_as_one_unit() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    // Burn sequence 0 so the retained publisher's sequence is non-zero.
    let _ = source.accept();
    let sequence = source.accept();
    assert!(sequence > 0);
    source
        .offer_sequenced(
            FakeSource {
                id: 1,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            sequence,
        )
        .expect("the publisher installs");
    let (demux, taken) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the publisher hands off");
    assert_eq!(taken, sequence);

    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, taken));
    let cancelled = Arc::new(AtomicBool::new(true));
    assert_eq!(
        live.end_read_on_error(&cancelled),
        LiveReadEnd::GracefulStop
    );
    assert_eq!(
        live.session_mut().map(|session| session.sequence()),
        Some(sequence),
        "a graceful stop must keep the demuxer and its sequence together"
    );

    live.return_to_drain();
    let (winner, winner_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the retained session must be reusable");
    assert_eq!(winner.id, 1);
    assert_eq!(
        winner_sequence, sequence,
        "retention must preserve the original accept sequence"
    );
    drop(winner);

    source.shutdown(Duration::from_secs(1));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// Strip Rust line/block comments (string-literal aware) so a decoy comment
/// cannot satisfy a production-shape pin.
fn code_without_comments(source: &str) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Code,
        Line,
        Block,
        Str,
    }
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut state = State::Code;
    while let Some(c) = chars.next() {
        match state {
            State::Code => {
                if c == '/' && chars.peek() == Some(&'/') {
                    chars.next();
                    state = State::Line;
                } else if c == '/' && chars.peek() == Some(&'*') {
                    chars.next();
                    state = State::Block;
                } else {
                    out.push(c);
                    if c == '"' {
                        state = State::Str;
                    }
                }
            }
            State::Line => {
                if c == '\n' {
                    out.push(c);
                    state = State::Code;
                }
            }
            State::Block => {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    state = State::Code;
                } else if c == '\n' {
                    out.push(c);
                }
            }
            State::Str => {
                out.push(c);
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                } else if c == '"' {
                    state = State::Code;
                }
            }
        }
    }
    out
}

/// D132/D133/D138: `run_media` owns the live session through the RAII guard, so
/// end-of-run retention happens in `Drop` even if the explicit call is removed.
/// The explicit transfer is still pinned so the drain is re-armed promptly
/// before the tail drain rather than at function exit (mutation M2).
#[test]
fn d133_run_media_end_of_run_return_is_pinned() {
    let source = code_without_comments(include_str!("../src/runtime.rs"));
    assert!(
        source.contains("LiveSessionGuard::new(sessions.as_ref())"),
        "run_media must own the live session through the RAII guard (D132/D133)"
    );
    assert!(
        source.contains("live.return_to_drain();"),
        "run_media must transfer the live session before the tail drain (D132/D133)"
    );
}

/// D138: the cancel-vs-loss classification is the guard's authoritative side
/// effect; the only explicit close is the clean end-of-stream path.
#[test]
fn d134_run_media_cancel_classification_is_pinned() {
    let source = code_without_comments(include_str!("../src/runtime.rs"));
    assert!(
        source.contains("Some(Err(error)) => match live.end_read_on_error(&cancelled)"),
        "run_media must classify a live read error through the guard seam (D134)"
    );
    assert_eq!(
        source.matches("live.publisher_ended()").count(),
        1,
        "only the clean end-of-stream branch may close a session; a cancel must retain it (D134)"
    );
}

/// D138: `run_media` owns every taken handoff through `HandoffGuard`, so a
/// local failure branch retains the publisher by dropping the guard rather than
/// calling an explicit retain that a refactor could make unreachable. The
/// rejected accept is tracked in `SessionSource` (D135/D140). Comments are
/// stripped first so a decoy comment cannot satisfy the pin. The behavioural
/// authority is the `HandoffGuard` drop tests below; this pin is secondary.
#[test]
fn d135_run_media_local_failure_retention_is_pinned() {
    let source = code_without_comments(include_str!("../src/runtime.rs"));
    assert!(
        source.contains("HandoffGuard::new(sessions.as_ref(), LiveSession::new(demux, sequence))"),
        "run_media must wrap every handoff in the RAII guard immediately (D138)"
    );
    assert!(
        source.contains("handoff.install_into(&mut live)"),
        "a successful handoff must move into the live guard (D138)"
    );
    assert_eq!(
        source.matches("live.reject_for_retry(").count(),
        0,
        "retention must come from HandoffGuard's Drop, not an evadable explicit call (D138)"
    );
    assert!(
        source.contains("sessions.take_with_sequence(cancelled.clone(), SRT_HANDOFF_TIMEOUT)"),
        "the rejected accept must be skipped by SessionSource state, not a run local (D135/D140)"
    );
}

/// D132: a retained publisher is still closed by process shutdown.
#[test]
fn shutdown_closes_a_publisher_retained_across_egress() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let listener_cancel = Arc::new(AtomicBool::new(false));
    let listener_thread = {
        let source = source.clone();
        let cancel = listener_cancel.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_millis(5_000),
                Duration::from_secs(2),
                None,
            )
        })
    };

    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        std::thread::spawn(move || streaming_client(port, stop, 64, reached_target))
    };
    assert!(
        wait_for(Duration::from_secs(10), || source.len() == 1),
        "the publisher must be installed"
    );

    let (demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the publisher must hand off");
    assert!(
        source
            .return_source(demux, sequence, Arc::new(AtomicBool::new(false)))
            .expect("the live session returns to the drain"),
        "the publisher must be retained before shutdown"
    );

    source.shutdown(Duration::from_secs(2));
    assert!(
        wait_for(Duration::from_secs(5), || sender.is_finished()),
        "shutdown must close the retained publisher's SRT socket"
    );
    let result = sender.join().expect("sender thread exits after close");
    assert!(
        result.failed,
        "shutdown must surface as a send failure to the publisher"
    );

    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
}

/// D132: override still closes the previous publisher while the newer one is
/// retained and keeps draining.
#[test]
fn override_closes_the_previous_publisher_and_keeps_the_new_one() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let listener_cancel = Arc::new(AtomicBool::new(false));
    let listener_thread = {
        let source = source.clone();
        let cancel = listener_cancel.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_millis(5_000),
                Duration::from_secs(2),
                None,
            )
        })
    };

    let stop_a = Arc::new(AtomicBool::new(false));
    let sender_a = {
        let stop = stop_a.clone();
        let reached = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || streaming_client(port, stop, 64, reached))
    };
    assert!(
        wait_for(Duration::from_secs(10), || source.len() == 1),
        "publisher A must be installed"
    );

    let stop_b = Arc::new(AtomicBool::new(false));
    let sender_b = {
        let stop = stop_b.clone();
        let reached = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || streaming_client(port, stop, 64, reached))
    };

    assert!(
        wait_for(Duration::from_secs(10), || sender_a.is_finished()),
        "override must close the previous publisher"
    );
    let result_a = sender_a.join().expect("A exits after override");
    assert!(result_a.failed, "A must observe the override as a send failure");
    assert!(
        wait_for(Duration::from_secs(5), || source.len() == 1),
        "the newer publisher must remain the single current owner"
    );

    stop_b.store(true, Ordering::Release);
    let result_b = sender_b.join().expect("B sender exits");
    assert!(
        !result_b.failed,
        "the newer publisher must stay connected through the override (sent={})",
        result_b.sent
    );

    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
    source.shutdown(Duration::from_secs(2));
}

/// D132/D130: a newer publisher accepted while egress owns the old session must
/// not be displaced when the old session is returned at egress end.
#[test]
fn stale_returned_session_cannot_displace_a_newer_publisher() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let old_drained = Arc::new(AtomicUsize::new(0));
    let new_drained = Arc::new(AtomicUsize::new(0));

    source
        .offer(
            FakeSource {
                id: 1,
                drained: old_drained.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("old drain worker spawns");

    let (old, old_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the old publisher hands off to egress");

    // Egress owns the old session; a newer publisher is accepted, probe-installs
    // into the drain, and is then confirmed by the media task.
    let new_sequence = source.accept();
    source
        .offer_sequenced(
            FakeSource {
                id: 2,
                drained: new_drained.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
            new_sequence,
        )
        .expect("newer drain worker spawns");
    source.confirm_authority(new_sequence);

    // Egress ends: returning the old session must be rejected, not installed
    // over the newer media-installed publisher (D130/D141).
    assert!(
        !source
            .return_source(old, old_sequence, Arc::new(AtomicBool::new(false)))
            .expect("a stale return is handled"),
        "an older returned session must not displace the newer publisher"
    );

    let winner = source
        .take(Arc::new(AtomicBool::new(false)), Duration::from_secs(2))
        .expect("the newer publisher remains current");
    assert_eq!(winner.id, 2, "the newer media-installed publisher must keep authority");
    drop(winner);

    source.shutdown(Duration::from_secs(2));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

/// Fake source that reads forever until cancelled. Packets are empty libav
/// packets; the worker validates/discards them through the real router.
struct FakeSource {
    id: usize,
    drained: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    block_until_cancel: bool,
}

impl DrainSource for FakeSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        if self.block_until_cancel {
            while !self.cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err(DemuxError::ReadFailed { code: -5 });
        }
        self.drained.fetch_add(1, Ordering::Release);
        std::thread::sleep(Duration::from_millis(1));
        let packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;
        Ok(Some(DemuxedPacket::new(PacketKind::Video, packet)))
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancel = cancelled;
    }
}

/// Fake source that records whether its socket-equivalent was dropped, used to
/// prove the post-shutdown latch closes instead of re-arming (D136).
struct DroppingSource {
    dropped: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
}

impl DrainSource for DroppingSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(DemuxError::ReadFailed { code: -5 });
        }
        std::thread::sleep(Duration::from_millis(1));
        let packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;
        Ok(Some(DemuxedPacket::new(PacketKind::Video, packet)))
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancel = cancelled;
    }
}

impl Drop for DroppingSource {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::Release);
    }
}

/// One configurable source used to force the return-vs-shutdown interleaving
/// (D136). A normal source can gate its `set_cancel`; a slow source records
/// that shutdown cancelled it and keeps its read blocked until released, so
/// shutdown's join stays open while the test releases a late return.
struct RaceSource {
    cancel: Arc<AtomicBool>,
    block_set_cancel: Arc<AtomicBool>,
    gate: Arc<Gate>,
    slow: Option<(Arc<AtomicBool>, Arc<AtomicBool>)>,
    drained: Arc<AtomicUsize>,
}

impl DrainSource for RaceSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        if let Some((cancel_seen, release)) = &self.slow {
            self.drained.fetch_add(1, Ordering::Release);
            loop {
                if self.cancel.load(Ordering::Acquire) {
                    cancel_seen.store(true, Ordering::Release);
                }
                if release.load(Ordering::Acquire) {
                    return Err(DemuxError::ReadFailed { code: -5 });
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.drained.fetch_add(1, Ordering::Release);
        std::thread::sleep(Duration::from_millis(1));
        let packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;
        Ok(Some(DemuxedPacket::new(PacketKind::Video, packet)))
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        if self.block_set_cancel.load(Ordering::Acquire) {
            self.gate.wait();
        }
        self.cancel = cancelled;
    }
}

#[test]
fn override_replaces_the_old_worker_and_keeps_one_owner() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let first_drained = Arc::new(AtomicUsize::new(0));
    let second_drained = Arc::new(AtomicUsize::new(0));

    source
        .offer(
            FakeSource {
                id: 1,
                drained: first_drained.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("first drain worker spawns");
    assert!(wait_for(Duration::from_secs(2), || first_drained.load(Ordering::Acquire) > 5));

    source
        .offer(
            FakeSource {
                id: 2,
                drained: second_drained.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                block_until_cancel: false,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("override drain worker spawns");

    assert!(wait_for(Duration::from_secs(2), || second_drained.load(Ordering::Acquire) > 5));
    let first_after_override = first_drained.load(Ordering::Acquire);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        first_drained.load(Ordering::Acquire),
        first_after_override,
        "the replaced publisher's worker must stop draining"
    );

    let winner = source
        .take(Arc::new(AtomicBool::new(false)), Duration::from_secs(2))
        .expect("the winning publisher hands off");
    assert_eq!(winner.id, 2, "the newer publisher must own the handoff");
    drop(winner);

    source.shutdown(Duration::from_secs(2));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

#[test]
fn stale_probe_offer_cannot_displace_a_newer_publisher() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    let older_drained = Arc::new(AtomicUsize::new(0));
    let newer_drained = Arc::new(AtomicUsize::new(0));

    // The listener stamps accept order before probing: older accepted first,
    // newer second.
    let older_sequence = source.accept();
    let newer_sequence = source.accept();

    // The newer probe finishes first and becomes current.
    assert!(
        source
            .offer_sequenced(
                FakeSource {
                    id: 2,
                    drained: newer_drained.clone(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    block_until_cancel: false,
                },
                Arc::new(AtomicBool::new(false)),
                newer_sequence,
            )
            .expect("newer probe offers"),
        "the newest accept must be installed"
    );
    assert!(
        wait_for(Duration::from_secs(2), || newer_drained.load(Ordering::Acquire) > 5),
        "the newer publisher must start draining"
    );

    // The older probe finishes later: its offer must be rejected and its
    // demuxer dropped (closing the socket) instead of displacing the newer.
    assert!(
        !source
            .offer_sequenced(
                FakeSource {
                    id: 1,
                    drained: older_drained.clone(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    block_until_cancel: false,
                },
                Arc::new(AtomicBool::new(false)),
                older_sequence,
            )
            .expect("older probe offer is handled"),
        "an older accepted probe must be rejected once a newer accept exists"
    );

    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        older_drained.load(Ordering::Acquire),
        0,
        "the rejected older source must never be drained"
    );

    let winner = source
        .take(Arc::new(AtomicBool::new(false)), Duration::from_secs(2))
        .expect("the newer publisher remains current");
    assert_eq!(winner.id, 2, "the newer accept must win");
    drop(winner);

    source.shutdown(Duration::from_secs(2));
    assert_eq!(source.len(), 0, "shutdown must retire every worker");
}

#[test]
fn shutdown_stops_blocked_drain_workers_within_the_bound() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    for id in 0..3 {
        source
            .offer(
                FakeSource {
                    id,
                    drained: Arc::new(AtomicUsize::new(0)),
                    cancel: Arc::new(AtomicBool::new(false)),
                    block_until_cancel: true,
                },
                Arc::new(AtomicBool::new(false)),
            )
            .expect("blocked drain worker spawns");
    }

    let started = Instant::now();
    source.shutdown(Duration::from_secs(1));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "shutdown exceeded its bound: {elapsed:?}"
    );
    assert_eq!(source.len(), 0, "all workers must be retired");
}


/// Connect a publisher that sends nothing, so its server-side open/probe blocks
/// in `find_stream_info` until it is cancelled (D122/D123).
unsafe fn connect_silent_publisher(port: u16) -> i32 {
    // SAFETY: SRT sockets are created and closed on this thread.
    unsafe {
        let socket = srt_create_socket();
        assert_ne!(socket, SRT_INVALID_SOCK, "srt_create_socket failed");
        set_int(socket, SRTO_TRANSTYPE, SRTT_LIVE);
        set_int(socket, SRTO_LATENCY, 200);
        set_int(socket, SRTO_PBKEYLEN, PBKEYLEN);
        set_int(socket, SRTO_SNDTIMEO, SEND_TIMEOUT_MS);
        set_str(socket, SRTO_PASSPHRASE, PASSPHRASE);
        set_str(socket, SRTO_STREAMID, "publish:ingress0");
        let addr = sockaddr_in::from_socket_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        let rc = srt_connect(
            socket,
            (&addr as *const sockaddr_in).cast(),
            size_of::<sockaddr_in>() as i32,
        );
        assert!(rc >= 0, "silent publisher connect failed");
        socket
    }
}

/// A source whose `next_packet` blocks until `release`, so handoff timing is
/// deterministic (D124/D126).
struct Gate {
    open: AtomicBool,
    entered: AtomicUsize,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(false),
            entered: AtomicUsize::new(0),
        })
    }

    fn released() -> Arc<Self> {
        let gate = Self::new();
        gate.release();
        gate
    }

    fn wait(&self) {
        self.entered.fetch_add(1, Ordering::AcqRel);
        while !self.open.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn release(&self) {
        self.open.store(true, Ordering::Release);
    }
}

struct GatedSource {
    id: usize,
    drained: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    gate: Arc<Gate>,
}

impl DrainSource for GatedSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        self.gate.wait();
        self.drained.fetch_add(1, Ordering::Release);
        let packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;
        Ok(Some(DemuxedPacket::new(PacketKind::Video, packet)))
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancel = cancelled;
    }
}

#[test]
fn shutdown_cancels_a_blocked_probe_within_the_bound() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let observer = Arc::new(ListenerObserver::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = {
        let source = source.clone();
        let cancel = cancel.clone();
        let observer = observer.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_secs(30),
                Duration::from_millis(800),
                Some(observer),
            )
        })
    };

    // SAFETY: closing the publisher socket created above.
    let publisher = unsafe { connect_silent_publisher(port) };
    assert!(
        wait_for(Duration::from_secs(3), || observer.probes_started() >= 1),
        "the accepted publisher must start a probe"
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        observer.probes_finished(),
        0,
        "the silent publisher's probe must still be blocked in the open/probe"
    );

    let started = Instant::now();
    cancel.store(true, Ordering::Release);
    handle.join().expect("listener thread exits");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown must be bounded by the probe cancellation, not the 30 s demux timeout: {:?}",
        started.elapsed()
    );
    assert_eq!(
        observer.probes_finished(),
        1,
        "the blocked probe must observe cancellation and close its SRT socket"
    );

    // SAFETY: `publisher` is a live SRT socket owned by this test.
    unsafe { srt_close(publisher) };
    source.shutdown(Duration::from_secs(1));
}

#[test]
fn stalled_probe_does_not_block_a_newer_publisher() {
    const DRAIN_PROOF_PACKETS: usize = 30_000; // above SRTO_FC (~25600)
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let observer = Arc::new(ListenerObserver::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = {
        let source = source.clone();
        let cancel = cancel.clone();
        let observer = observer.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_secs(30),
                Duration::from_secs(1),
                Some(observer),
            )
        })
    };

    // Publisher A connects but sends nothing: its probe blocks for 30 s.
    let stalled = unsafe { connect_silent_publisher(port) };
    assert!(
        wait_for(Duration::from_secs(3), || observer.probes_started() >= 1),
        "publisher A's probe must start"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(observer.probes_finished(), 0, "A must still be blocked");

    // Publisher B streams real TS while A's probe is still blocked. It must be
    // accepted/probed/drained; a blocking accept-thread probe would leave B in
    // the listen backlog until A's 30 s timeout.
    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        std::thread::spawn(move || {
            streaming_client(port, stop, DRAIN_PROOF_PACKETS, reached_target)
        })
    };

    assert!(
        wait_for(Duration::from_secs(5), || observer.probes_started() >= 2),
        "publisher B must be accepted and probed while A is still blocked"
    );
    assert!(
        wait_for(Duration::from_secs(10), || reached_target.load(Ordering::Acquire)),
        "publisher B must be drained past the SRT flow window while A is blocked"
    );

    stop.store(true, Ordering::Release);
    let result = sender.join().expect("B sender exits");
    assert!(!result.failed, "B must not hit the sequence/buffer failure");

    // SAFETY: `stalled` and the listener are live; closing A ends its probe.
    unsafe { srt_close(stalled) };
    cancel.store(true, Ordering::Release);
    handle.join().expect("listener thread exits");
    source.shutdown(Duration::from_secs(2));
}

#[test]
fn older_probe_completing_after_a_newer_publisher_is_rejected() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<InputDemuxer>> = Arc::new(SessionSource::new());
    let observer = Arc::new(ListenerObserver::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = {
        let source = source.clone();
        let cancel = cancel.clone();
        let observer = observer.clone();
        std::thread::spawn(move || {
            run_srt_listener(
                listener,
                source,
                cancel,
                Duration::from_secs(30),
                Duration::from_secs(1),
                Some(observer),
            )
        })
    };

    // A is accepted first but stays silent, so its probe stays blocked.
    let stalled = unsafe { connect_silent_publisher(port) };
    assert!(
        wait_for(Duration::from_secs(3), || observer.probes_started() >= 1),
        "publisher A's probe must start"
    );
    std::thread::sleep(Duration::from_millis(100));

    // B is accepted later and streams immediately, so its probe completes and
    // it becomes current while A is still blocked.
    let stop = Arc::new(AtomicBool::new(false));
    let reached_target = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached_target = reached_target.clone();
        std::thread::spawn(move || {
            streaming_client(port, stop, BACKLOG_PACKETS, reached_target)
        })
    };
    assert!(
        wait_for(Duration::from_secs(5), || observer.probes_started() >= 2),
        "publisher B must be accepted while A is blocked"
    );
    // D137: a full-suite parallel compile can starve these real socket/worker
    // threads; keep a generous but still bounded drain budget with headroom
    // above the 60k-packet (above SRTO_FC) backlog.
    assert!(
        wait_for(Duration::from_secs(30), || observer.offers_installed() >= 1),
        "publisher B must be probed and installed"
    );
    assert!(
        wait_for(Duration::from_secs(30), || reached_target.load(Ordering::Acquire)),
        "publisher B must be drained"
    );

    // Now release A's probe *after* B is current. A must be rejected, not
    // displace B (D130). Stream until A's probe completes; find_stream_info
    // only finishes once it has seen enough of the fixture.
    let send_until = Instant::now() + Duration::from_secs(15);
    let mut a_chunks = 0usize;
    while Instant::now() < send_until && observer.probes_finished() < 2 {
        if send_fixture_bytes(stalled, INGEST_TS.len().div_ceil(SEND_CHUNK), Duration::ZERO) == 0 {
            break;
        }
        a_chunks += 1;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(a_chunks > 0, "A must be able to send once it is read");
    assert!(
        wait_for(Duration::from_secs(5), || observer.probes_finished() >= 2),
        "A's probe must eventually finish after B was installed"
    );
    assert!(
        wait_for(Duration::from_secs(5), || observer.offers_rejected_stale() >= 1),
        "A's older probe must be rejected as stale"
    );
    assert_eq!(
        observer.offers_installed(),
        1,
        "only the newer publisher B may be installed"
    );
    assert_eq!(
        source.len(),
        1,
        "the newer publisher must remain the single current owner"
    );

    // B is still the current, drainable publisher.
    let mut demux = source
        .take(Arc::new(AtomicBool::new(false)), Duration::from_secs(5))
        .expect("the newer publisher must remain current after A's late probe");
    let read_until = Instant::now() + Duration::from_millis(1_000);
    let mut packets = 0usize;
    while Instant::now() < read_until {
        match demux.next_packet() {
            Ok(Some(_)) => packets += 1,
            Ok(None) => break,
            Err(error) => panic!("B must stay healthy after A's rejection: {error}"),
        }
    }
    assert!(packets > 0, "the current publisher must keep producing packets");
    drop(demux);

    stop.store(true, Ordering::Release);
    let result = sender.join().expect("B sender exits");
    assert!(!result.failed, "B must stay healthy after A's rejection");

    // SAFETY: `stalled` is a live SRT socket owned by this test.
    unsafe { srt_close(stalled) };
    cancel.store(true, Ordering::Release);
    handle.join().expect("listener thread exits");
    source.shutdown(Duration::from_secs(2));
}

#[test]
fn timed_out_take_keeps_draining_then_claims_later() {
    let source: Arc<SessionSource<GatedSource>> = Arc::new(SessionSource::new());
    let gate = Gate::new();
    let drained = Arc::new(AtomicUsize::new(0));
    source
        .offer(
            GatedSource {
                id: 7,
                drained: drained.clone(),
                cancel: Arc::new(AtomicBool::new(false)),
                gate: gate.clone(),
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("drain worker spawns");
    assert!(
        wait_for(Duration::from_secs(2), || gate.entered.load(Ordering::Acquire) >= 1),
        "the worker must enter the blocking read"
    );

    let started = Instant::now();
    let timed_out = source.take(
        Arc::new(AtomicBool::new(false)),
        Duration::from_millis(60),
    );
    assert!(timed_out.is_none(), "a blocked read must time out");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "take must return within its bound: {:?}",
        started.elapsed()
    );

    // After the timeout the session must keep being drained, not be parked in
    // the handoff channel until the next media iteration (D124).
    let before = drained.load(Ordering::Acquire);
    gate.release();
    assert!(
        wait_for(Duration::from_secs(2), || drained.load(Ordering::Acquire) > before + 5),
        "the worker must keep draining after a timed-out take"
    );

    let winner = source
        .take(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("a later take must claim the still-draining session");
    assert_eq!(winner.id, 7);
    drop(winner);
    source.shutdown(Duration::from_secs(1));
}

#[test]
fn take_race_with_override_retries_the_winner() {
    let source: Arc<SessionSource<GatedSource>> = Arc::new(SessionSource::new());
    let gate_a = Gate::new();
    source
        .offer(
            GatedSource {
                id: 1,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                gate: gate_a.clone(),
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("A drain worker spawns");
    assert!(
        wait_for(Duration::from_secs(2), || gate_a.entered.load(Ordering::Acquire) >= 1),
        "A must be blocked in its read"
    );

    let taker = {
        let source = source.clone();
        std::thread::spawn(move || {
            source.take(
                Arc::new(AtomicBool::new(false)),
                Duration::from_secs(3),
            )
        })
    };

    assert!(
        wait_for(Duration::from_secs(2), || source.handoff_requested()),
        "the take must arm A's handoff request"
    );

    // B overrides A while the take is still waiting; A's completed read then
    // hands off a stale source that must be dropped before B is retried.
    let gate_b = Gate::released();
    source
        .offer(
            GatedSource {
                id: 2,
                drained: Arc::new(AtomicUsize::new(0)),
                cancel: Arc::new(AtomicBool::new(false)),
                gate: gate_b,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .expect("B drain worker spawns");

    gate_a.release();
    let winner = taker
        .join()
        .expect("take thread exits")
        .expect("the winning publisher hands off");
    assert_eq!(
        winner.id, 2,
        "the stale A handoff must be dropped and the newer B retried"
    );
    drop(winner);
    source.shutdown(Duration::from_secs(1));
}
