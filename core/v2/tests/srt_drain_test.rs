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
    run_srt_listener, DrainSource, ListenerObserver, SessionSource,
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
    assert!(
        wait_for(Duration::from_secs(10), || observer.offers_installed() >= 1),
        "publisher B must be probed and installed"
    );
    assert!(
        wait_for(Duration::from_secs(10), || reached_target.load(Ordering::Acquire)),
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
