use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use strimserver_v2::probe::{
    MAX_PROBE_DATAGRAM_BYTES, PROBE_HEADER_BYTES, PROBE_MAGIC, UdpProbeEcho,
};

fn start_echo() -> (UdpProbeEcho, SocketAddr) {
    let server = UdpProbeEcho::start("127.0.0.1:0".parse().expect("loopback addr"))
        .expect("start UDP probe echo");
    let addr = server.local_addr();
    (server, addr)
}

fn probe_datagram(nonce: u64, sequence: u32, payload_len: usize) -> Vec<u8> {
    let mut datagram = Vec::with_capacity(PROBE_HEADER_BYTES + payload_len);
    datagram.extend_from_slice(&PROBE_MAGIC);
    datagram.extend_from_slice(&nonce.to_be_bytes());
    datagram.extend_from_slice(&sequence.to_be_bytes());
    datagram.extend(vec![0x5a; payload_len]);
    datagram
}

fn client_socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind client socket");
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("read timeout");
    socket
}

fn assert_echoes(socket: &UdpSocket, addr: SocketAddr, datagram: &[u8]) {
    socket.send_to(datagram, addr).expect("send probe");
    let mut buffer = [0u8; MAX_PROBE_DATAGRAM_BYTES + 64];
    let (len, source) = socket.recv_from(&mut buffer).expect("receive echo");
    assert_eq!(source, addr);
    assert_eq!(len, datagram.len());
    assert_eq!(&buffer[..len], datagram);
}

fn assert_no_echo(socket: &UdpSocket, addr: SocketAddr, datagram: &[u8]) {
    socket.send_to(datagram, addr).expect("send malformed probe");
    let mut buffer = [0u8; MAX_PROBE_DATAGRAM_BYTES + 64];
    match socket.recv_from(&mut buffer) {
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut => {}
        Ok((len, _)) => panic!(
            "malformed probe returned {len} bytes: {:?}",
            &buffer[..len]
        ),
        Err(error) => panic!("unexpected socket error: {error}"),
    }
}

#[test]
fn echo_preserves_bytes_nonce_sequence_and_size() {
    let (mut server, addr) = start_echo();
    let socket = client_socket();

    for (nonce, sequence, payload_len) in [
        (0x0123_4567_89ab_cdefu64, 1u32, 0usize),
        (0xfedc_ba98_7654_3210u64, 2u32, 64usize),
        (42u64, 3u32, MAX_PROBE_DATAGRAM_BYTES - PROBE_HEADER_BYTES),
    ] {
        let datagram = probe_datagram(nonce, sequence, payload_len);
        assert_echoes(&socket, addr, &datagram);
        let mut last = [0u8; MAX_PROBE_DATAGRAM_BYTES + 64];
        socket.send_to(&datagram, addr).expect("send verification probe");
        let (len, _) = socket.recv_from(&mut last).expect("receive verification");
        assert_eq!(&last[..4], &PROBE_MAGIC);
        assert_eq!(
            u64::from_be_bytes(last[4..12].try_into().expect("nonce bytes")),
            nonce
        );
        assert_eq!(
            u32::from_be_bytes(last[12..16].try_into().expect("sequence bytes")),
            sequence
        );
        assert_eq!(len, datagram.len());
    }

    server.shutdown();
}

#[test]
fn malformed_and_oversized_datagrams_are_ignored() {
    let (mut server, addr) = start_echo();
    let socket = client_socket();

    assert_no_echo(&socket, addr, b"short");
    assert_no_echo(&socket, addr, &vec![0u8; PROBE_HEADER_BYTES]);

    let mut wrong_magic = probe_datagram(7, 1, 0);
    wrong_magic[0] = b'N';
    assert_no_echo(&socket, addr, &wrong_magic);

    let oversized = probe_datagram(7, 2, MAX_PROBE_DATAGRAM_BYTES - PROBE_HEADER_BYTES + 1);
    assert_no_echo(&socket, addr, &oversized);

    assert_echoes(&socket, addr, &probe_datagram(7, 3, 1));
    server.shutdown();
}

#[test]
fn echo_listener_rate_limits_a_source() {
    let (mut server, addr) = start_echo();
    let socket = client_socket();

    let datagram = probe_datagram(99, 1, 0);
    for _ in 0..500 {
        let _ = socket.send_to(&datagram, addr);
    }
    let mut echoed = 0usize;
    let mut buffer = [0u8; MAX_PROBE_DATAGRAM_BYTES + 64];
    while socket.recv_from(&mut buffer).is_ok() {
        echoed += 1;
    }
    assert!(echoed > 0, "rate limiter dropped the entire first burst");
    assert!(
        echoed < 500,
        "rate limiter accepted all 500 datagrams: {echoed}"
    );
    assert!(echoed <= 128, "rate limiter accepted too many datagrams: {echoed}");

    server.shutdown();
}

#[test]
fn echo_stops_when_shutdown() {
    let (mut server, addr) = start_echo();
    let socket = client_socket();
    server.shutdown();
    assert_no_echo(&socket, addr, &probe_datagram(5, 1, 0));
}
