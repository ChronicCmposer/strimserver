use std::io::{Read, Write};
use std::net::{Shutdown as SocketShutdown, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use strimserver_cli::strimserver::StrimserverClient;
use strimserver_cli::tools::ToolRegistry;
use strimserver_cli::tools::strimserver::{
    EgressState, RawTimerKind, TimerStateView, aggregate_egress, format_countdown, format_target,
    normalize_timer, render_status, sanitize_state,
};

struct Reply {
    status: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

struct Captured {
    head: String,
    body: Vec<u8>,
}

impl Captured {
    fn method(&self) -> String {
        self.head
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned()
    }

    fn path(&self) -> String {
        self.head
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .to_owned()
    }

    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn ok_json(value: Value) -> Reply {
    Reply {
        status: "200 OK",
        headers: vec![("Content-Type", "application/json")],
        body: value.to_string().into_bytes(),
    }
}

fn ok_text(text: &str) -> Reply {
    Reply {
        status: "200 OK",
        headers: Vec::new(),
        body: text.as_bytes().to_vec(),
    }
}

fn error_reply(status: &'static str, text: &str) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: text.as_bytes().to_vec(),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &str) -> usize {
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            return value.trim().parse().unwrap_or(0);
        }
    }
    0
}

fn read_request(stream: &mut TcpStream) -> Captured {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 1024];
    loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..position]).to_string();
            let expected = content_length(&head);
            let mut body = buffer[position + 4..].to_vec();
            while body.len() < expected {
                match stream.read(&mut temp) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => body.extend_from_slice(&temp[..read]),
                }
            }
            body.truncate(expected);
            return Captured { head, body };
        }
        match stream.read(&mut temp) {
            Ok(0) | Err(_) => {
                return Captured {
                    head: String::from_utf8_lossy(&buffer).to_string(),
                    body: Vec::new(),
                };
            }
            Ok(read) => buffer.extend_from_slice(&temp[..read]),
        }
    }
}

fn write_response(stream: &mut TcpStream, reply: &Reply) {
    let mut output = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        output.push_str(&format!("{name}: {value}\r\n"));
    }
    output.push_str("\r\n");
    let _ = stream.write_all(output.as_bytes());
    let _ = stream.write_all(&reply.body);
    let _ = stream.flush();
}

fn serve<F>(expected: usize, handler: F) -> (String, thread::JoinHandle<Vec<Captured>>)
where
    F: Fn(usize, &Captured) -> Reply + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let handle = thread::spawn(move || {
        let mut captured = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while captured.len() < expected && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let request = read_request(&mut stream);
                    let reply = handler(captured.len(), &request);
                    write_response(&mut stream, &reply);
                    let _ = stream.shutdown(SocketShutdown::Write);
                    captured.push(request);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        captured
    });
    (format!("http://{address}"), handle)
}

fn registry_for(base: &str) -> ToolRegistry {
    let client = StrimserverClient::new(base, None).expect("client");
    ToolRegistry::with_client(client)
}

fn closed_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{address}")
}

fn status_body(timer: Option<Value>) -> Value {
    let mut body = serde_json::Map::new();
    body.insert("paths".to_owned(), json!({}));
    body.insert(
        "stages".to_owned(),
        json!({
            "scale_and_egress": {"desired": "running", "actual": "running"},
            "single_stage_egress": {"desired": "running", "actual": "running"}
        }),
    );
    if let Some(timer) = timer {
        body.insert("timer".to_owned(), timer);
    }
    Value::Object(body)
}


fn status_snapshot_body(timer: Value) -> Value {
    json!({
        "paths": {"ingress0": "unknown", "normalized": "unknown"},
        "stages": {
            "mediamtx": {"desired": "stopped", "actual": "stopped"},
            "normalize": {"desired": "stopped", "actual": "stopped"},
            "scale_and_egress": {"desired": "running", "actual": "running"},
            "single_stage_egress": {
                "desired": "running",
                "actual": "running",
                "restartCount": 0,
                "lastError": null,
                "lastExit": null,
                "droppedFrames": 0,
                "reconnectCount": 0
            }
        },
        "timer": timer,
        "health": {
            "status": "ok",
            "supervisor": "healthy",
            "gpu": "ok",
            "srt": "listening",
            "control": "listening",
            "reason": null
        },
        "instanceIdle": {
            "state": "egress_running",
            "remainingSec": 0,
            "idleSec": 0,
            "graceRemainingSec": 0,
            "warnAfterSec": 1200,
            "terminateAfterSec": 1800
        }
    })
}

fn valid_status_with_timer(timer: Option<Value>) -> Value {
    status_body(timer)
}

#[test]
fn status_success_returns_snapshot_json_and_metadata() {
    let body = status_snapshot_body(json!({
        "state": "armed",
        "targetSec": 2700,
        "remainingSec": 2700
    }));
    let reply = body.clone();
    let (base, server) = serve(1, move |_, _| ok_json(reply.clone()));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_status", "");
    assert_eq!(result.title, "strimserver_status");
    let output: Value = serde_json::from_str(&result.output).expect("status json");
    assert_eq!(output, body);
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["reachable"], json!(true));
    assert_eq!(metadata["ok"], json!(true));
    assert_eq!(metadata["timerPresent"], json!(true));
    assert_eq!(metadata["statusTruncated"], json!(false));
    assert_eq!(metadata["status"], body);
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method(), "GET");
    assert_eq!(captured[0].path(), "/status");
}

#[test]
fn status_error_classes_map_to_plugin_text() {
    let cases = vec![
        (
            Reply {
                status: "302 Found",
                headers: vec![("Location", "http://elsewhere/status")],
                body: Vec::new(),
            },
            "strimserver_status: controller redirected request (HTTP 302) — refusing to follow",
        ),
        (
            error_reply("400 Bad Request", "bad"),
            "strimserver_status: controller rejected request (HTTP 400): bad",
        ),
        (
            error_reply("404 Not Found", "missing"),
            "strimserver_status: controller does not expose /status (HTTP 404) — is this a strimserver controller?",
        ),
        (
            error_reply("403 Forbidden", "nope"),
            "strimserver_status: controller refused request (HTTP 403): nope",
        ),
        (
            error_reply("503 Service Unavailable", "boom"),
            "strimserver_status: controller error (HTTP 503): boom",
        ),
        (
            ok_text("not json"),
            "strimserver_status: controller returned an invalid status response: not JSON",
        ),
        (
            ok_json(json!({
                "paths": {"ingress0": "unknown", "normalized": "unknown"},
                "stages": {"mediamtx": null}
            })),
            "strimserver_status: controller returned an invalid status response: invalid shape: invalid type: null, expected struct StageStatus at line 1 column 80",
        ),
    ];

    for (reply, expected) in cases {
        let body = reply.body.clone();
        let status = reply.status;
        let headers = reply.headers.clone();
        let (base, server) = serve(1, move |_, _| Reply {
            status,
            headers: headers.clone(),
            body: body.clone(),
        });
        let registry = registry_for(&base);
        let result = registry.execute_raw("strimserver_status", "{}");
        assert_eq!(result.output, expected);
        let metadata = result.metadata.expect("metadata");
        assert_eq!(metadata["reachable"], json!(true));
        assert_eq!(metadata["ok"], json!(false));
        let captured = server.join().expect("server");
        assert_eq!(captured.len(), 1);
    }
}

#[test]
fn status_transport_failure_appends_no_timer_suffix() {
    let base = closed_base();
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_status", "");
    assert!(result.output.starts_with("strimserver_status: controller unreachable at "));
    assert!(result.output.ends_with(". No timer data available."));
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["reachable"], json!(false));
    assert_eq!(metadata["ok"], json!(false));
    assert!(metadata["error"].as_str().is_some_and(|text| !text.ends_with(". No timer data available.")));
}

#[test]
fn status_truncates_oversized_metadata_but_returns_full_snapshot() {
    let padding = "x".repeat(70_000);
    let mut body = status_snapshot_body(json!({
        "state": "idle",
        "targetSec": 0,
        "remainingSec": 0
    }));
    body["stages"]["single_stage_egress"]["lastError"] = json!(padding);
    let reply = body.clone();
    let (base, server) = serve(1, move |_, _| ok_json(reply.clone()));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_status", "");
    let output: Value = serde_json::from_str(&result.output).expect("status json");
    assert_eq!(output, body);
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["statusTruncated"], json!(true));
    assert!(metadata["status"].is_null());
    let _ = server.join();
}

#[test]
fn status_rendering_cases_match_plugin() {
    let cases: Vec<(Option<Value>, &str)> = vec![
        (None, "timer: idle (controller reports no timer)"),
        (Some(json!({"state": "idle", "targetSec": 7200})), "timer: idle"),
        (
            Some(json!({"state": "armed", "targetSec": 7200, "remainingSec": 100})),
            "timer: armed, target 2h 00m (not counting until egress runs)",
        ),
        (
            Some(json!({"state": "running", "targetSec": 7200, "remainingSec": 2700})),
            "timer: running, 45:00 remaining of 2h 00m",
        ),
        (
            Some(json!({"state": "expired", "targetSec": 7200, "remainingSec": 0})),
            "timer: expired, stop committed (0:00 of 2h 00m); start egress to resume",
        ),
        (
            Some(json!({"state": "weird", "targetSec": 7200})),
            "timer: unknown (state=\"weird\"), target 2h 00m",
        ),
        (Some(json!({})), "timer: unknown (state=<missing>), target 0m"),
        (
            Some(json!({"state": null, "targetSec": 0})),
            "timer: unknown (state=<non-string>), target 0m",
        ),
        (Some(Value::Null), "timer: unknown (state=<invalid>)"),
    ];

    for (timer, timer_line) in cases {
        let status = valid_status_with_timer(timer);
        let summary = render_status(&status).expect("summary");
        assert_eq!(
            summary.text,
            format!("egress: running\n{timer_line}")
        );
    }
}

#[test]
fn status_validation_reports_exact_details() {
    assert_eq!(
        render_status(&json!(null)).unwrap_err(),
        "status is not a JSON object"
    );
    assert_eq!(
        render_status(&json!([])).unwrap_err(),
        "status is not a JSON object"
    );
    assert_eq!(
        render_status(&json!({"stages": {}})).unwrap_err(),
        "paths is not an object"
    );
    assert_eq!(
        render_status(&json!({"paths": {}, "stages": []})).unwrap_err(),
        "stages is not an object"
    );
    assert_eq!(
        render_status(&json!({"paths": {"out": 5}, "stages": {}})).unwrap_err(),
        "paths.out is not a string"
    );
    assert_eq!(
        render_status(&json!({"paths": {}, "stages": {"scale_and_egress": null}})).unwrap_err(),
        "stages.scale_and_egress is not an object"
    );
    assert_eq!(
        render_status(&json!({"paths": {}, "stages": {"scale_and_egress": {"desired": "running"}}}))
            .unwrap_err(),
        "stages.scale_and_egress.actual is not a string"
    );
}

#[test]
fn formatting_helpers_match_plugin_contract() {
    assert_eq!(format_target(7200), "2h 00m");
    assert_eq!(format_target(2700), "45m");
    assert_eq!(format_target(3599), "59m 59s");
    assert_eq!(format_target(7201), "2h 00m 01s");
    assert_eq!(format_target(0), "0m");
    assert_eq!(format_target(1), "1s");
    assert_eq!(format_target(60), "1m");
    assert_eq!(format_target(61), "1m 01s");
    assert_eq!(format_target(3661), "1h 01m 01s");
    assert_eq!(format_target(-5), "0m");

    assert_eq!(format_countdown(0), "0:00");
    assert_eq!(format_countdown(59), "0:59");
    assert_eq!(format_countdown(60), "1:00");
    assert_eq!(format_countdown(3599), "59:59");
    assert_eq!(format_countdown(3600), "1:00:00");
    assert_eq!(format_countdown(3661), "1:01:01");
    assert_eq!(format_countdown(-5), "0:00");
}

#[test]
fn sanitize_state_escapes_and_truncates() {
    assert_eq!(sanitize_state("line\nbreak"), "line\\nbreak");
    assert_eq!(sanitize_state("tab\there"), "tab\\there");
    assert_eq!(sanitize_state("\x00"), "\\x00");
    assert_eq!(sanitize_state("\x1f"), "\\x1F");
    assert_eq!(sanitize_state("héllo"), "héllo");
    assert_eq!(sanitize_state(&"a".repeat(64)), "a".repeat(64));
    assert_eq!(sanitize_state(&"a".repeat(65)), format!("{}…", "a".repeat(64)));
    assert_eq!(
        sanitize_state(&"\n".repeat(33)),
        format!("{}…", "\\n".repeat(32))
    );
}

#[test]
fn timer_normalization_clamps_and_classifies_raw_state() {
    let missing = normalize_timer(&json!({"timer": {}}));
    assert_eq!(missing.state, TimerStateView::Unknown);
    assert_eq!(missing.raw_state.kind, RawTimerKind::Missing);
    assert!(missing.present);

    let non_string = normalize_timer(&json!({"timer": {"state": 5}}));
    assert_eq!(non_string.raw_state.kind, RawTimerKind::NonString);

    let string_unknown = normalize_timer(&json!({"timer": {"state": "bogus", "targetSec": 120}}));
    assert_eq!(string_unknown.state, TimerStateView::Unknown);
    assert_eq!(string_unknown.raw_state.kind, RawTimerKind::String);
    assert_eq!(string_unknown.raw_state.value.as_deref(), Some("bogus"));
    assert_eq!(string_unknown.target_sec, 120);

    let invalid = normalize_timer(&json!({"timer": []}));
    assert_eq!(invalid.raw_state.kind, RawTimerKind::Invalid);

    let clamped = normalize_timer(&json!({
        "timer": {"state": "running", "targetSec": 100.9, "remainingSec": 500.9}
    }));
    assert_eq!(clamped.target_sec, 100);
    assert_eq!(clamped.remaining_sec, 100);

    let idle = normalize_timer(&json!({
        "timer": {"state": "idle", "targetSec": 100, "remainingSec": 50}
    }));
    assert_eq!(idle.remaining_sec, 0);

    let negative = normalize_timer(&json!({
        "timer": {"state": "running", "targetSec": -10, "remainingSec": -5}
    }));
    assert_eq!(negative.target_sec, 0);
    assert_eq!(negative.remaining_sec, 0);
}

#[test]
fn aggregate_egress_priority_and_unknown_handling() {
    let status = json!({
        "stages": {
            "scale_and_egress": {"desired": "running", "actual": "running"},
            "single_stage_egress": {"desired": "running", "actual": "stopped"}
        }
    });
    assert_eq!(
        aggregate_egress(status.as_object().expect("object")),
        EgressState::Running
    );
    let status = json!({
        "stages": {
            "scale_and_egress": {"desired": "running", "actual": "stopped"},
            "single_stage_egress": {"desired": "stopped", "actual": "stopped"}
        }
    });
    assert_eq!(
        aggregate_egress(status.as_object().expect("object")),
        EgressState::Starting
    );
    let status = json!({
        "stages": {
            "scale_and_egress": {"desired": "stopped", "actual": "stopped"},
            "single_stage_egress": {"desired": "stopped", "actual": "stopped"}
        }
    });
    assert_eq!(
        aggregate_egress(status.as_object().expect("object")),
        EgressState::Stopped
    );
    let status = json!({"stages": {"scale_and_egress": {"desired": "running", "actual": 5}}});
    assert_eq!(
        aggregate_egress(status.as_object().expect("object")),
        EgressState::Unknown
    );
    let status = json!({});
    assert_eq!(
        aggregate_egress(status.as_object().expect("object")),
        EgressState::Unknown
    );
}

#[test]
fn timer_arm_posts_exact_body_and_reports_success() {
    let (base, server) = serve(1, |_, _| ok_text("ok"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_timer_arm", r#"{"durationSec":3600}"#);
    assert_eq!(result.title, "strimserver_timer_arm");
    assert_eq!(
        result.output,
        "Timer armed for 1h 00m (3600s). It will count down only once egress is running; it does not start egress."
    );
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method(), "POST");
    assert_eq!(captured[0].path(), "/control");
    assert_eq!(
        String::from_utf8(captured[0].body.clone()).expect("body"),
        r#"{"component":"timer","action":"arm","durationSec":3600}"#
    );
    assert_eq!(
        captured[0].body_json(),
        json!({"component": "timer", "action": "arm", "durationSec": 3600})
    );
}

#[test]
fn timer_arm_and_clear_errors_are_prefixed() {
    let (base, server) = serve(1, |_, _| error_reply("500 Internal Server Error", "boom"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_timer_arm", r#"{"durationSec":60}"#);
    assert_eq!(
        result.output,
        "strimserver_timer_arm: controller error (HTTP 500): boom"
    );
    let _ = server.join();

    let (base, server) = serve(1, |_, _| error_reply("503 Service Unavailable", "busy"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_timer_clear", "{}");
    assert_eq!(
        result.output,
        "strimserver_timer_clear: controller error (HTTP 503): busy"
    );
    let _ = server.join();
}

#[test]
fn timer_arm_bounds_reject_without_network() {
    let base = closed_base();
    let registry = registry_for(&base);
    for arguments in [
        json!({"durationSec": 0}),
        json!({"durationSec": 604801}),
        json!({"durationSec": -5}),
        json!({"durationSec": 2.5}),
        json!({"durationSec": "60"}),
        json!({}),
    ] {
        let result = registry.execute_raw("strimserver_timer_arm", &arguments.to_string());
        assert!(result.output.starts_with("strimserver_timer_arm: "));
        assert!(!result.output.contains("unreachable"));
    }
}

#[test]
fn timer_clear_posts_exact_body_without_duration_field() {
    let (base, server) = serve(1, |_, _| ok_text("ok"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_timer_clear", "");
    assert_eq!(result.title, "strimserver_timer_clear");
    assert_eq!(result.output, "Timer cleared. Egress was not changed.");
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method(), "POST");
    assert_eq!(captured[0].path(), "/control");
    assert_eq!(
        String::from_utf8(captured[0].body.clone()).expect("body"),
        r#"{"component":"timer","action":"clear"}"#
    );
}

#[test]
fn egress_plain_start_posts_without_preflight() {
    let (base, server) = serve(1, |_, _| ok_text("ok"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_egress_start", "");
    assert_eq!(result.title, "strimserver_egress_start");
    assert_eq!(result.output, "Egress start requested.");
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method(), "POST");
    assert_eq!(captured[0].path(), "/control");
    assert_eq!(
        String::from_utf8(captured[0].body.clone()).expect("body"),
        r#"{"component":"egress","action":"start"}"#
    );
}

#[test]
fn egress_plain_start_error_is_prefixed() {
    let (base, server) = serve(1, |_, _| error_reply("500 Internal Server Error", "boom"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_egress_start", "{}");
    assert_eq!(
        result.output,
        "strimserver_egress_start: controller error (HTTP 500): boom"
    );
    let _ = server.join();
}

#[test]
fn egress_duration_start_preflights_then_posts_atomically() {
    let (base, server) = serve(2, |index, _| {
        if index == 0 {
            ok_json(status_body(Some(json!({"state": "idle", "targetSec": 60}))))
        } else {
            ok_text("ok")
        }
    });
    let registry = registry_for(&base);
    let result = registry.execute_raw(
        "strimserver_egress_start",
        r#"{"durationSec":7200}"#,
    );
    assert_eq!(result.title, "strimserver_egress_start");
    assert_eq!(result.output, "Egress start requested with a 2h 00m timer.");
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].method(), "GET");
    assert_eq!(captured[0].path(), "/status");
    assert_eq!(captured[1].method(), "POST");
    assert_eq!(captured[1].path(), "/control");
    assert_eq!(
        captured[1].body_json(),
        json!({"component": "egress", "action": "start", "durationSec": 7200})
    );
    assert_ne!(captured[1].body_json()["component"], "timer");
}

#[test]
fn egress_duration_refuses_absent_and_malformed_timers_without_post() {
    let cases = vec![
        (
            status_body(None),
            "strimserver_egress_start: controller predates the timer wire (no timer in /status); the duration start was not sent. Use a plain egress start or upgrade the controller.",
        ),
        (
            status_body(Some(json!({"targetSec": 60}))),
            "strimserver_egress_start: controller timer is present but malformed (missing); the duration start was not sent.",
        ),
        (
            status_body(Some(json!({"state": 5}))),
            "strimserver_egress_start: controller timer is present but malformed (non-string); the duration start was not sent.",
        ),
        (
            status_body(Some(Value::Null)),
            "strimserver_egress_start: controller timer is present but malformed (invalid); the duration start was not sent.",
        ),
    ];

    for (body, expected) in cases {
        let (base, server) = serve(1, move |_, _| ok_json(body.clone()));
        let registry = registry_for(&base);
        let result = registry.execute_raw(
            "strimserver_egress_start",
            r#"{"durationSec":60}"#,
        );
        assert_eq!(result.output, expected);
        let captured = server.join().expect("server");
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method(), "GET");
        assert_eq!(captured[0].path(), "/status");
    }
}

#[test]
fn egress_duration_preflight_failures_abort_without_post() {
    let cases = vec![
        (
            error_reply("500 Internal Server Error", "boom"),
            "strimserver_egress_start: controller error (HTTP 500): boom",
        ),
        (
            ok_text("definitely not json"),
            "strimserver_egress_start: controller returned an invalid status response: not JSON",
        ),
        (
            ok_json(json!({"timer": {"state": "idle"}})),
            "strimserver_egress_start: controller returned an invalid status response: paths is not an object",
        ),
    ];

    for (reply, expected) in cases {
        let body = reply.body.clone();
        let status = reply.status;
        let headers = reply.headers.clone();
        let (base, server) = serve(1, move |_, _| Reply {
            status,
            headers: headers.clone(),
            body: body.clone(),
        });
        let registry = registry_for(&base);
        let result = registry.execute_raw(
            "strimserver_egress_start",
            r#"{"durationSec":60}"#,
        );
        assert_eq!(result.output, expected);
        let captured = server.join().expect("server");
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method(), "GET");
    }
}

#[test]
fn egress_duration_post_error_is_prefixed() {
    let (base, server) = serve(2, |index, _| {
        if index == 0 {
            ok_json(status_body(Some(json!({"state": "running"}))))
        } else {
            error_reply("500 Internal Server Error", "boom")
        }
    });
    let registry = registry_for(&base);
    let result = registry.execute_raw(
        "strimserver_egress_start",
        r#"{"durationSec":60}"#,
    );
    assert_eq!(
        result.output,
        "strimserver_egress_start: controller error (HTTP 500): boom"
    );
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].method(), "GET");
    assert_eq!(captured[1].method(), "POST");
}

#[test]
fn egress_duration_bounds_reject_without_network() {
    let base = closed_base();
    let registry = registry_for(&base);
    for arguments in [
        json!({"durationSec": 0}),
        json!({"durationSec": 604801}),
        json!({"durationSec": 1.5}),
        json!({"durationSec": null}),
    ] {
        let result = registry.execute_raw("strimserver_egress_start", &arguments.to_string());
        assert_eq!(
            result.output,
            "strimserver_egress_start: durationSec must be an integer in [1, 604800]"
        );
    }
}

#[test]
fn terminate_posts_exact_body_and_reports_success() {
    let (base, server) = serve(1, |_, _| ok_text("ok"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_terminate", "");
    assert_eq!(result.title, "strimserver_terminate");
    assert_eq!(result.output, "Instance termination requested.");
    let captured = server.join().expect("server");
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method(), "POST");
    assert_eq!(captured[0].path(), "/control");
    assert_eq!(
        String::from_utf8(captured[0].body.clone()).expect("body"),
        r#"{"component":"instance","action":"terminate"}"#
    );
}

#[test]
fn terminate_error_is_prefixed() {
    let (base, server) = serve(1, |_, _| error_reply("503 Service Unavailable", "disabled"));
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_terminate", "{}");
    assert_eq!(
        result.output,
        "strimserver_terminate: controller error (HTTP 503): disabled"
    );
    let _ = server.join();
}

#[test]
fn terminate_rejects_non_object_arguments_without_network() {
    let base = closed_base();
    let registry = registry_for(&base);
    let result = registry.execute_raw("strimserver_terminate", "[]");
    assert_eq!(
        result.output,
        "strimserver_terminate: arguments must be a JSON object"
    );
}
