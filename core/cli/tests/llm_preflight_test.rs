use std::io::{Read, Write};
use std::net::{Shutdown as SocketShutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::json;
use strimserver_cli::llm::preflight::{
    parse_models_snapshot, parse_usage_snapshot, PreflightErrorClass,
};
use strimserver_cli::llm::InferenceClient;
use strimserver_cli::signal::Shutdown;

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

    fn header(&self, name: &str) -> Option<String> {
        for line in self.head.lines().skip(1) {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case(name) {
                return Some(value.trim().to_owned());
            }
        }
        None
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

fn serve_once(
    status: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> (String, thread::JoinHandle<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let captured = read_request(&mut stream);
        let mut output = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in &headers {
            output.push_str(&format!("{name}: {value}\r\n"));
        }
        output.push_str("\r\n");
        let _ = stream.write_all(output.as_bytes());
        let _ = stream.write_all(&body);
        let _ = stream.flush();
        let _ = stream.shutdown(SocketShutdown::Write);
        captured
    });
    (format!("http://{address}"), handle)
}

fn closed_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{address}")
}

fn usage_body() -> Vec<u8> {
    json!({
        "usage": {
            "rolling": {"status": "ok", "percent": 12.5, "resetsAt": "2026-12-19T12:00:00Z"},
            "weekly": {"status": "warning", "percent": 80, "resetsAt": "2026-12-25T00:00:00Z"},
            "monthly": {"status": "ok", "percent": 45.25, "resetsAt": "2027-01-01T00:00:00Z"}
        }
    })
    .to_string()
    .into_bytes()
}

#[test]
fn usage_probe_maps_openai_base_to_go_usage_endpoint() {
    let (base, server) = serve_once(
        "200 OK",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        usage_body(),
    );
    let client =
        InferenceClient::new(&format!("{base}/openai/v1/"), "usage-token", "m").expect("client");
    client.probe_usage(None).expect("usage snapshot");
    let captured = server.join().expect("server");
    assert_eq!(captured.method(), "GET");
    assert_eq!(captured.path(), "/v1/usage");
}

#[test]
fn usage_probe_parses_windows_and_sends_auth() {
    let (base, server) = serve_once(
        "200 OK",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        usage_body(),
    );
    let client = InferenceClient::new(&base, "usage-token", "deepseek-v4.1-flash-fast")
        .expect("client");
    let snapshot = client.probe_usage(None).expect("usage snapshot");
    assert_eq!(snapshot.rolling.status, "ok");
    assert_eq!(snapshot.rolling.percent, 12.5);
    assert_eq!(snapshot.rolling.resets_at, "2026-12-19T12:00:00Z");
    assert_eq!(snapshot.weekly.status, "warning");
    assert_eq!(snapshot.weekly.percent, 80.0);
    assert_eq!(snapshot.monthly.percent, 45.25);
    let captured = server.join().expect("server");
    assert_eq!(captured.method(), "GET");
    assert_eq!(captured.path(), "/usage");
    assert_eq!(
        captured.header("authorization").as_deref(),
        Some("Bearer usage-token")
    );
    assert_eq!(
        captured.header("user-agent").as_deref(),
        Some(format!("strimserver-cli/{}", strimserver_cli::VERSION).as_str())
    );
    assert!(captured.body.is_empty());
}

#[test]
fn usage_probe_distinguishes_status_and_transport_failures() {
    let cases: Vec<(&'static str, PreflightErrorClass)> = vec![
        ("401 Unauthorized", PreflightErrorClass::Unauthorized),
        ("403 Forbidden", PreflightErrorClass::Forbidden),
        ("429 Too Many Requests", PreflightErrorClass::RateLimited),
        ("500 Internal Server Error", PreflightErrorClass::Http),
    ];
    for (status, expected) in cases {
        let headers = vec![
            ("Retry-After".to_owned(), "15".to_owned()),
            ("Retry-After-Ms".to_owned(), "15000".to_owned()),
            ("x-opencode-log-id".to_owned(), "log-usage".to_owned()),
        ];
        let (base, server) = serve_once(
            status,
            headers,
            br#"{"error":"nope usage-token"}"#.to_vec(),
        );
        let client = InferenceClient::new(&base, "usage-token", "model").expect("client");
        let error = client.probe_usage(None).expect_err("usage error");
        assert_eq!(error.class, expected, "status {status}");
        assert_eq!(
            error.http_status,
            Some(status[..3].parse::<u16>().expect("code"))
        );
        assert!(error.is_transport() == false);
        assert_eq!(error.retry_after.as_deref(), Some("15"));
        assert_eq!(error.retry_after_ms.as_deref(), Some("15000"));
        assert_eq!(error.log_id.as_deref(), Some("log-usage"));
        let excerpt = error.body_excerpt.as_deref().expect("excerpt");
        assert!(!excerpt.contains("usage-token"));
        assert!(error.message.contains("***"));
        let _ = server.join();
    }

    let base = closed_base();
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let error = client.probe_usage(None).expect_err("transport");
    assert_eq!(error.class, PreflightErrorClass::Transport);
    assert!(error.is_transport());
    assert!(error.message.contains("unreachable"));

    let (base, server) = serve_once(
        "200 OK",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        b"not json".to_vec(),
    );
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let error = client.probe_usage(None).expect_err("malformed");
    assert_eq!(error.class, PreflightErrorClass::InvalidResponse);
    let _ = server.join();
}

#[test]
fn models_probe_verifies_present_model_without_auth() {
    let body = json!({
        "object": "list",
        "data": [
            {"id": "deepseek-v4.1-flash-1214", "object": "model"},
            {"id": "deepseek-v4.1-flash-fast", "object": "model"}
        ]
    })
    .to_string()
    .into_bytes();
    let (base, server) = serve_once(
        "200 OK",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body,
    );
    let client = InferenceClient::new(&base, "secret-token", "deepseek-v4.1-flash-fast")
        .expect("client");
    let snapshot = client.probe_models(None).expect("models snapshot");
    assert_eq!(
        snapshot.models,
        vec![
            "deepseek-v4.1-flash-1214".to_owned(),
            "deepseek-v4.1-flash-fast".to_owned()
        ]
    );
    let captured = server.join().expect("server");
    assert_eq!(captured.method(), "GET");
    assert_eq!(captured.path(), "/models");
    assert!(captured.header("authorization").is_none());
    assert_eq!(
        captured.header("user-agent").as_deref(),
        Some(format!("strimserver-cli/{}", strimserver_cli::VERSION).as_str())
    );
    assert!(captured.body.is_empty());
}

#[test]
fn models_probe_reports_missing_model_distinctly() {
    let body = json!({
        "object": "list",
        "data": [{"id": "deepseek-v4.1-flash-1214", "object": "model"}]
    })
    .to_string()
    .into_bytes();
    let (base, server) = serve_once(
        "200 OK",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body,
    );
    let client = InferenceClient::new(&base, "tok", "deepseek-v4.1-flash-fast").expect("client");
    let error = client.probe_models(None).expect_err("missing model");
    assert_eq!(error.class, PreflightErrorClass::ModelMissing);
    assert!(error.message.contains("deepseek-v4.1-flash-fast"));
    assert_eq!(error.http_status, None);
    let _ = server.join();
}

#[test]
fn models_probe_rejects_malformed_responses() {
    let cases = vec![
        b"not json".to_vec(),
        br#"{"data":"nope"}"#.to_vec(),
        br#"{"data":[{"id":42}]}"#.to_vec(),
        br#"{"data":[{"object":"model"}]}"#.to_vec(),
        br#"[]"#.to_vec(),
    ];
    for body in cases {
        let (base, server) = serve_once(
            "200 OK",
            vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body,
        );
        let client = InferenceClient::new(&base, "tok", "model").expect("client");
        let error = client.probe_models(None).expect_err("malformed");
        assert_eq!(error.class, PreflightErrorClass::InvalidResponse);
        let _ = server.join();
    }
    assert!(parse_usage_snapshot(b"{}").is_err());
    assert!(parse_usage_snapshot(
        br#"{"usage":{"rolling":{"status":"ok","percent":1,"resetsAt":"x"}}}"#
    )
    .is_err());
    assert!(parse_models_snapshot(b"{}", "m").is_err());
}

#[test]
fn preflight_reports_rate_limit_transport_and_abort() {
    let headers = vec![
        ("Retry-After".to_owned(), "22".to_owned()),
        ("Retry-After-Ms".to_owned(), "22000".to_owned()),
    ];
    let (base, server) = serve_once(
        "429 Too Many Requests",
        headers,
        b"slow down".to_vec(),
    );
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let error = client.probe_models(None).expect_err("models 429");
    assert_eq!(error.class, PreflightErrorClass::RateLimited);
    assert_eq!(error.retry_after.as_deref(), Some("22"));
    assert_eq!(error.retry_after_ms.as_deref(), Some("22000"));
    let _ = server.join();

    let base = closed_base();
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let error = client.probe_models(None).expect_err("models transport");
    assert_eq!(error.class, PreflightErrorClass::Transport);

    let shutdown = Shutdown::new();
    shutdown.trigger();
    let error = client
        .probe_usage(Some(&shutdown))
        .expect_err("probe aborted");
    assert!(error.is_aborted());
    assert_eq!(error.class, PreflightErrorClass::Aborted);
}
