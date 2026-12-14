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
use strimserver_v2::media::source::{
    open_offline_demux, ActiveRead, ActiveSource, PacketSource, ProductionSourceFactory,
    SourceFactory, TaggedDemuxer,
};
use strimserver_v2::media::demux::{DemuxError, DemuxedPacket, PacketKind};
use strimserver_v2::media::ingest_srt::{ListenerConfig, PBKEYLEN, SEND_TIMEOUT_MS};
use strimserver_v2::media::session_source::{
    run_srt_listener, DrainSource, HandoffGuard, ListenerObserver, LiveReadEnd, LiveSession,
    LiveSessionGuard, SessionSource,
};

const PASSPHRASE: &str = "test-passphrase";
const INGEST_TS: &[u8] = include_bytes!("data/ingest_fixture.ts");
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

fn write_fixture(name: &str, bytes: &[u8]) -> std::path::PathBuf {
    static FIXTURE_SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "strimserver-{name}-{}-{seq}.ts",
        std::process::id()
    ));
    std::fs::write(&path, bytes).expect("write fixture");
    path
}

unsafe fn set_int(socket: i32, option: i32, value: i32) {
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
    let rc = unsafe {
        srt_setsockflag(socket, option, value.as_ptr().cast(), value.len() as i32)
    };
    assert_eq!(rc, 0, "srt_setsockflag({option}) failed");
}

struct SenderResult {
    sent: usize,
    failed: bool,
}

fn streaming_client(
    port: u16,
    stop: Arc<AtomicBool>,
    sent_target: usize,
    reached_target: Arc<AtomicBool>,
) -> SenderResult {
    streaming_client_observed(
        port,
        INGEST_TS,
        stop,
        sent_target,
        reached_target,
        Arc::new(AtomicUsize::new(0)),
    )
}

fn streaming_client_observed(
    port: u16,
    fixture: &'static [u8],
    stop: Arc<AtomicBool>,
    sent_target: usize,
    reached_target: Arc<AtomicBool>,
    sent_counter: Arc<AtomicUsize>,
) -> SenderResult {
    let mut sent = 0usize;
    let mut failed = false;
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
            let end = (offset + SEND_CHUNK).min(fixture.len());
            let chunk = &fixture[offset..end];
            offset = if end == fixture.len() { 0 } else { end };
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
            if sent % 16 == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        srt_close(socket);
    }
    SenderResult { sent, failed }
}

fn send_fixture_bytes(socket: i32, chunks: usize, delay: Duration) -> usize {
    let mut sent = 0usize;
    let mut offset = 0usize;
    for _ in 0..chunks {
        let end = (offset + SEND_CHUNK).min(INGEST_TS.len());
        let chunk = &INGEST_TS[offset..end];
        offset = if end == INGEST_TS.len() { 0 } else { end };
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
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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
    assert!(
        wait_for(Duration::from_secs(20), || reached_target.load(Ordering::Acquire)),
        "the publisher must stream past the SRT buffer while egress is stopped"
    );

    let media_cancel = Arc::new(AtomicBool::new(false));
    let mut demux = source
        .take(media_cancel, Duration::from_secs(5))
        .expect("the drained session must hand off to the media consumer");

    let input_flags = demux.demux().input_flags();
    assert_ne!(input_flags & AVFMT_FLAG_NOBUFFER, 0, "SRT nobuffer missing");
    assert_ne!(
        input_flags & AVFMT_FLAG_DISCARD_CORRUPT,
        0,
        "SRT discardcorrupt missing"
    );
    assert_ne!(input_flags & AVFMT_FLAG_GENPTS, 0, "SRT genpts missing");

    let mut packets = 0usize;
    let read_until = Instant::now() + Duration::from_millis(1_500);
    while Instant::now() < read_until {
        match PacketSource::next_packet(&mut demux) {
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

fn assert_listener_refuses(fixture: &'static [u8], label: &str) {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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
                Duration::from_secs(15),
                Duration::from_secs(2),
                Some(observer),
            )
        })
    };

    let stop = Arc::new(AtomicBool::new(false));
    let reached = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        let reached = reached.clone();
        std::thread::spawn(move || {
            streaming_client_observed(
                port,
                fixture,
                stop,
                256,
                reached,
                Arc::new(AtomicUsize::new(0)),
            )
        })
    };

    assert!(
        wait_for(Duration::from_secs(25), || observer.probes_finished() >= 1),
        "{label}: the publisher's probe must finish (and be rejected)"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        observer.offers_installed(),
        0,
        "{label}: a violating publisher must never be installed"
    );
    assert!(
        !source.has_current(),
        "{label}: a violating publisher must not become the drain owner"
    );
    assert_eq!(
        source.authority_sequence(),
        None,
        "{label}: rejection happens before any media authority is confirmed"
    );

    stop.store(true, Ordering::Release);
    let _ = sender.join();
    cancel.store(true, Ordering::Release);
    handle.join().expect("listener thread exits");
    source.shutdown(Duration::from_secs(2));
}

#[test]
fn listener_refuses_a_video_only_publisher_before_authority() {
    assert_listener_refuses(
        include_bytes!("data/video_only_fixture.ts"),
        "video-only",
    );
}

#[test]
fn listener_refuses_a_multi_audio_publisher_before_authority() {
    assert_listener_refuses(
        include_bytes!("data/multi_audio_fixture.ts"),
        "multi-audio",
    );
}

#[test]
fn live_publisher_survives_egress_end_and_resumes_on_the_same_connection() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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
                INGEST_TS,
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

    let (mut demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the drained session must hand off to the media consumer");
    let mut packets = 0usize;
    let read_until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < read_until {
        match PacketSource::next_packet(&mut demux) {
            Ok(Some(_)) => packets += 1,
            Ok(None) => break,
            Err(error) => panic!("handoff must not see a sequence gap: {error}"),
        }
    }
    assert!(packets > 0, "the handed-off connection must produce packets");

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

    assert!(
        wait_for(Duration::from_secs(20), || {
            sent_counter.load(Ordering::Acquire) > after_return + BACKLOG_PACKETS
        }),
        "the retained publisher must keep streaming past the SRT flow window while egress is stopped"
    );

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
        match PacketSource::next_packet(&mut resumed) {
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

#[test]
fn cancelled_live_read_is_graceful_and_retains_the_publisher() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    let media_cancel = Arc::new(AtomicBool::new(false));
    let (mut demux, sequence) = source
        .take_with_sequence(media_cancel.clone(), Duration::from_secs(5))
        .expect("the publisher must hand off");

    media_cancel.store(true, Ordering::Release);

    let mut read_error = None;
    for _ in 0..200_000 {
        match PacketSource::next_packet(&mut demux) {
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

    live.return_to_drain();
    assert!(!live.is_live());
    assert!(
        wait_for(Duration::from_secs(5), || source.len() == 1),
        "the graceful stop must retain the publisher in the drain"
    );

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
        match PacketSource::next_packet(&mut resumed) {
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

#[test]
fn return_racing_shutdown_never_installs_a_drain_worker() {
    let source: Arc<SessionSource<RaceSource>> = Arc::new(SessionSource::new());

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

    source.probe_failed(sequence_b);
    let (reclaimed, reclaimed_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("A must be re-claimed after B fails");
    assert_eq!(reclaimed.id, 1);
    assert_eq!(reclaimed_sequence, sequence_a);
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

#[test]
fn a_live_b_materialized_then_validate_failed_retains_a() {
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
    source.confirm_authority(sequence_a);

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

#[test]
fn live_session_retains_its_sequence_as_one_unit() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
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

#[test]
fn cancel_vs_loss_classification_is_the_guards_side_effect() {
    let source: Arc<SessionSource<FakeSource>> = Arc::new(SessionSource::new());
    source
        .offer(
            FakeSource {
                id: 11,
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

    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, sequence));
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        live.end_read_on_error(&cancelled),
        LiveReadEnd::GracefulStop,
        "cancellation must classify the read as a graceful stop"
    );
    assert!(
        live.is_live(),
        "a graceful stop must keep the session retained in the guard"
    );
    live.return_to_drain();
    assert_eq!(
        source.len(),
        1,
        "the graceful stop must return the publisher to the drain, not close it"
    );
    drop(live);

    let (demux, sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(2),
        )
        .expect("the retained publisher must hand off again");
    let mut live = LiveSessionGuard::new(source.as_ref());
    live.install(LiveSession::new(demux, sequence));
    let not_cancelled = AtomicBool::new(false);
    assert_eq!(
        live.end_read_on_error(&not_cancelled),
        LiveReadEnd::PublisherLost,
        "a failed read without cancellation is publisher loss"
    );
    assert!(
        !live.is_live(),
        "publisher loss must clear the guard so Drop closes the socket"
    );
    drop(live);
    assert_eq!(
        source.len(),
        0,
        "publisher loss must close the publisher instead of retaining it"
    );

    source.shutdown(Duration::from_secs(1));
}

#[test]
fn active_source_reports_live_stopped_on_a_cancelled_read() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    let offline_path = write_fixture("active-source-offline", INGEST_TS);
    let mut slot = Some(
        open_offline_demux(offline_path.to_str().expect("utf8 fixture path"))
            .expect("the offline fixture opens"),
    );
    let factory = ProductionSourceFactory::new();
    let offline = match factory.open_offline(&mut slot) {
        Ok(offline) => offline,
        Err(error) => panic!("the offline fixture must pass the strict invariant: {error}"),
    };
    let mut active = ActiveSource::new(offline);

    let media_cancel = Arc::new(AtomicBool::new(false));
    let (demux, sequence) = source
        .take_with_sequence(media_cancel.clone(), Duration::from_secs(5))
        .expect("the publisher must hand off");
    let live = match factory.adopt_live(
        source.as_ref(),
        HandoffGuard::new(source.as_ref(), LiveSession::new(demux, sequence)),
    ) {
        Ok(live) => live,
        Err(error) => panic!("the live fixture must pass the strict invariant: {error}"),
    };
    active.install_live(live);

    media_cancel.store(true, Ordering::Release);

    let mut stopped = false;
    for _ in 0..200_000 {
        match active.next_packet(media_cancel.as_ref()) {
            Ok(ActiveRead::Packet(_)) => continue,
            Ok(ActiveRead::LiveStopped) => {
                stopped = true;
                break;
            }
            Ok(ActiveRead::OfflineEof) => {
                panic!("a cancelled live read must not fall through to offline EOF")
            }
            Err(error) => {
                panic!("the live read must classify cancellation, not surface an error: {error}")
            }
        }
    }
    assert!(
        stopped,
        "a cancelled live read must yield ActiveRead::LiveStopped"
    );
    assert!(
        active.is_live(),
        "a graceful stop must keep the publisher in the active source"
    );

    active.return_to_drain();
    assert_eq!(
        source.len(),
        1,
        "the graceful stop must retain the publisher in the drain"
    );
    let (retained, retained_sequence) = source
        .take_with_sequence(
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(5),
        )
        .expect("the retained publisher must be reusable");
    assert_eq!(
        retained_sequence, sequence,
        "retention must preserve the original accept sequence"
    );
    drop(retained);
    drop(active);
    drop(slot);

    stop.store(true, Ordering::Release);
    let _ = sender.join();
    listener_cancel.store(true, Ordering::Release);
    let _ = listener_thread.join();
    source.shutdown(Duration::from_secs(2));
    std::fs::remove_file(&offline_path).ok();
}

#[test]
fn production_factory_open_offline_enforces_the_strict_invariant() {
    let factory = ProductionSourceFactory::new();

    let valid = write_fixture("factory-valid", INGEST_TS);
    let mut slot = Some(
        open_offline_demux(valid.to_str().expect("utf8 fixture path"))
            .expect("the valid fixture opens"),
    );
    match factory.open_offline(&mut slot) {
        Ok(source) => drop(source),
        Err(error) => panic!("a one-video/one-AAC clip must open through the factory: {error}"),
    }
    drop(slot);
    std::fs::remove_file(&valid).ok();

    for (name, bytes) in [
        (
            "factory-video-only",
            &include_bytes!("data/video_only_fixture.ts")[..],
        ),
        (
            "factory-multi-audio",
            &include_bytes!("data/multi_audio_fixture.ts")[..],
        ),
    ] {
        let path = write_fixture(name, bytes);
        let mut slot = Some(
            open_offline_demux(path.to_str().expect("utf8 fixture path"))
                .expect("the violating fixture still opens"),
        );
        assert!(
            factory.open_offline(&mut slot).is_err(),
            "{name} must fail the strict invariant at the factory boundary"
        );
        std::fs::remove_file(&path).ok();
    }

    let mut empty: Option<InputDemuxer> = None;
    assert!(
        factory.open_offline(&mut empty).is_err(),
        "an empty offline slot must fail closed"
    );
}

#[test]
fn shutdown_closes_a_publisher_retained_across_egress() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

#[test]
fn override_closes_the_previous_publisher_and_keeps_the_new_one() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    let older_sequence = source.accept();
    let newer_sequence = source.accept();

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

unsafe fn connect_silent_publisher(port: u16) -> i32 {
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
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    unsafe { srt_close(publisher) };
    source.shutdown(Duration::from_secs(1));
}

#[test]
fn stalled_probe_does_not_block_a_newer_publisher() {
    const DRAIN_PROOF_PACKETS: usize = 30_000;
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    let stalled = unsafe { connect_silent_publisher(port) };
    assert!(
        wait_for(Duration::from_secs(3), || observer.probes_started() >= 1),
        "publisher A's probe must start"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(observer.probes_finished(), 0, "A must still be blocked");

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

    unsafe { srt_close(stalled) };
    cancel.store(true, Ordering::Release);
    handle.join().expect("listener thread exits");
    source.shutdown(Duration::from_secs(2));
}

#[test]
fn older_probe_completing_after_a_newer_publisher_is_rejected() {
    let port = free_port();
    let listener = listener(port);
    let source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>> = Arc::new(SessionSource::new());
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

    let stalled = unsafe { connect_silent_publisher(port) };
    assert!(
        wait_for(Duration::from_secs(3), || observer.probes_started() >= 1),
        "publisher A's probe must start"
    );
    std::thread::sleep(Duration::from_millis(100));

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
        wait_for(Duration::from_secs(30), || observer.offers_installed() >= 1),
        "publisher B must be probed and installed"
    );
    assert!(
        wait_for(Duration::from_secs(30), || reached_target.load(Ordering::Acquire)),
        "publisher B must be drained"
    );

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

    let mut demux = source
        .take(Arc::new(AtomicBool::new(false)), Duration::from_secs(5))
        .expect("the newer publisher must remain current after A's late probe");
    let read_until = Instant::now() + Duration::from_millis(1_000);
    let mut packets = 0usize;
    while Instant::now() < read_until {
        match PacketSource::next_packet(&mut demux) {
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
