use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use strimserver_openssl::{
    Issued, TlsClientContext, TlsServerContext, TlsSession, TlsStatus, create_ca,
    issue_client_cert, issue_server_cert,
};

struct Fixture {
    _ca: Issued,
    server: Issued,
    client: Issued,
}

fn fixture() -> Fixture {
    let ca = create_ca("TLS Test CA", 365).expect("create CA");
    let server = issue_server_cert(
        &ca.cert,
        &ca.key,
        "strim.test.local",
        &["strim.test.local", "alt.test.local"],
        30,
    )
    .expect("issue server certificate");
    let client = issue_client_cert(&ca.cert, &ca.key, "streamer-mac", 30)
        .expect("issue client certificate");
    Fixture {
        _ca: ca,
        server,
        client,
    }
}

fn server_context(fixture: &Fixture) -> TlsServerContext {
    TlsServerContext::new(&fixture.server.cert, &fixture.server.key, &fixture._ca.cert)
        .expect("build server TLS context")
}

fn client_context(
    fixture: &Fixture,
    cert: Option<(&strimserver_openssl::Certificate, &strimserver_openssl::Key)>,
    server_name: &str,
) -> TlsClientContext {
    TlsClientContext::new(cert, &fixture._ca.cert, server_name)
        .expect("build client TLS context")
}

fn drive_handshake(server: &mut TlsSession, client: &mut TlsSession) -> Result<(), String> {
    let mut server_done = false;
    let mut client_done = false;
    for _ in 0..10000 {
        if !server_done {
            match server.handshake() {
                Ok(TlsStatus::Complete) => server_done = true,
                Ok(TlsStatus::WantRead | TlsStatus::WantWrite) => {}
                Ok(TlsStatus::Closed) => return Err("server closed during handshake".to_owned()),
                Err(error) => return Err(error.to_string()),
            }
        }
        if !client_done {
            match client.handshake() {
                Ok(TlsStatus::Complete) => client_done = true,
                Ok(TlsStatus::WantRead | TlsStatus::WantWrite) => {}
                Ok(TlsStatus::Closed) => return Err("client closed during handshake".to_owned()),
                Err(error) => return Err(error.to_string()),
            }
        }
        if server_done && client_done {
            return Ok(());
        }
    }
    Err("handshake did not converge".to_owned())
}

fn drive_shutdown(server: &mut TlsSession, client: &mut TlsSession) -> Result<(), String> {
    let mut server_done = false;
    let mut client_done = false;
    for _ in 0..1000 {
        if !server_done {
            match server.shutdown() {
                Ok(TlsStatus::Complete) => server_done = true,
                Ok(TlsStatus::WantRead | TlsStatus::WantWrite) => {}
                Ok(TlsStatus::Closed) => return Err("server closed during shutdown".to_owned()),
                Err(error) => return Err(error.to_string()),
            }
        }
        if !client_done {
            match client.shutdown() {
                Ok(TlsStatus::Complete) => client_done = true,
                Ok(TlsStatus::WantRead | TlsStatus::WantWrite) => {}
                Ok(TlsStatus::Closed) => return Err("client closed during shutdown".to_owned()),
                Err(error) => return Err(error.to_string()),
            }
        }
        if server_done && client_done {
            return Ok(());
        }
    }
    Err("shutdown did not converge".to_owned())
}

fn attempt_handshake(
    server_context: &TlsServerContext,
    client_context: &TlsClientContext,
) -> Result<(), String> {
    let (server_stream, client_stream) = UnixStream::pair().expect("create socket pair");
    server_stream.set_nonblocking(true).expect("server nonblocking");
    client_stream.set_nonblocking(true).expect("client nonblocking");
    let mut server = server_context
        .session(server_stream.as_raw_fd(), 0)
        .expect("server session");
    let mut client = client_context
        .session(client_stream.as_raw_fd(), 0)
        .expect("client session");
    drive_handshake(&mut server, &mut client)
}

#[test]
fn valid_mtls_round_trip_and_clean_teardown() {
    let fixture = fixture();
    let server_context = server_context(&fixture);
    let client_context = client_context(
        &fixture,
        Some((&fixture.client.cert, &fixture.client.key)),
        "strim.test.local",
    );
    let (server_stream, client_stream) = UnixStream::pair().expect("create socket pair");
    server_stream.set_nonblocking(true).expect("server nonblocking");
    client_stream.set_nonblocking(true).expect("client nonblocking");
    let mut server = server_context
        .session(server_stream.as_raw_fd(), 0)
        .expect("server session");
    let mut client = client_context
        .session(client_stream.as_raw_fd(), 0)
        .expect("client session");

    drive_handshake(&mut server, &mut client).expect("mTLS handshake");
    assert!(server.peer_verified().expect("server peer verified"));
    assert!(client.peer_verified().expect("client peer verified"));
    assert_eq!(
        server.peer_common_name().expect("server peer CN"),
        "streamer-mac"
    );
    assert_eq!(
        client.peer_common_name().expect("client peer CN"),
        "strim.test.local"
    );

    let payload = b"connected";
    let mut offset = 0usize;
    for _ in 0..1000 {
        if offset == payload.len() {
            break;
        }
        let io = client.write(&payload[offset..]).expect("client write");
        match io.status {
            TlsStatus::Complete => offset += io.bytes,
            TlsStatus::WantRead | TlsStatus::WantWrite => {}
            TlsStatus::Closed => panic!("client write closed"),
        }
    }
    assert_eq!(offset, payload.len());

    let mut received = [0u8; 32];
    let mut read = 0usize;
    for _ in 0..1000 {
        let io = server.read(&mut received).expect("server read");
        match io.status {
            TlsStatus::Complete => {
                read += io.bytes;
                break;
            }
            TlsStatus::WantRead | TlsStatus::WantWrite => {}
            TlsStatus::Closed => panic!("server read closed before data"),
        }
    }
    assert_eq!(&received[..read], payload);

    let reply = b"ready";
    let io = server.write(reply).expect("server write");
    assert_eq!(io.status, TlsStatus::Complete);
    assert_eq!(io.bytes, reply.len());
    let mut received_reply = [0u8; 32];
    let io = client.read(&mut received_reply).expect("client read");
    assert_eq!(io.status, TlsStatus::Complete);
    assert_eq!(&received_reply[..io.bytes], reply);

    drive_shutdown(&mut server, &mut client).expect("clean TLS shutdown");
    let closed = server.read(&mut received).expect("post-shutdown read");
    assert_eq!(closed.status, TlsStatus::Closed);
    assert_eq!(closed.bytes, 0);
    drop(client);
    drop(server);
    drop(client_stream);
    drop(server_stream);
    drop(client_context);
    drop(server_context);
}

#[test]
fn rejects_untrusted_ca_wrong_hostname_and_missing_client_cert() {
    let fixture = fixture();
    let other_ca = create_ca("Other CA", 365).expect("create other CA");
    let rogue_client = issue_client_cert(&other_ca.cert, &other_ca.key, "rogue", 30)
        .expect("issue rogue client");
    let server_context = server_context(&fixture);

    let untrusted_client_context = TlsClientContext::new(
        Some((&rogue_client.cert, &rogue_client.key)),
        &fixture._ca.cert,
        "strim.test.local",
    )
    .expect("client context");
    assert!(
        attempt_handshake(&server_context, &untrusted_client_context).is_err(),
        "server must reject a client certificate from an untrusted CA"
    );

    let wrong_host_context = client_context(
        &fixture,
        Some((&fixture.client.cert, &fixture.client.key)),
        "wrong.test.local",
    );
    assert!(
        attempt_handshake(&server_context, &wrong_host_context).is_err(),
        "client must reject a server name mismatch"
    );

    let missing_client_context = TlsClientContext::new(None, &fixture._ca.cert, "strim.test.local")
        .expect("client context without certificate");
    assert!(
        attempt_handshake(&server_context, &missing_client_context).is_err(),
        "server must reject a client without a certificate"
    );

    let untrusted_server_context = TlsClientContext::new(
        Some((&fixture.client.cert, &fixture.client.key)),
        &other_ca.cert,
        "strim.test.local",
    )
    .expect("client context");
    assert!(
        attempt_handshake(&server_context, &untrusted_server_context).is_err(),
        "client must reject an untrusted server CA"
    );
}

#[test]
fn reports_invalid_arguments_and_bounded_timeout_errors() {
    let fixture = fixture();
    let server_context = server_context(&fixture);
    let ca = &fixture._ca.cert;

    assert!(TlsClientContext::new(None, ca, "").is_err());
    assert!(
        TlsClientContext::new(
            Some((&fixture.client.cert, &fixture.client.key)),
            ca,
            "bad name"
        )
        .is_err()
    );
    assert!(
        TlsClientContext::new(
            Some((&fixture.client.cert, &fixture.client.key)),
            ca,
            "strim\0.test.local"
        )
        .is_err()
    );
    let client_context = client_context(
        &fixture,
        Some((&fixture.client.cert, &fixture.client.key)),
        "strim.test.local",
    );
    assert!(server_context.session(-1, 0).is_err());
    assert!(server_context.session(0, 600_001).is_err());
    assert!(client_context.session(-1, 0).is_err());

    let (server_stream, client_stream) = UnixStream::pair().expect("create socket pair");
    let session = server_context
        .session(server_stream.as_raw_fd(), 0)
        .expect("server session");
    assert!(!session.peer_verified().expect("no peer verified"));
    let error = session.peer_common_name().expect_err("no peer common name");
    assert!(!error.message().is_empty());
    drop(session);

    let mut silent = server_context
        .session(server_stream.as_raw_fd(), 50)
        .expect("timeout session");
    let error = silent.handshake().expect_err("handshake must time out");
    assert!(
        error.message().contains("timed out"),
        "unexpected timeout error: {error}"
    );
    drop(silent);
    drop(client_stream);
    drop(server_stream);
}
