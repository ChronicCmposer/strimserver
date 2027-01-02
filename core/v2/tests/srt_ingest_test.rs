use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use strimserver_v2::ffi::srt::{
    srt_close, srt_connect, srt_create_socket, srt_sendmsg2, srt_setsockflag, sockaddr_in,
    SrtAccept, SrtListener, SrtRead, SRTT_LIVE, SRTO_LATENCY, SRTO_PASSPHRASE, SRTO_PBKEYLEN,
    SRTO_SNDTIMEO, SRTO_STREAMID, SRTO_TRANSTYPE, SRT_INVALID_SOCK,
};
use strimserver_v2::media::av::Packet;
use strimserver_v2::media::source::{open_live_demux, RawPacketReader, RawRead};
use strimserver_v2::media::ingest_srt::{ListenerConfig, PBKEYLEN, SEND_TIMEOUT_MS};

const PASSPHRASE: &str = "test-passphrase";

fn free_port() -> u16 {
    let probe = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral probe");
    probe.local_addr().expect("local addr").port()
}

fn listener(port: u16) -> SrtListener {
    let config = ListenerConfig::new(port, 20, PASSPHRASE).expect("valid listener config");
    SrtListener::bind(&config).expect("real libsrt listener binds")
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
        srt_setsockflag(
            socket,
            option,
            value.as_ptr().cast(),
            value.len() as i32,
        )
    };
    assert_eq!(rc, 0, "srt_setsockflag({option}) failed");
}

fn client(port: u16, stream_id: &'static str, payload: Option<&'static [u8]>) {
    unsafe {
        let socket = srt_create_socket();
        assert_ne!(socket, SRT_INVALID_SOCK, "srt_create_socket failed");
        set_int(socket, SRTO_TRANSTYPE, SRTT_LIVE);
        set_int(socket, SRTO_LATENCY, 200);
        set_int(socket, SRTO_PBKEYLEN, PBKEYLEN);
        set_int(socket, SRTO_SNDTIMEO, SEND_TIMEOUT_MS);
        set_str(socket, SRTO_PASSPHRASE, PASSPHRASE);
        set_str(socket, SRTO_STREAMID, stream_id);

        let addr = sockaddr_in::from_socket_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        let rc = srt_connect(
            socket,
            (&addr as *const sockaddr_in).cast(),
            size_of::<sockaddr_in>() as i32,
        );
        if rc >= 0 {
            if let Some(bytes) = payload {
                for chunk in bytes.chunks(1024) {
                    let _ = srt_sendmsg2(
                        socket,
                        chunk.as_ptr().cast(),
                        chunk.len() as i32,
                        std::ptr::null_mut(),
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1_000));
        srt_close(socket);
    }
}

#[test]
fn live_publisher_passes_the_gate_and_reaches_the_session() {
    let port = free_port();
    let listener = listener(port);
    let cancelled = AtomicBool::new(false);

    let sender = std::thread::spawn(move || client(port, "publish:ingress0", Some(b"hello")));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut session = None;
    while Instant::now() < deadline && session.is_none() {
        match listener.accept(&cancelled).expect("listener accepts") {
            SrtAccept::Publisher(accepted) => session = Some(accepted),
            SrtAccept::Rejected => panic!("correct stream id must not be rejected"),
            SrtAccept::Pending => {}
        }
    }
    let mut session = session.expect("publisher accepted within the bound");

    let mut buffer = [0u8; 1500];
    let outcome = loop {
        match session.recv(&mut buffer, &cancelled) {
            SrtRead::TimedOut => continue,
            other => break other,
        }
    };
    match outcome {
        SrtRead::Bytes(n) => assert_eq!(&buffer[..n], b"hello"),
        other => panic!("expected payload, got {other:?}"),
    }
    let timing = session
        .last_recv_timing()
        .expect("a received message captures SRT_MSGCTRL timing");
    assert_eq!(timing.recv_msgs, 1);
    assert_eq!(timing.first_srctime, timing.last_srctime);
    assert_eq!(timing.first_pktseq, timing.last_pktseq);
    assert_eq!(timing.first_msgno, timing.last_msgno);
    assert!(timing.recv_start_ns <= timing.recv_end_ns);
    assert!(timing.first_pktseq >= 0);
    assert!(timing.first_msgno >= 0);

    let cancelled_after = AtomicBool::new(true);
    match session.recv(&mut buffer, &cancelled_after) {
        SrtRead::Cancelled => {}
        other => panic!("expected cancellation, got {other:?}"),
    }
    assert!(
        session.last_recv_timing().is_none(),
        "a non-receiving read must clear the captured SRT_MSGCTRL timing"
    );

    sender.join().expect("sender thread exits");
}

#[test]
fn timed_out_and_closed_reads_clear_srt_msgctrl_capture() {
    let port = free_port();
    let listener = listener(port);
    let cancelled = AtomicBool::new(false);
    let sender = std::thread::spawn(move || client(port, "publish:ingress0", None));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut session = None;
    while Instant::now() < deadline && session.is_none() {
        match listener.accept(&cancelled).expect("listener accepts") {
            SrtAccept::Publisher(accepted) => session = Some(accepted),
            SrtAccept::Rejected => panic!("correct stream id must not be rejected"),
            SrtAccept::Pending => {}
        }
    }
    let mut session = session.expect("publisher accepted within the bound");
    let mut buffer = [0u8; 64];

    match session.recv_with_timeout(&mut buffer, &cancelled, Duration::from_millis(50)) {
        SrtRead::TimedOut => {}
        other => panic!("expected timeout, got {other:?}"),
    }
    assert!(
        session.last_recv_timing().is_none(),
        "a timed-out read must not capture SRT_MSGCTRL timing"
    );

    sender.join().expect("sender thread exits");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut closed = false;
    while Instant::now() < deadline {
        match session.recv_with_timeout(&mut buffer, &cancelled, Duration::from_millis(100)) {
            SrtRead::TimedOut => continue,
            SrtRead::Closed => {
                closed = true;
                break;
            }
            other => panic!("expected closed or timeout, got {other:?}"),
        }
    }
    assert!(closed, "the session must report the closed publisher");
    assert!(
        session.last_recv_timing().is_none(),
        "a closed read must not capture SRT_MSGCTRL timing"
    );
}

fn streaming_ts_client(port: u16, stop: Arc<AtomicBool>) {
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
        if rc >= 0 {
            let mut offset = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                let end = (offset + 1024).min(INGEST_TS.len());
                let chunk = &INGEST_TS[offset..end];
                offset = if end == INGEST_TS.len() { 0 } else { end };
                if srt_sendmsg2(
                    socket,
                    chunk.as_ptr().cast(),
                    chunk.len() as i32,
                    std::ptr::null_mut(),
                ) < 0
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        srt_close(socket);
    }
}

#[test]
fn wrong_stream_id_is_rejected_and_never_installed() {
    let port = free_port();
    let listener = listener(port);
    let cancelled = AtomicBool::new(false);

    let sender = std::thread::spawn(move || client(port, "publish:other", None));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut rejected = false;
    while Instant::now() < deadline && !rejected {
        match listener.accept(&cancelled).expect("listener accepts") {
            SrtAccept::Publisher(_) => panic!("wrong stream id must be rejected"),
            SrtAccept::Rejected => rejected = true,
            SrtAccept::Pending => {}
        }
    }
    assert!(rejected, "the stream-ID gate must reject the publisher");
    sender.join().expect("sender thread exits");
}

const INGEST_TS: &[u8] = include_bytes!("data/ingest_fixture.ts");

#[test]
fn custom_avio_open_srt_demuxes_a_live_publisher() {
    let port = free_port();
    let listener = listener(port);
    let cancelled = Arc::new(AtomicBool::new(false));

    let stop = Arc::new(AtomicBool::new(false));
    let sender = {
        let stop = stop.clone();
        std::thread::spawn(move || streaming_ts_client(port, stop))
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut session = None;
    while Instant::now() < deadline && session.is_none() {
        match listener.accept(&cancelled).expect("listener accepts") {
            SrtAccept::Publisher(accepted) => session = Some(accepted),
            SrtAccept::Rejected => panic!("correct stream id must not be rejected"),
            SrtAccept::Pending => {}
        }
    }
    let session = session.expect("publisher accepted within the bound");

    let mut demux = open_live_demux(
        session,
        cancelled.clone(),
        Duration::from_secs(5),
        &[],
    )
    .expect("custom-AVIO SRT demux opens");
    assert!(
        demux.stream_descriptors().iter().any(|stream| {
            stream.codec_type == strimserver_v2::ffi::av::AVMEDIA_TYPE_VIDEO
        }),
        "the fixture TS has a video stream"
    );

    let mut packets = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    while packets == 0 && Instant::now() < deadline {
        let mut packet = Packet::new().expect("packet alloc");
        match RawPacketReader::read_packet(&mut demux, &mut packet) {
            Ok(RawRead::Eof) => break,
            Ok(RawRead::Packet { .. }) => packets += 1,
            Err(error) => panic!("live demux failed: {error}"),
        }
    }
    assert!(packets > 0, "at least one packet must be demuxed");

    stop.store(true, std::sync::atomic::Ordering::Release);
    sender.join().expect("sender thread exits");
}
