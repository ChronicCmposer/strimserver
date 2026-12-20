use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use strimserver_v2::control::auth::{
    self, Auth, UNAUTHORIZED_BODY, WWW_AUTHENTICATE, constant_time_eq,
};
use strimserver_v2::control::http::{self, MAX_BODY_BYTES, MAX_HEADER_BYTES, RequestError};
use strimserver_v2::control::routes::{self, Resolution, Route};
use crossbeam_channel::bounded;
use strimserver_v2::control::server::ControlServer;
use strimserver_v2::control::state::ControllerState;
use strimserver_v2::control::{
    apply_command, CommandError, ControlAction, ControlContext, ControlHandle, StatusBus,
};
use strimserver_v2::control::metrics::Metrics;
use strimserver_v2::health::{
    ControlHealth, GpuHealth, HealthReason, HealthSnapshot, SrtHealth,
};

const IO_WAIT: Duration = Duration::from_secs(5);

const TEST_BUILD_VERSION: &str = "0.0.0";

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

fn ws_subscribe(addr: SocketAddr) -> (String, String) {
    let mut stream = TcpStream::connect(addr).expect("connect websocket");
    stream
        .set_read_timeout(Some(IO_WAIT))
        .expect("websocket read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone websocket"));
    write!(
        stream,
        "GET /subscribe HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
    .expect("write handshake");
    stream.flush().expect("flush handshake");

    let mut head = String::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read handshake line");
        assert!(read > 0, "server closed before the handshake response");
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    (head, read_ws_text_frame(&mut reader))
}

fn read_ws_text_frame<R: Read>(reader: &mut R) -> String {
    let mut header = [0u8; 2];
    reader.read_exact(&mut header).expect("read frame header");
    assert_eq!(header[0] & 0x0f, 1, "expected a text frame");
    assert_eq!(header[1] & 0x80, 0, "server frames are unmasked");
    let mut length = usize::from(header[1] & 0x7f);
    if length == 126 {
        let mut extended = [0u8; 2];
        reader.read_exact(&mut extended).expect("read 16-bit length");
        length = usize::from(u16::from_be_bytes(extended));
    } else if length == 127 {
        let mut extended = [0u8; 8];
        reader.read_exact(&mut extended).expect("read 64-bit length");
        length = usize::try_from(u64::from_be_bytes(extended)).expect("frame length");
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).expect("read frame payload");
    String::from_utf8(payload).expect("text frame utf-8")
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
    ] {
        assert_eq!(
            routes::resolve(method, path),
            Resolution::Route(route),
            "{method} {path}"
        );
    }

    for (method, path) in [("POST", "/status"), ("GET", "/control"), ("GET", "/event")] {
        assert_eq!(
            routes::resolve(method, path),
            Resolution::MethodNotAllowed,
            "{method} {path} must be 405, not 404"
        );
    }

    for path in ["/", "/status/", "/events", "/Status"] {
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
        (404, "Not Found"),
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

fn http_exchange(addr: std::net::SocketAddr, raw: &[u8]) -> (String, String) {
    let mut stream = TcpStream::connect(addr).expect("connect to control server");
    stream.set_read_timeout(Some(IO_WAIT)).expect("read timeout");
    stream
        .set_write_timeout(Some(IO_WAIT))
        .expect("write timeout");
    stream.write_all(raw).expect("write request");
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).expect("read response");
    let text = String::from_utf8_lossy(&buffer).into_owned();
    let split = text.find("\r\n\r\n").expect("response header terminator");
    (text[..split + 4].to_owned(), text[split + 4..].to_owned())
}

fn get(addr: std::net::SocketAddr, path: &str) -> (String, String) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    http_exchange(addr, request.as_bytes())
}

fn post(addr: std::net::SocketAddr, path: &str, body: &str) -> (String, String) {
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    http_exchange(addr, request.as_bytes())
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

#[test]
fn control_server_e2e_serves_the_frozen_wire_contract() {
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
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let (headers, body) = get(addr, "/healthz");
    assert!(headers.starts_with("HTTP/1.1 503"), "headers: {headers}");
    assert_build_headers(&headers);
    let health: serde_json::Value = serde_json::from_str(&body).expect("healthz json");
    assert_eq!(health["status"], "starting");

    let (headers, body) = get(addr, "/status");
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

    let (headers, body) = post(
        addr,
        "/control",
        r#"{"component":"egress","action":"start","durationSec":60}"#,
    );
    assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
    assert_build_headers(&headers);
    assert!(body.is_empty(), "204 body must be empty, got {body:?}");

    let (headers, body) = post(addr, "/event", r#"{"path":"ingress0","status":"ready"}"#);
    assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");
    assert_build_headers(&headers);
    assert_eq!(body, r#"{"accepted":true}"#);

    let (_, body) = get(addr, "/status");
    let status: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(
        status["stages"]["single_stage_egress"]["desired"],
        "running"
    );
    assert_eq!(status["timer"]["state"], "armed");
    assert_instance_idle_shape(&status["instanceIdle"]);
    assert_eq!(status["instanceIdle"]["state"], "egress_running");
    assert_eq!(status["instanceIdle"]["remainingSec"], 0);

    let (headers, frame) = ws_subscribe(addr);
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
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let mut stream = TcpStream::connect(addr).expect("connect websocket");
    stream.set_read_timeout(Some(IO_WAIT)).expect("read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone websocket"));
    write!(
        stream,
        "GET /subscribe HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
    .expect("write handshake");
    stream.flush().expect("flush handshake");
    let mut head = String::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read handshake line");
        assert!(read > 0, "server closed before the handshake response");
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    assert!(head.starts_with("HTTP/1.1 101"), "headers: {head}");

    let initial = read_ws_text_frame(&mut reader);
    let initial: serde_json::Value = serde_json::from_str(&initial).expect("initial frame json");
    assert_instance_idle_shape(&initial["instanceIdle"]);
    assert_eq!(initial["instanceIdle"]["state"], "boot_grace");

    let (headers, body) = post(
        addr,
        "/control",
        r#"{"component":"egress","action":"start","durationSec":60}"#,
    );
    assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
    assert!(body.is_empty(), "204 body must be empty, got {body:?}");

    let update = read_ws_text_frame(&mut reader);
    let update: serde_json::Value = serde_json::from_str(&update).expect("update frame json");
    assert_instance_idle_shape(&update["instanceIdle"]);
    assert_eq!(update["instanceIdle"]["state"], "egress_running");
    assert_eq!(update["instanceIdle"]["remainingSec"], 0);
    assert_eq!(update["stages"]["single_stage_egress"]["desired"], "running");

    server.shutdown();
    drop(server);
    drop(context);
    let _ = responder.join();
}

#[test]
fn ws_oversized_text_frame_is_closed() {
    let bus = Arc::new(StatusBus::new(
        ControllerState::new(Duration::ZERO).snapshot(),
    ));
    let (commands, command_rx) = bounded(8);
    let handle = ControlHandle::new(commands, bus.clone());
    let responder = thread::spawn(move || {
        let mut state = ControllerState::new(Duration::ZERO);
        while let Ok(command) = command_rx.recv() {
            let _ = apply_command(&mut state, command);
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
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context,
    )
    .expect("start control server");
    let addr = server.local_addr();

    let mut stream = TcpStream::connect(addr).expect("connect websocket");
    stream.set_read_timeout(Some(IO_WAIT)).expect("read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone websocket"));
    write!(
        stream,
        "GET /subscribe HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
    .expect("write handshake");
    stream.flush().expect("flush handshake");
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read handshake line");
        assert!(read > 0, "server closed before the handshake response");
        if line == "\r\n" {
            break;
        }
    }
    let _ = read_ws_text_frame(&mut reader);

    let payload_len = 1024 * 1024usize;
    let mut frame = Vec::with_capacity(payload_len + 14);
    frame.push(0x81);
    frame.push(0x80 | 127);
    frame.extend_from_slice(&(payload_len as u64).to_be_bytes());
    frame.extend_from_slice(&[0, 0, 0, 0]);
    frame.extend(std::iter::repeat_n(0u8, payload_len));
    let mut closed = stream.write_all(&frame).is_err();
    let _ = stream.flush();

    let mut scratch = [0u8; 1024];
    let started = Instant::now();
    while !closed && started.elapsed() < IO_WAIT {
        match reader.read(&mut scratch) {
            Ok(0) => {
                closed = true;
                break;
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break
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
    let _ = responder.join();
}

#[test]
fn ws_slow_reader_receives_latest_snapshot_after_flush_would_block() {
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

    let mut stream = TcpStream::connect(addr).expect("connect websocket");
    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .expect("read timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone websocket"));
    write!(
        stream,
        "GET /subscribe HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
    .expect("write handshake");
    stream.flush().expect("flush handshake");
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read handshake line");
        assert!(read > 0, "server closed before the handshake response");
        if line == "\r\n" {
            break;
        }
    }
    let _ = read_ws_text_frame(&mut reader);

    let marker = format!("D03-MARKER-{}", "x".repeat(900_000));
    let mut state = ControllerState::new(Duration::ZERO);
    state.set_last_error(Some(marker));
    bus.publish(state.snapshot());
    thread::sleep(Duration::from_millis(200));

    let frame = read_ws_text_frame(&mut reader);
    assert!(
        frame.contains("D03-MARKER-"),
        "slow client did not receive the latest snapshot: {} bytes",
        frame.len()
    );

    stream
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("short read timeout");
    let mut extra_header = [0u8; 2];
    match reader.read_exact(&mut extra_header) {
        Ok(()) => panic!(
            "duplicate WebSocket frame delivered after a blocked write (header {extra_header:?})"
        ),
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut => {}
        Err(error) => panic!("unexpected read error after one snapshot: {error}"),
    }

    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .expect("restore read timeout");
    let second = format!("D16-SECOND-{}", "y".repeat(1024));
    let mut state = ControllerState::new(Duration::ZERO);
    state.set_last_error(Some(second));
    bus.publish(state.snapshot());
    let frame = read_ws_text_frame(&mut reader);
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
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context,
    )
    .expect("start control server");
    let addr = server.local_addr();

    for _ in 0..40 {
        let stream = TcpStream::connect(addr).expect("connect websocket");
        stream
            .set_read_timeout(Some(IO_WAIT))
            .expect("read timeout");
        let mut writer = stream.try_clone().expect("clone");
        write!(
            writer,
            "GET /subscribe HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .expect("write handshake");
        let _ = writer.flush();
        drop(writer);
        drop(stream);

        let (headers, _) = get(addr, "/status");
        assert!(
            headers.starts_with("HTTP/1.1 200"),
            "a connection accepted after a WS close must still be served: {headers}"
        );
    }

    server.shutdown();
    drop(server);
    let _ = responder.join();
}

#[test]
fn telemetry_sse_streams_a_framed_event_over_loopback() {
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
        version: TEST_BUILD_VERSION.to_owned(),
        commit: "e2e".to_owned(),
    });
    let mut server = ControlServer::start(
        "127.0.0.1:0".parse().expect("loopback address"),
        context.clone(),
    )
    .expect("start control server");
    let addr = server.local_addr();

    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(IO_WAIT))
        .expect("read timeout");
    stream
        .write_all(b"GET /telemetry HTTP/1.1\r\nHost: test\r\n\r\n")
        .expect("write request");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut byte).expect("read head");
        assert_ne!(read, 0, "connection closed before head");
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).expect("utf8 head");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Content-Type: text/event-stream"));
    assert!(head.contains("Cache-Control: no-cache"));
    assert!(head.contains("X-Accel-Buffering: no"));
    assert!(!head.to_ascii_lowercase().contains("content-length"));

    telemetry.publish(b"event: trace\ndata: {\"x\":1}\n\n".to_vec());
    let mut event = Vec::new();
    let deadline = Instant::now() + IO_WAIT;
    while !event.ends_with(b"\n\n") && Instant::now() < deadline {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => event.push(byte[0]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    let event = String::from_utf8_lossy(&event);
    assert!(event.contains("event: trace"), "event: {event}");
    assert!(event.contains("data: {\"x\":1}"), "event: {event}");

    server.shutdown();
}
