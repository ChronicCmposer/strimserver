use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use strimserver_v2::control::auth::{
    self, Auth, UNAUTHORIZED_BODY, WWW_AUTHENTICATE, constant_time_eq,
};
use strimserver_v2::config::Config;
use strimserver_v2::control::http::{self, MAX_BODY_BYTES, MAX_HEADER_BYTES, RequestError};
use strimserver_v2::control::ingest::IngestSettings;
use strimserver_v2::control::routes::{self, Resolution, Route};
use crossbeam_channel::bounded;
use strimserver_v2::control::server::ControlServer;
use strimserver_v2::control::state::ControllerState;
use strimserver_v2::control::{
    apply_command, CommandError, ControlAction, ControlContext, ControlHandle, StatusBus,
};
use strimserver_v2::control::metrics::Metrics;
use strimserver_v2::secret::SecretString;
use strimserver_openssl::{TlsClientContext, TlsServerContext};

mod test_tls;

use test_tls::{TestClient, TestPki};
use strimserver_v2::health::{
    ControlHealth, GpuHealth, HealthReason, HealthSnapshot, SrtHealth,
};

const IO_WAIT: Duration = Duration::from_secs(5);

const TEST_BUILD_VERSION: &str = "0.0.0";
const TEST_SRT_PASSPHRASE: &str = "route-secret-passphrase-4d2c";
const VALID_CREDENTIAL_BODY: &str = r#"{"schema_version":1,"probe":{"sent":5,"received":5,"min_rtt_us":18000,"median_rtt_us":22000,"max_rtt_us":25000}}"#;

fn read_over_tcp(raw: Vec<u8>) -> Result<http::ParsedRequest, RequestError> {
    match http::parse_buffered(&raw)? {
        Some(parsed) => Ok(parsed),
        None => Err(RequestError::Malformed),
    }
}

fn parsed(raw: Vec<u8>) -> http::ParsedRequest {
    read_over_tcp(raw).expect("request should parse")
}

fn request_error(raw: Vec<u8>) -> RequestError {
    match read_over_tcp(raw) {
        Ok(_) => panic!("request should be rejected"),
        Err(error) => error,
    }
}

fn assert_instance_idle_shape(value: &serde_json::Value) {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("instanceIdle must be an object: {value}"));
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "graceRemainingSec",
            "idleSec",
            "remainingSec",
            "state",
            "terminateAfterSec",
            "warnAfterSec",
        ],
        "instanceIdle must have exactly the six contract keys: {value}"
    );
    let state = object
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("instanceIdle.state must be a string: {value}"));
    assert!(
        matches!(
            state,
            "auto_terminate_disabled"
                | "egress_running"
                | "boot_grace"
                | "idle_below_warning"
                | "idle_warning"
                | "termination_pending"
        ),
        "unexpected instanceIdle state: {state}"
    );
    for key in [
        "remainingSec",
        "idleSec",
        "graceRemainingSec",
        "warnAfterSec",
        "terminateAfterSec",
    ] {
        assert!(
            object.get(key).and_then(serde_json::Value::as_i64).is_some(),
            "instanceIdle.{key} must be an integer: {value}"
        );
    }
}

#[test]
fn route_table_is_exact_and_distinguishes_405_from_404() {
    for (method, path, route) in [
        ("GET", "/status", Route::Status),
        ("POST", "/control", Route::Control),
        ("POST", "/event", Route::Event),
        ("GET", "/subscribe", Route::Subscribe),
        ("GET", "/healthz", Route::Healthz),
        ("GET", "/metrics", Route::Metrics),
        ("POST", "/ingest/credentials", Route::IngestCredentials),
    ] {
        assert_eq!(
            routes::resolve(method, path),
            Resolution::Route(route),
            "{method} {path}"
        );
    }

    for (method, path) in [
        ("POST", "/status"),
        ("GET", "/control"),
        ("GET", "/event"),
        ("GET", "/ingest/credentials"),
    ] {
        assert_eq!(
            routes::resolve(method, path),
            Resolution::MethodNotAllowed,
            "{method} {path} must be 405, not 404"
        );
    }

    for path in ["/", "/status/", "/events", "/Status", "/ingest/credentials/"] {
        assert_eq!(routes::resolve("GET", path), Resolution::NotFound, "{path}");
    }
}

#[test]
fn control_body_decodes_frozen_component_action_pairs() {
    let start = routes::decode_control(
        br#"{"component":"egress","action":"start","durationSec":12}"#,
    )
    .expect("valid egress.start");
    assert_eq!(
        start,
        ControlAction::EgressStart {
            duration_secs: Some(12)
        }
    );

    let start_default = routes::decode_control(
        br#"{"component":"egress","action":"start"}"#,
    )
    .expect("durationSec is optional");
    assert_eq!(
        start_default,
        ControlAction::EgressStart {
            duration_secs: None
        }
    );

    assert_eq!(
        routes::decode_control(br#"{"component":"egress","action":"stop"}"#)
            .expect("valid egress.stop"),
        ControlAction::EgressStop
    );
    assert_eq!(
        routes::decode_control(br#"{"component":"timer","action":"arm","durationSec":30}"#)
            .expect("valid timer.arm"),
        ControlAction::TimerArm { duration_secs: 30 }
    );
    assert_eq!(
        routes::decode_control(br#"{"component":"timer","action":"arm"}"#)
            .expect("missing duration becomes 0"),
        ControlAction::TimerArm { duration_secs: 0 }
    );
    assert_eq!(
        routes::decode_control(br#"{"component":"timer","action":"clear"}"#)
            .expect("valid timer.clear"),
        ControlAction::TimerClear
    );
    assert_eq!(
        routes::decode_control(br#"{"component":"instance","action":"terminate"}"#)
            .expect("valid instance.terminate"),
        ControlAction::Terminate
    );
}

#[test]
fn unknown_control_actions_and_bad_json_map_to_500_and_400() {
    let unknown = routes::decode_control(br#"{"component":"media","action":"foo"}"#)
        .expect_err("unknown action refused");
    assert_eq!(
        unknown,
        CommandError::NotImplemented("control not implemented: media.foo".to_owned())
    );
    assert_eq!(unknown.status(), 500);
    assert_eq!(unknown.body(), "control not implemented: media.foo\n");

    let bad_json = routes::decode_control(b"{not json").expect_err("bad json refused");
    assert_eq!(bad_json.status(), 400);
    assert!(
        matches!(&bad_json, CommandError::BadRequest(message) if message.starts_with("bad json:")),
        "got {bad_json:?}"
    );
    assert!(bad_json.body().starts_with("bad json:"));
}

#[test]
fn event_body_accepts_only_the_frozen_path_and_status_domains() {
    for path in ["ingress0", "normalized"] {
        for status in ["unknown", "ready", "not-ready"] {
            let body = format!(r#"{{"path":"{path}","status":"{status}"}}"#);
            let event = routes::decode_event(body.as_bytes()).expect("valid event");
            assert_eq!(event.path, path);
            assert_eq!(event.status, status);
        }
    }

    let bad_path = routes::decode_event(br#"{"path":"egress","status":"ready"}"#)
        .expect_err("unknown path refused");
    assert_eq!(
        bad_path,
        CommandError::Internal("invalid path: egress".to_owned())
    );
    assert_eq!(bad_path.status(), 500);
    assert_eq!(bad_path.body(), "invalid path: egress\n");

    let bad_status =
        routes::decode_event(br#"{"path":"ingress0","status":"ok"}"#).expect_err("refused");
    assert_eq!(
        bad_status,
        CommandError::Internal("invalid status: ok".to_owned())
    );
    assert_eq!(bad_status.body(), "invalid status: ok\n");
}

#[test]
fn read_request_parses_start_line_headers_query_and_body_with_leftover() {
    let raw = b"POST /control?token=abc HTTP/1.1\r\nHost: test\r\ncontent-type: application/json\r\nContent-Length: 7\r\n\r\n{\"a\":1}NEXT".to_vec();
    let wire = parsed(raw);

    assert_eq!(wire.request.method(), "POST");
    assert_eq!(wire.request.target(), "/control?token=abc");
    assert_eq!(wire.request.path(), "/control");
    assert_eq!(wire.request.query(), Some("token=abc"));
    assert_eq!(wire.request.header("Content-Type"), Some("application/json"));
    assert_eq!(wire.request.header("HOST"), Some("test"));
    assert_eq!(wire.request.body(), br#"{"a":1}"#);
    assert_eq!(wire.leftover, b"NEXT");

    let get = parsed(b"GET /status HTTP/1.1\r\nHost: test\r\n\r\n".to_vec());
    assert_eq!(get.request.method(), "GET");
    assert_eq!(get.request.path(), "/status");
    assert_eq!(get.request.query(), None);
    assert!(get.request.body().is_empty());
    assert!(get.leftover.is_empty());
}

#[test]
fn read_request_rejects_chunked_and_oversized_bodies_with_the_right_status() {
    let chunked = request_error(
        b"POST /control HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec(),
    );
    assert!(matches!(chunked, RequestError::ChunkedUnsupported));
    assert_eq!(chunked.status(), 400);
    assert_eq!(chunked.body(), "chunked request body not supported\n");

    let too_large = request_error(format!(
        "POST /control HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1
    )
    .into_bytes());
    assert!(matches!(too_large, RequestError::TooLargeBody));
    assert_eq!(too_large.status(), 413);
    assert_eq!(too_large.body(), "request body too large\n");

    let malformed = request_error(
        b"POST /control HTTP/1.1\r\nHost: test\r\nContent-Length: nope\r\n\r\n".to_vec(),
    );
    assert!(matches!(malformed, RequestError::Malformed));
    assert_eq!(malformed.status(), 400);
    assert_eq!(malformed.body(), "bad request\n");
}

#[test]
fn chunked_wins_over_content_length_and_duplicate_lengths_are_rejected() {
    let chunked_with_length = request_error(
        format!(
            "POST /control HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        )
        .into_bytes(),
    );
    assert!(matches!(
        chunked_with_length,
        RequestError::ChunkedUnsupported
    ));
    assert_eq!(chunked_with_length.status(), 400);

    let duplicate = request_error(
        b"POST /control HTTP/1.1\r\nHost: test\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nA"
            .to_vec(),
    );
    assert!(matches!(duplicate, RequestError::Malformed));
    assert_eq!(duplicate.status(), 400);

    let single = parsed(
        b"POST /control HTTP/1.1\r\nHost: test\r\nContent-Length: 1\r\n\r\nA".to_vec(),
    );
    assert_eq!(single.request.body(), b"A");
}

#[test]
fn read_request_separates_414_uri_overflow_from_431_header_overflow() {
    let uri_overflow = request_error(format!("GET /{}", "a".repeat(MAX_HEADER_BYTES + 1)).into_bytes());
    assert!(matches!(uri_overflow, RequestError::UriTooLong));
    assert_eq!(uri_overflow.status(), 414);
    assert_eq!(uri_overflow.body(), "request target too long\n");

    let header_overflow = request_error(format!(
        "GET /status HTTP/1.1\r\nX-Pad: {}\r\n\r\n",
        "b".repeat(MAX_HEADER_BYTES)
    )
    .into_bytes());
    assert!(matches!(header_overflow, RequestError::TooLargeHeaders));
    assert_eq!(header_overflow.status(), 431);
    assert_eq!(header_overflow.body(), "request header fields too large\n");

    assert!(http::parse_buffered(&[]).expect("empty buffer parses").is_none());
}

#[test]
fn parse_buffered_rejects_an_oversized_incomplete_header_as_414_431() {
    let uri = http::parse_buffered(&vec![b'a'; MAX_HEADER_BYTES]).expect_err("must reject");
    assert!(matches!(uri, RequestError::UriTooLong));
    assert_eq!(uri.status(), 414);

    let mut partial = b"GET /status HTTP/1.1\r\nX-Pad: ".to_vec();
    partial.extend(std::iter::repeat(b'b').take(MAX_HEADER_BYTES));
    let header = http::parse_buffered(&partial).expect_err("must reject");
    assert!(matches!(header, RequestError::TooLargeHeaders));
    assert_eq!(header.status(), 431);
}

#[test]
fn auth_token_is_trimmed_at_the_boundary() {
    let enabled = Auth::from_token(Some("sekret\n")).expect("non-blank token");
    assert!(enabled.check_bearer(Some("Bearer sekret")).is_ok());
    assert!(enabled.check_bearer(Some("Bearer sekret\n")).is_ok());
}

#[test]
fn query_token_is_percent_decoded() {
    assert_eq!(auth::query_token(Some("token=se%6bret")).as_deref(), Some("sekret"));
    assert_eq!(auth::query_token(Some("token=a+b")).as_deref(), Some("a b"));
    assert_eq!(auth::query_token(Some("other=1&token=x%2Fy")).as_deref(), Some("x/y"));
    assert_eq!(auth::query_token(Some("token=100%")), Some("100%".to_owned()));
}

#[test]
fn response_reason_phrases_are_frozen() {
    for (status, phrase) in [
        (200, "OK"),
        (204, "No Content"),
        (400, "Bad Request"),
        (401, "Unauthorized"),
        (403, "Forbidden"),
        (404, "Not Found"),
        (422, "Unprocessable Entity"),
        (405, "Method Not Allowed"),
        (413, "Payload Too Large"),
        (414, "URI Too Long"),
        (431, "Request Header Fields Too Large"),
        (500, "Internal Server Error"),
        (503, "Service Unavailable"),
    ] {
        assert_eq!(http::reason(status), phrase, "status {status}");
    }
    assert_eq!(http::reason(418), "Error");
}

#[test]
fn healthz_is_ok_only_when_every_gate_is_green() {
    let starting = HealthSnapshot::starting();
    assert_eq!(starting.http_status(), 503);
    assert_eq!(
        starting.healthz_body(),
        "{\"status\":\"starting\",\"reason\":\"starting\",\"detail\":null}"
    );

    let ready = HealthSnapshot::ok(
        GpuHealth::Ok,
        SrtHealth::Listening,
        ControlHealth::Listening,
    );
    assert_eq!(ready.http_status(), 200);
    assert_eq!(ready.healthz_body(), "ok\n");

    let failed = HealthSnapshot::failed(HealthReason::SrtBindFailed, "bind failed");
    assert_eq!(failed.http_status(), 503);
    let body = failed.healthz_body();
    assert!(body.contains("\"status\":\"failed\""), "{body}");
    assert!(body.contains("\"reason\":\"srt_bind_failed\""), "{body}");
    assert!(body.contains("\"detail\":\"bind failed\""), "{body}");
}

#[test]
fn auth_challenge_and_bearer_policy_match_the_wire_contract() {
    assert_eq!(auth::challenge(), (WWW_AUTHENTICATE, UNAUTHORIZED_BODY));
    assert_eq!(WWW_AUTHENTICATE, "Bearer");
    assert_eq!(UNAUTHORIZED_BODY, "unauthorized\n");

    let disabled = Auth::from_token(None).expect("unset token disables auth");
    assert!(!disabled.is_enabled());
    assert!(disabled.check_bearer(None).is_ok());

    assert!(Auth::from_token(Some("   ")).is_err(), "blank token is an error");

    let enabled = Auth::from_token(Some("sekret")).expect("token enables auth");
    assert!(enabled.is_enabled());
    assert!(enabled.check_bearer(None).is_err());
    assert!(enabled.check_bearer(Some("Bearer wrong")).is_err());
    assert!(enabled.check_bearer(Some("sekret")).is_err(), "scheme required");
    assert!(enabled.check_bearer(Some("Bearer sekret")).is_ok());
    assert!(enabled.check_bearer(Some("bearer sekret")).is_ok());

    assert!(enabled
        .check_ws(Some("sekret"), &[], None)
        .expect("query token accepted")
        .selected_subprotocol
        .is_none());
    assert_eq!(
        enabled
            .check_ws(None, &["bearer.sekret"], None)
            .expect("subprotocol accepted")
            .selected_subprotocol
            .as_deref(),
        Some("bearer.sekret")
    );
    assert!(enabled.check_ws(Some("wrong"), &[], None).is_err());

    assert!(constant_time_eq(b"same", b"same"));
    assert!(!constant_time_eq(b"same", b"diff"));
    assert!(!constant_time_eq(b"short", b"longer"));
}

#[cfg(unix)]
#[test]
fn ef1_restrictive_umask_makes_new_files_private() {
    use std::fs::OpenOptions;
    use std::os::unix::fs::PermissionsExt;

    unsafe extern "C" {
        fn umask(mask: u32) -> u32;
    }
    struct UmaskGuard(u32);
    impl Drop for UmaskGuard {
        fn drop(&mut self) {
            unsafe {
                umask(self.0);
            }
        }
    }

    let previous = unsafe { umask(0o027) };
    let _guard = UmaskGuard(previous);

    let path = std::env::temp_dir().join(format!(
        "strimserver-ef1-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after the epoch")
            .as_nanos()
    ));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .expect("create a file under the pinned umask");
    let mode = file
        .metadata()
        .expect("stat the created file")
        .permissions()
        .mode()
        & 0o777;
    drop(file);
    let _ = std::fs::remove_file(&path);

    assert_eq!(mode, 0o640, "umask 0o027 must create files as 0o640, got {mode:o}");
    assert_eq!(mode & 0o007, 0, "created file {mode:o} is world-accessible");
    assert_eq!(mode & 0o020, 0, "created file {mode:o} is group-writable");
}

fn test_ingest_settings(allowed_cns: &[&str]) -> IngestSettings {
    let mut config = Config::default();
    config.ingest_credential_client_cns = allowed_cns.iter().map(|cn| (*cn).to_owned()).collect();
    config.srt_publish_passphrase = SecretString::new(TEST_SRT_PASSPHRASE);
    IngestSettings::from_config(&config)
}

fn default_ingest_settings() -> IngestSettings {
    test_ingest_settings(&["streamer-mac"])
}

fn test_context_with_ingest(
    tls: Arc<TlsServerContext>,
    token: Option<&str>,
    ingest: IngestSettings,
) -> Arc<ControlContext> {
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, _command_rx) = bounded(8);
    Arc::new(ControlContext {
        control: ControlHandle::new(commands, bus),
        auth: Arc::new(Auth::from_token(token).expect("test auth config")),
        metrics: Arc::new(Metrics::new(TEST_BUILD_VERSION, "e2e")),
        health: Arc::new(RwLock::new(HealthSnapshot::starting())),
        telemetry: Arc::new(strimserver_v2::control::telemetry::TelemetryBus::new(16, 8)),
        tls,
        ingest,
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    })
}

fn test_context(tls: Arc<TlsServerContext>, token: Option<&str>) -> Arc<ControlContext> {
    test_context_with_ingest(tls, token, default_ingest_settings())
}

fn start_server(context: Arc<ControlContext>) -> ControlServer {
    ControlServer::start("127.0.0.1:0".parse().expect("loopback address"), context)
        .expect("start control server")
}

fn read_head(client: &mut TestClient, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut head = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out reading response head");
        let mut byte = [0u8; 1];
        let read = client
            .read_some(&mut byte, remaining)
            .expect("read response head byte");
        assert_ne!(
            read,
            0,
            "server closed before response head: {}",
            String::from_utf8_lossy(&head)
        );
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            return String::from_utf8(head).expect("utf8 response head");
        }
        assert!(head.len() <= 64 * 1024, "response head too large");
    }
}

fn read_exact_client(client: &mut TestClient, buffer: &mut [u8], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut offset = 0usize;
    while offset < buffer.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out reading TLS WebSocket frame");
        let read = client
            .read_some(&mut buffer[offset..], remaining)
            .expect("read TLS WebSocket frame");
        assert_ne!(read, 0, "TLS stream closed during WebSocket frame");
        offset += read;
    }
}

fn read_ws_text_frame(client: &mut TestClient, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut header = [0u8; 2];
    read_exact_client(client, &mut header, timeout);
    assert_eq!(header[0] & 0x0f, 1, "expected a text frame");
    assert_eq!(header[1] & 0x80, 0, "server frames are unmasked");
    let mut length = usize::from(header[1] & 0x7f);
    if length == 126 {
        let mut extended = [0u8; 2];
        let remaining = deadline.saturating_duration_since(Instant::now());
        read_exact_client(client, &mut extended, remaining);
        length = usize::from(u16::from_be_bytes(extended));
    } else if length == 127 {
        let mut extended = [0u8; 8];
        let remaining = deadline.saturating_duration_since(Instant::now());
        read_exact_client(client, &mut extended, remaining);
        length = usize::try_from(u64::from_be_bytes(extended)).expect("frame length");
    }
    let mut payload = vec![0u8; length];
    let remaining = deadline.saturating_duration_since(Instant::now());
    read_exact_client(client, &mut payload, remaining);
    String::from_utf8(payload).expect("text frame utf-8")
}

fn ws_handshake(addr: SocketAddr, context: &TlsClientContext) -> (TestClient, String) {
    let mut client = TestClient::connect(addr, context, IO_WAIT).expect("connect websocket");
    client
        .write_all(
            b"GET /subscribe HTTP/1.1\r\n\
              Host: localhost\r\n\
              Upgrade: websocket\r\n\
              Connection: Upgrade\r\n\
              Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
              Sec-WebSocket-Version: 13\r\n\r\n",
        )
        .expect("write handshake");
    let head = read_head(&mut client, IO_WAIT);
    assert!(head.starts_with("HTTP/1.1 101"), "headers: {head}");
    (client, head)
}

fn ws_subscribe(addr: SocketAddr, context: &TlsClientContext) -> (String, String) {
    let (mut client, head) = ws_handshake(addr, context);
    let frame = read_ws_text_frame(&mut client, IO_WAIT);
    (head, frame)
}

fn http_exchange(
    addr: SocketAddr,
    raw: &[u8],
    context: &TlsClientContext,
) -> (String, String) {
    let mut client =
        TestClient::connect(addr, context, IO_WAIT).expect("connect to control server");
    client.write_all(raw).expect("write request");
    let buffer = client.read_to_end(IO_WAIT).expect("read response");
    client.shutdown();
    let text = String::from_utf8_lossy(&buffer).into_owned();
    let split = text.find("\r\n\r\n").expect("response header terminator");
    (text[..split + 4].to_owned(), text[split + 4..].to_owned())
}

fn get(addr: SocketAddr, path: &str, context: &TlsClientContext) -> (String, String) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    http_exchange(addr, request.as_bytes(), context)
}

fn post(
    addr: SocketAddr,
    path: &str,
    body: &str,
    context: &TlsClientContext,
) -> (String, String) {
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    http_exchange(addr, request.as_bytes(), context)
}

fn plaintext_exchange(addr: SocketAddr, raw: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).expect("connect plaintext");
    stream
        .set_read_timeout(Some(IO_WAIT))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(IO_WAIT))
        .expect("write timeout");
    let _ = stream.write_all(raw);
    let _ = stream.flush();
    let mut buffer = Vec::new();
    let _ = stream.read_to_end(&mut buffer);
    buffer
}

fn assert_build_headers(headers: &str) {
    assert!(
        headers.contains(&format!("X-Strimserver-Version: {TEST_BUILD_VERSION}")),
        "missing version header: {headers}"
    );
    assert!(
        headers.contains("X-Strimserver-Commit: e2e"),
        "missing commit header: {headers}"
    );
}

fn assert_client_rejected(
    addr: SocketAddr,
    context: &TlsClientContext,
    label: &str,
) {
    let request = b"GET /status HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
    let started = Instant::now();
    let rejection = match TestClient::connect(addr, context, IO_WAIT) {
        Err(error) => error,
        Ok(mut client) => match client.write_all(request) {
            Err(error) => error,
            Ok(()) => {
                let mut buffer = [0u8; 256];
                match client.read_some(&mut buffer, Duration::from_secs(2)) {
                    Ok(0) => std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed without an HTTP response",
                    ),
                    Ok(count) => panic!(
                        "{label}: server served the request: {}",
                        String::from_utf8_lossy(&buffer[..count])
                    ),
                    Err(error) => error,
                }
            }
        },
    };
    assert_ne!(
        rejection.kind(),
        ErrorKind::TimedOut,
        "{label}: server did not reject promptly: {rejection}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{label}: rejection took {:?}",
        started.elapsed()
    );
}

#[test]
fn control_server_e2e_serves_the_frozen_wire_contract() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, command_rx) = bounded(8);
    let handle = ControlHandle::new(commands, bus.clone());
    let responder = thread::spawn(move || {
        let mut state = ControllerState::new(Duration::ZERO);
        while let Ok(command) = command_rx.recv() {
            let _ = apply_command(&mut state, command);
            state.update_idle(Instant::now());
            bus.publish(state.snapshot());
        }
    });

    let context = Arc::new(ControlContext {
        control: handle,
        auth: Arc::new(Auth::from_token(None).expect("auth disabled")),
        metrics: Arc::new(Metrics::new(TEST_BUILD_VERSION, "e2e")),
        health: Arc::new(RwLock::new(HealthSnapshot::starting())),
        telemetry: Arc::new(
            strimserver_v2::control::telemetry::TelemetryBus::new(16, 8),
        ),
        tls: pki.server_context(),
        ingest: default_ingest_settings(),
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let (headers, body) = get(addr, "/healthz", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 503"), "headers: {headers}");
    assert_build_headers(&headers);
    let health: serde_json::Value = serde_json::from_str(&body).expect("healthz json");
    assert_eq!(health["status"], "starting");

    let (headers, body) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");
    assert_build_headers(&headers);
    let status: serde_json::Value = serde_json::from_str(&body).expect("status json");
    for key in ["paths", "stages", "timer", "health", "instanceIdle"] {
        assert!(status.get(key).is_some(), "missing /status.{key}: {body}");
    }
    assert_instance_idle_shape(&status["instanceIdle"]);
    assert_eq!(status["instanceIdle"]["state"], "boot_grace");
    assert_eq!(status["instanceIdle"]["warnAfterSec"], 1200);
    assert_eq!(status["instanceIdle"]["terminateAfterSec"], 1800);
    let grace_remaining = status["instanceIdle"]["graceRemainingSec"]
        .as_i64()
        .expect("graceRemainingSec integer");
    assert!(
        (1..=600).contains(&grace_remaining),
        "boot grace remaining out of range: {grace_remaining}"
    );
    for key in [
        "restartCount",
        "lastError",
        "lastExit",
        "droppedFrames",
        "reconnectCount",
    ] {
        assert!(
            status["stages"]["single_stage_egress"].get(key).is_some(),
            "missing single_stage_egress.{key}: {body}"
        );
    }

    let (headers, body) = get(addr, "/metrics", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");
    assert_build_headers(&headers);
    assert!(
        body.contains("strimserver_health_status{status=\"starting\"} 1"),
        "metrics: {body}"
    );

    let (headers, body) = post(
        addr,
        "/control",
        r#"{"component":"egress","action":"start","durationSec":60}"#,
        &client_ctx,
    );
    assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
    assert_build_headers(&headers);
    assert!(body.is_empty(), "204 body must be empty, got {body:?}");

    let (headers, body) = post(
        addr,
        "/event",
        r#"{"path":"ingress0","status":"ready"}"#,
        &client_ctx,
    );
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");
    assert_build_headers(&headers);
    assert_eq!(body, r#"{"accepted":true}"#);

    let (_, body) = get(addr, "/status", &client_ctx);
    let status: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(
        status["stages"]["single_stage_egress"]["desired"],
        "running"
    );
    assert_eq!(status["timer"]["state"], "armed");
    assert_instance_idle_shape(&status["instanceIdle"]);
    assert_eq!(status["instanceIdle"]["state"], "egress_running");
    assert_eq!(status["instanceIdle"]["remainingSec"], 0);

    let (headers, frame) = ws_subscribe(addr, &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 101"), "headers: {headers}");
    let lower_headers = headers.to_ascii_lowercase();
    assert!(
        lower_headers.contains(&format!("x-strimserver-version: {TEST_BUILD_VERSION}")),
        "missing version header: {headers}"
    );
    assert!(
        lower_headers.contains("x-strimserver-commit: e2e"),
        "missing commit header: {headers}"
    );
    assert!(
        lower_headers.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
        "headers: {headers}"
    );
    let snapshot: serde_json::Value = serde_json::from_str(&frame).expect("snapshot json");
    for key in ["paths", "stages", "timer", "health", "instanceIdle"] {
        assert!(snapshot.get(key).is_some(), "missing snapshot.{key}: {frame}");
    }
    assert_instance_idle_shape(&snapshot["instanceIdle"]);
    assert_eq!(snapshot["instanceIdle"]["state"], "egress_running");

    server.shutdown();
    drop(server);
    drop(context);
    responder.join().expect("control responder exits");
}

#[test]
fn subscribe_initial_and_update_frames_carry_exact_instance_idle_shape() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, command_rx) = bounded(8);
    let handle = ControlHandle::new(commands, bus.clone());
    let responder = thread::spawn(move || {
        let mut state = ControllerState::new(Duration::ZERO);
        while let Ok(command) = command_rx.recv() {
            let _ = apply_command(&mut state, command);
            state.update_idle(Instant::now());
            bus.publish(state.snapshot());
        }
    });
    let context = Arc::new(ControlContext {
        control: handle,
        auth: Arc::new(Auth::from_token(None).expect("auth disabled")),
        metrics: Arc::new(Metrics::new(TEST_BUILD_VERSION, "e2e")),
        health: Arc::new(RwLock::new(HealthSnapshot::starting())),
        telemetry: Arc::new(
            strimserver_v2::control::telemetry::TelemetryBus::new(16, 8),
        ),
        tls: pki.server_context(),
        ingest: default_ingest_settings(),
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let (mut client, head) = ws_handshake(addr, &client_ctx);
    assert!(head.starts_with("HTTP/1.1 101"), "headers: {head}");

    let initial = read_ws_text_frame(&mut client, IO_WAIT);
    let initial: serde_json::Value = serde_json::from_str(&initial).expect("initial frame json");
    assert_instance_idle_shape(&initial["instanceIdle"]);
    assert_eq!(initial["instanceIdle"]["state"], "boot_grace");

    let (headers, body) = post(
        addr,
        "/control",
        r#"{"component":"egress","action":"start","durationSec":60}"#,
        &client_ctx,
    );
    assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
    assert!(body.is_empty(), "204 body must be empty, got {body:?}");

    let update = read_ws_text_frame(&mut client, IO_WAIT);
    let update: serde_json::Value = serde_json::from_str(&update).expect("update frame json");
    assert_instance_idle_shape(&update["instanceIdle"]);
    assert_eq!(update["instanceIdle"]["state"], "egress_running");
    assert_eq!(update["instanceIdle"]["remainingSec"], 0);
    assert_eq!(update["stages"]["single_stage_egress"]["desired"], "running");

    let started = Instant::now();
    server.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown with a live TLS WebSocket exceeded the bound"
    );
    drop(server);
    drop(client);
    drop(context);
    let _ = responder.join();
}

#[test]
fn ws_oversized_text_frame_is_closed() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();

    let (mut client, _head) = ws_handshake(addr, &client_ctx);
    let _ = read_ws_text_frame(&mut client, IO_WAIT);

    let payload_len = 1024 * 1024usize;
    let mut frame = Vec::with_capacity(payload_len + 14);
    frame.push(0x81);
    frame.push(0x80 | 127);
    frame.extend_from_slice(&(payload_len as u64).to_be_bytes());
    frame.extend_from_slice(&[0, 0, 0, 0]);
    frame.extend(std::iter::repeat_n(0u8, payload_len));
    let mut closed = client.write_all(&frame).is_err();

    let mut scratch = [0u8; 1024];
    let started = Instant::now();
    while !closed && started.elapsed() < IO_WAIT {
        let remaining = IO_WAIT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        match client.read_some(&mut scratch, remaining) {
            Ok(0) => {
                closed = true;
                break;
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == ErrorKind::WouldBlock
                    || error.kind() == ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => {
                closed = true;
                break;
            }
        }
    }
    assert!(closed, "server must close an oversized WebSocket frame");
    server.shutdown();
    drop(server);
}

#[test]
fn ws_slow_reader_receives_latest_snapshot_after_flush_would_block() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, command_rx) = bounded(8);
    let handle = ControlHandle::new(commands, bus.clone());
    let responder = thread::spawn(move || {
        while command_rx.recv().is_ok() {}
    });
    let context = Arc::new(ControlContext {
        control: handle,
        auth: Arc::new(Auth::from_token(None).expect("auth disabled")),
        metrics: Arc::new(Metrics::new(TEST_BUILD_VERSION, "e2e")),
        health: Arc::new(RwLock::new(HealthSnapshot::starting())),
        telemetry: Arc::new(
            strimserver_v2::control::telemetry::TelemetryBus::new(16, 8),
        ),
        tls: pki.server_context(),
        ingest: default_ingest_settings(),
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start_with_send_buffer(
        "127.0.0.1:0".parse().expect("loopback address"),
        context,
        Some(16 * 1024),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let (mut client, _head) = ws_handshake(addr, &client_ctx);
    let _ = read_ws_text_frame(&mut client, IO_WAIT);

    let marker = format!("D03-MARKER-{}", "x".repeat(900_000));
    let mut state = ControllerState::new(Duration::ZERO);
    state.set_last_error(Some(marker));
    bus.publish(state.snapshot());
    thread::sleep(Duration::from_millis(200));

    let frame = read_ws_text_frame(&mut client, Duration::from_secs(6));
    assert!(
        frame.contains("D03-MARKER-"),
        "slow client did not receive the latest snapshot: {} bytes",
        frame.len()
    );

    let mut extra_header = [0u8; 2];
    match client.read_some(&mut extra_header, Duration::from_millis(300)) {
        Ok(0) => panic!("connection closed after one snapshot"),
        Ok(_) => panic!(
            "duplicate WebSocket frame delivered after a blocked write (header {extra_header:?})"
        ),
        Err(error)
            if error.kind() == ErrorKind::WouldBlock
                || error.kind() == ErrorKind::TimedOut => {}
        Err(error) => panic!("unexpected read error after one snapshot: {error}"),
    }

    let second = format!("D16-SECOND-{}", "y".repeat(1024));
    let mut state = ControllerState::new(Duration::ZERO);
    state.set_last_error(Some(second));
    bus.publish(state.snapshot());
    let frame = read_ws_text_frame(&mut client, Duration::from_secs(6));
    assert!(
        frame.contains("D16-SECOND-"),
        "connection was not usable after the blocked write: {} bytes",
        frame.len()
    );

    server.shutdown();
    drop(server);
    let _ = responder.join();
}

#[test]
fn concurrent_ws_close_and_accept_does_not_poison_new_connections() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();

    for _ in 0..40 {
        let mut client = TestClient::connect(addr, &client_ctx, IO_WAIT)
            .expect("connect websocket");
        client
            .write_all(
                b"GET /subscribe HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .expect("write handshake");
        drop(client);

        let (headers, _) = get(addr, "/status", &client_ctx);
        assert!(
            headers.starts_with("HTTP/1.1 200"),
            "a connection accepted after a WS close must still be served: {headers}"
        );
    }

    server.shutdown();
    drop(server);
}

#[test]
fn telemetry_sse_streams_a_framed_event_over_loopback() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, _command_rx) = bounded(8);
    let handle = ControlHandle::new(commands, bus.clone());
    let telemetry = Arc::new(strimserver_v2::control::telemetry::TelemetryBus::new(
        16, 8,
    ));
    let context = Arc::new(ControlContext {
        control: handle,
        auth: Arc::new(Auth::from_token(None).expect("auth disabled")),
        metrics: Arc::new(Metrics::new(TEST_BUILD_VERSION, "e2e")),
        health: Arc::new(RwLock::new(HealthSnapshot::starting())),
        telemetry: telemetry.clone(),
        tls: pki.server_context(),
        ingest: default_ingest_settings(),
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let mut client = TestClient::connect(addr, &client_ctx, IO_WAIT).expect("connect");
    client
        .write_all(b"GET /telemetry HTTP/1.1\r\nHost: test\r\n\r\n")
        .expect("write request");
    let head = read_head(&mut client, IO_WAIT);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Content-Type: text/event-stream"));
    assert!(head.contains("Cache-Control: no-cache"));
    assert!(head.contains("X-Accel-Buffering: no"));
    assert!(!head.to_ascii_lowercase().contains("content-length"));

    telemetry.publish(b"event: trace\ndata: {\"x\":1}\n\n".to_vec());
    let mut event = Vec::new();
    let mut byte = [0u8; 1];
    let deadline = Instant::now() + IO_WAIT;
    while !event.ends_with(b"\n\n") && Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match client.read_some(&mut byte, remaining) {
            Ok(0) => break,
            Ok(_) => event.push(byte[0]),
            Err(error)
                if error.kind() == ErrorKind::WouldBlock
                    || error.kind() == ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    let event = String::from_utf8_lossy(&event);
    assert!(event.contains("event: trace"), "event: {event}");
    assert!(event.contains("data: {\"x\":1}"), "event: {event}");

    let started = Instant::now();
    server.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown with a live TLS SSE stream exceeded the bound"
    );
    drop(server);
    drop(client);
}

#[test]
fn plaintext_control_request_is_rejected_before_http() {
    let pki = TestPki::new();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();

    let response = plaintext_exchange(
        addr,
        b"GET /healthz HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
    );
    assert!(
        !response.windows(5).any(|window| window == b"HTTP/"),
        "plaintext request received an HTTP response: {:?}",
        String::from_utf8_lossy(&response)
    );

    let client_ctx = pki.client_context();
    let (headers, _) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");

    server.shutdown();
    drop(server);
}

#[test]
fn missing_and_untrusted_client_certificates_are_rejected() {
    let pki = TestPki::new();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();

    let anonymous = pki.anonymous_client_context();
    assert_client_rejected(addr, &anonymous, "missing client certificate");

    let rogue = pki.rogue_client_context();
    assert_client_rejected(addr, &rogue, "untrusted client certificate");

    let client_ctx = pki.client_context();
    for path in ["/healthz", "/status", "/metrics"] {
        let (headers, _) = get(addr, path, &client_ctx);
        assert!(
            headers.starts_with("HTTP/1.1 200") || headers.starts_with("HTTP/1.1 503"),
            "{path} returned: {headers}"
        );
    }

    server.shutdown();
    drop(server);
}

#[test]
fn bearer_token_is_only_an_additional_check_after_mtls() {
    let pki = TestPki::new();
    let context = test_context(pki.server_context(), Some("sekret"));
    let mut server = start_server(context);
    let addr = server.local_addr();
    let client_ctx = pki.client_context();

    let (headers, _) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 401"), "headers: {headers}");

    let request = "GET /status HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer sekret\r\nConnection: close\r\n\r\n";
    let (headers, _) = http_exchange(addr, request.as_bytes(), &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");

    let plaintext = plaintext_exchange(
        addr,
        b"GET /status HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer sekret\r\nConnection: close\r\n\r\n",
    );
    assert!(
        !plaintext.windows(5).any(|window| window == b"HTTP/"),
        "bearer token without mTLS received an HTTP response: {:?}",
        String::from_utf8_lossy(&plaintext)
    );

    let anonymous = pki.anonymous_client_context();
    assert_client_rejected(addr, &anonymous, "bearer token without a client certificate");

    server.shutdown();
    drop(server);
}

#[test]
fn tls_partial_reads_and_mid_request_disconnects_are_bounded() {
    let pki = TestPki::new();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();
    let client_ctx = pki.client_context();

    let mut partial = TestClient::connect(addr, &client_ctx, IO_WAIT).expect("connect");
    partial
        .write_all(b"GET /status HTTP/1.1\r\nHost: test\r\n")
        .expect("write request prefix");
    thread::sleep(Duration::from_millis(50));
    partial
        .write_all(b"Connection: close\r\n\r\n")
        .expect("write request suffix");
    let response = partial.read_to_end(IO_WAIT).expect("read response");
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "response: {text}");
    assert!(text.contains("\r\n\r\n"), "response: {text}");

    let mut dropped = TestClient::connect(addr, &client_ctx, IO_WAIT).expect("connect");
    dropped
        .write_all(b"GET /status HTTP/1.1\r\nHost:")
        .expect("write partial request");
    drop(dropped);
    thread::sleep(Duration::from_millis(50));

    let mut raw_partial = TcpStream::connect(addr).expect("connect raw");
    raw_partial
        .set_write_timeout(Some(IO_WAIT))
        .expect("write timeout");
    raw_partial
        .write_all(&[0x16, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00])
        .expect("write partial TLS record");
    drop(raw_partial);
    thread::sleep(Duration::from_millis(50));

    let (headers, _) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");

    server.shutdown();
    drop(server);
}

#[test]
fn stalled_tls_handshakes_are_closed_at_the_io_timeout() {
    let pki = TestPki::new();
    let context = test_context(pki.server_context(), None);
    let mut server = start_server(context);
    let addr = server.local_addr();

    let mut stalled = TcpStream::connect(addr).expect("connect raw");
    stalled
        .set_read_timeout(Some(Duration::from_secs(8)))
        .expect("read timeout");
    stalled
        .set_write_timeout(Some(IO_WAIT))
        .expect("write timeout");
    stalled
        .write_all(&[0x16, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00])
        .expect("write partial TLS record");

    let started = Instant::now();
    let mut scratch = [0u8; 64];
    let closed = match stalled.read(&mut scratch) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error)
            if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut =>
        {
            false
        }
        Err(_) => true,
    };
    assert!(closed, "server kept a stalled TLS handshake open");
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "server closed the handshake before the I/O timeout"
    );
    assert!(
        started.elapsed() < Duration::from_secs(7),
        "server closed the handshake after the I/O timeout bound"
    );

    let client_ctx = pki.client_context();
    let (headers, _) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");

    server.shutdown();
    drop(server);
}

#[test]
fn ingest_credentials_returns_server_descriptor_with_no_store_header() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context_with_ingest(
        pki.server_context(),
        None,
        test_ingest_settings(&["test-controller"]),
    );
    let mut server = start_server(context);
    let addr = server.local_addr();

    let (headers, body) = post(addr, "/ingest/credentials", VALID_CREDENTIAL_BODY, &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200 OK"), "headers: {headers}");
    assert_build_headers(&headers);
    assert!(
        headers.contains("Content-Type: application/json\r\n"),
        "headers: {headers}"
    );
    assert!(
        headers.contains("Cache-Control: no-store\r\n"),
        "headers: {headers}"
    );
    let descriptor: serde_json::Value = serde_json::from_str(&body).expect("descriptor json");
    assert_eq!(descriptor["schema_version"], 1);
    let srt = descriptor["srt"].as_object().expect("srt object");
    let mut keys: Vec<&str> = srt.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "latency_ms",
            "packet_size",
            "passphrase",
            "pbkeylen",
            "port",
            "streamid",
        ]
    );
    assert_eq!(srt["port"], 9000);
    assert_eq!(srt["streamid"], "publish:ingress0");
    assert_eq!(srt["passphrase"], TEST_SRT_PASSPHRASE);
    assert_eq!(srt["pbkeylen"], 16);
    assert_eq!(srt["latency_ms"], 120);
    assert_eq!(srt["packet_size"], 1316);

    server.shutdown();
    drop(server);
}

#[test]
fn ingest_credentials_rejects_malformed_requests_and_all_loss_probes() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context_with_ingest(
        pki.server_context(),
        None,
        test_ingest_settings(&["test-controller"]),
    );
    let mut server = start_server(context);
    let addr = server.local_addr();

    for body in [
        "{not json",
        r#"{"schema_version":2,"probe":{"sent":5,"received":5,"min_rtt_us":1,"median_rtt_us":2,"max_rtt_us":3}}"#,
        r#"{"schema_version":1}"#,
        r#"{"schema_version":1,"probe":{"sent":4,"received":5,"min_rtt_us":1,"median_rtt_us":2,"max_rtt_us":3}}"#,
        r#"{"schema_version":1,"probe":{"sent":5,"received":5,"min_rtt_us":9,"median_rtt_us":2,"max_rtt_us":3}}"#,
    ] {
        let (headers, response_body) = post(addr, "/ingest/credentials", body, &client_ctx);
        assert!(
            headers.starts_with("HTTP/1.1 400 Bad Request"),
            "body {body} headers: {headers}"
        );
        assert!(!response_body.contains(TEST_SRT_PASSPHRASE));
    }

    let lost = r#"{"schema_version":1,"probe":{"sent":5,"received":0,"min_rtt_us":0,"median_rtt_us":0,"max_rtt_us":0}}"#;
    let (headers, response_body) = post(addr, "/ingest/credentials", lost, &client_ctx);
    assert!(
        headers.starts_with("HTTP/1.1 422 Unprocessable Entity"),
        "headers: {headers}"
    );
    assert!(
        response_body.contains("probe received must be nonzero"),
        "body: {response_body}"
    );
    assert!(!response_body.contains(TEST_SRT_PASSPHRASE));

    server.shutdown();
    drop(server);
}

#[test]
fn ingest_credentials_enforces_the_client_common_name_allowlist() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context_with_ingest(
        pki.server_context(),
        None,
        test_ingest_settings(&["streamer-mac"]),
    );
    let mut server = start_server(context);
    let addr = server.local_addr();

    let (headers, response_body) = post(addr, "/ingest/credentials", VALID_CREDENTIAL_BODY, &client_ctx);
    assert!(
        headers.starts_with("HTTP/1.1 403 Forbidden"),
        "headers: {headers}"
    );
    assert!(!response_body.contains(TEST_SRT_PASSPHRASE));
    server.shutdown();
    drop(server);

    let empty_context = test_context_with_ingest(
        pki.server_context(),
        None,
        test_ingest_settings(&[]),
    );
    let mut empty_server = start_server(empty_context);
    let empty_addr = empty_server.local_addr();
    let (headers, _) = post(empty_addr, "/ingest/credentials", VALID_CREDENTIAL_BODY, &client_ctx);
    assert!(
        headers.starts_with("HTTP/1.1 403 Forbidden"),
        "empty allowlist headers: {headers}"
    );
    empty_server.shutdown();
    drop(empty_server);
}

#[test]
fn ingest_credentials_descriptor_redacts_the_passphrase_in_debug_output() {
    let settings = test_ingest_settings(&["test-controller"]);
    let descriptor = settings.descriptor(120);
    let debug = format!("{descriptor:?}");
    assert!(!debug.contains(TEST_SRT_PASSPHRASE));
    assert!(debug.contains("<redacted>"));
    let settings_debug = format!("{settings:?}");
    assert!(!settings_debug.contains(TEST_SRT_PASSPHRASE));
}

#[test]
fn ingest_credentials_authorizes_through_mtls_cn_not_a_bearer_token() {
    let pki = TestPki::new();
    let client_ctx = pki.client_context();
    let context = test_context_with_ingest(
        pki.server_context(),
        Some("sekret"),
        test_ingest_settings(&["test-controller"]),
    );
    let mut server = start_server(context);
    let addr = server.local_addr();

    let (headers, _) = get(addr, "/status", &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 401"), "headers: {headers}");
    let (headers, _) = post(addr, "/ingest/credentials", VALID_CREDENTIAL_BODY, &client_ctx);
    assert!(headers.starts_with("HTTP/1.1 200 OK"), "headers: {headers}");

    server.shutdown();
    drop(server);
}
