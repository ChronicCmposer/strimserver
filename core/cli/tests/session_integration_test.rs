use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown as SocketShutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use strimserver_cli::config::config_path_from;
use strimserver_cli::session::{ColorProbe, MemoryInput, SessionOptions, run_session};
use strimserver_cli::signal::{Shutdown, ShutdownState};
use strimserver_cli_test_mtls::{
    TlsConnection, accept_tls, pki_dir, tls_listener, write_response as write_tls_response,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "strimserver-cli-session-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

struct TestServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn new_log() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn start_server<F>(
    label: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    handler: F,
) -> TestServer
where
    F: Fn(&Request, &mut TcpStream) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = listener.local_addr().expect("local addr");
    let base = format!("http://{address}");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let log_thread = log.clone();
    let handler = Arc::new(handler);
    let handle = thread::spawn(move || {
        while !stop_thread.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let request = read_request(&mut stream);
                    log_thread.lock().expect("log lock").push(format!(
                        "{label} {} {}",
                        request.method, request.path
                    ));
                    handler(&request, &mut stream);
                    let _ = stream.flush();
                    let _ = stream.shutdown(SocketShutdown::Write);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    TestServer {
        base,
        stop,
        handle: Some(handle),
    }
}

fn parse_request(head: &str, body: Vec<u8>) -> Request {
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    Request { method, path, body }
}

fn start_tls_server<F>(
    label: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    handler: F,
) -> TestServer
where
    F: Fn(&Request, &mut TlsConnection) + Send + Sync + 'static,
{
    let (listener, base) = tls_listener();
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let log_thread = log.clone();
    let handler = Arc::new(handler);
    let handle = thread::spawn(move || {
        while !stop_thread.load(Ordering::SeqCst) {
            match accept_tls(&listener) {
                Ok(Some(mut connection)) => {
                    let (head, body) = connection.read_request();
                    let request = parse_request(&head, body);
                    log_thread.lock().expect("log lock").push(format!(
                        "{label} {} {}",
                        request.method, request.path
                    ));
                    handler(&request, &mut connection);
                }
                Ok(None) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    TestServer {
        base,
        stop,
        handle: Some(handle),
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

fn read_request(stream: &mut TcpStream) -> Request {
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
            return parse_request(&head, body);
        }
        match stream.read(&mut temp) {
            Ok(0) | Err(_) => {
                return Request {
                    method: String::new(),
                    path: String::new(),
                    body: Vec::new(),
                };
            }
            Ok(read) => buffer.extend_from_slice(&temp[..read]),
        }
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn sse_data(value: Value) -> String {
    format!("data: {}\n\n", value.to_string())
}

fn sse_delta_chunk(id: &str, model: &str, delta: Value) -> String {
    sse_data(json!({
        "id": id,
        "model": model,
        "choices": [{"index": 0, "delta": delta}]
    }))
}

fn sse_finish_chunk(id: &str, model: &str, finish: &str) -> String {
    sse_data(json!({
        "id": id,
        "model": model,
        "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]
    }))
}

fn sse_usage_chunk(id: &str, model: &str) -> String {
    sse_data(json!({
        "id": id,
        "model": model,
        "choices": [],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 5},
            "completion_tokens_details": {"reasoning_tokens": 7},
            "cost": 0.0012,
            "opencode": {
                "billing_source": "subscription",
                "list_cost": 0.002,
                "estimated": false,
                "allowance": 12.5,
                "tokens": {
                    "input": 100,
                    "output": 20,
                    "reasoning": 7,
                    "cache_read": 40,
                    "cache_write_5m": 5,
                    "cache_write_1h": 0
                }
            }
        }
    }))
}

fn respond_sse(
    stream: &mut TcpStream,
    extra_headers: &[(&str, &str)],
    chunks: &[String],
) {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str(chunk);
    }
    body.push_str("data: [DONE]\n\n");
    let bytes = body.into_bytes();
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        bytes.len()
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
}

fn usage_body() -> String {
    json!({
        "usage": {
            "rolling": {"status": "ok", "percent": 12.5, "resetsAt": "2026-12-19T12:00:00Z"},
            "weekly": {"status": "warning", "percent": 80, "resetsAt": "2026-12-25T00:00:00Z"},
            "monthly": {"status": "ok", "percent": 45.25, "resetsAt": "2027-01-01T00:00:00Z"}
        }
    })
    .to_string()
}

fn spawn_health(log: Arc<Mutex<Vec<String>>>) -> TestServer {
    start_tls_server("strimserver", log, |request, connection| {
        if request.method == "GET" && request.path == "/healthz" {
            write_tls_response(connection, "200 OK", &[], b"ok");
        } else {
            write_tls_response(connection, "404 Not Found", &[], b"not found");
        }
    })
}

fn spawn_inference<F>(
    log: Arc<Mutex<Vec<String>>>,
    model: &'static str,
    chat: F,
) -> (TestServer, Arc<Mutex<Vec<Value>>>)
where
    F: Fn(usize, &Request, &mut TcpStream) + Send + Sync + 'static,
{
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(AtomicUsize::new(0));
    let bodies_thread = bodies.clone();
    let server = start_server("inference", log, move |request, stream| {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/usage") => write_response(
                stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                usage_body().as_bytes(),
            ),
            ("GET", "/models") => {
                let body = json!({
                    "object": "list",
                    "data": [{"id": model, "object": "model"}]
                })
                .to_string();
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    body.as_bytes(),
                );
            }
            ("POST", "/chat/completions") => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                bodies_thread.lock().expect("bodies").push(body);
                let index = counter.fetch_add(1, Ordering::SeqCst);
                chat(index, request, stream);
            }
            _ => write_response(stream, "404 Not Found", &[], b"not found"),
        }
    });
    (server, bodies)
}

fn respond_simple_success(stream: &mut TcpStream, id: &str, content: &str) {
    let chunks = vec![
        sse_delta_chunk(id, "test-model", json!({"content": content})),
        sse_finish_chunk(id, "test-model", "stop"),
        sse_usage_chunk(id, "test-model"),
    ];
    respond_sse(stream, &[("x-opencode-log-id", "log-simple")], &chunks);
}

fn temp_config(label: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(label);
    let path = config_path_from(Some(dir.path()), None).expect("config path");
    (dir, path)
}

fn write_config(path: &Path, strimserver_base: &str, model: &str, system_prompt: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create config dir");
    }
    let value = json!({
        "opencodeApiToken": "token-123",
        "strimserverBaseUrl": strimserver_base,
        "inferenceBaseUrl": "https://inference.example.com/v1",
        "model": model,
        "systemPrompt": system_prompt
    });
    fs::write(path, value.to_string()).expect("write config");
}

fn options_for(path: &Path, inference_base: &str, shutdown: Shutdown) -> SessionOptions {
    SessionOptions {
        config_path: path.to_path_buf(),
        stdout_is_tty: false,
        term: None,
        color_probe: ColorProbe::Fixed(None),
        shutdown,
        inference_base_url_override: Some(inference_base.to_owned()),
        pki_dir_override: Some(pki_dir()),
    }
}

fn run_with_input(input_text: &str, options: SessionOptions) -> (u8, String, String) {
    let mut input = MemoryInput::new(input_text);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_session(&mut input, &mut out, &mut err, options);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

fn closed_http_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{address}")
}

#[test]
fn bootstrap_prompts_and_writes_config_then_runs() {
    let (_temp, path) = temp_config("bootstrap");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, _bodies) = spawn_inference(
        log.clone(),
        "deepseek-v4.1-flash-fast",
        |_index, _request, stream| respond_simple_success(stream, "resp-boot", "hi"),
    );
    let input_text = format!("tok-boot\n{}\n", health.base);
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input(&input_text, options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("> "));
    assert!(out.contains("[stats] summary"));
    assert!(!out.contains('\x1b'));
    assert!(err.contains("opencodeApiToken:"));
    assert!(err.contains("strimserverBaseUrl"));
    let contents = fs::read_to_string(&path).expect("read bootstrapped config");
    let parsed: Value = serde_json::from_str(&contents).expect("json");
    assert_eq!(parsed["opencodeApiToken"], "tok-boot");
    assert_eq!(parsed["strimserverBaseUrl"], health.base);
    let mode = fs::metadata(&path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn preflight_order_and_eof_graceful_summary() {
    let (_temp, path) = temp_config("order");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, bodies) = spawn_inference(
        log.clone(),
        "test-model",
        |_index, _request, stream| respond_simple_success(stream, "resp-x", "unexpected"),
    );
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert!(out.contains("> "));
    assert!(out.contains("[stats] summary"));
    assert!(out.contains("[stats] usage rolling=12.5% ok"));
    assert!(bodies.lock().expect("bodies").is_empty());
    let entries = log.lock().expect("log").clone();
    assert_eq!(
        entries,
        vec![
            "strimserver GET /healthz".to_owned(),
            "inference GET /usage".to_owned(),
            "inference GET /models".to_owned(),
            "inference GET /usage".to_owned(),
        ]
    );
}

#[test]
fn empty_and_whitespace_prompts_reprompt_without_api_call() {
    let (_temp, path) = temp_config("empty");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, bodies) = spawn_inference(
        log.clone(),
        "test-model",
        |_index, _request, stream| respond_simple_success(stream, "resp-x", "unexpected"),
    );
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("   \n\n\t\n", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert!(out.matches("> ").count() >= 4);
    assert!(out.contains("[stats] summary"));
    assert!(bodies.lock().expect("bodies").is_empty());
}

#[test]
fn invalid_config_and_terminal_color_failures_exit_one_without_ansi() {
    let (_temp, path) = temp_config("invalid");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(&path, "{not json").expect("write bad config");
    let options = options_for(&path, "https://127.0.0.1:1", Shutdown::new());
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.starts_with("strimserver-cli:"));
    assert!(!err.contains('\x1b'));

    let (_temp2, path2) = temp_config("terminal");
    write_config(&path2, "https://127.0.0.1:1", "test-model", "");
    let mut terminal_options = options_for(&path2, "https://127.0.0.1:1", Shutdown::new());
    terminal_options.stdout_is_tty = true;
    terminal_options.term = Some("dumb".to_owned());
    terminal_options.color_probe = ColorProbe::Fixed(Some(8));
    let (code, out, err) = run_with_input("", terminal_options);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("256"));
    assert!(!err.contains('\x1b'));
}

#[test]
fn health_failure_blocks_inference_preflight() {
    let (_temp, path) = temp_config("health");
    let log = new_log();
    let health = start_tls_server("strimserver", log.clone(), |_request, connection| {
        write_tls_response(connection, "500 Internal Server Error", &[], b"down");
    });
    let (inference, _bodies) = spawn_inference(
        log.clone(),
        "test-model",
        |_index, _request, stream| respond_simple_success(stream, "resp-x", "unexpected"),
    );
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("HTTP 500"));
    assert!(!err.contains('\x1b'));
    let entries = log.lock().expect("log").clone();
    assert_eq!(entries, vec!["strimserver GET /healthz".to_owned()]);
}

#[test]
fn usage_failure_classes_are_distinct() {
    let cases = [
        ("401 Unauthorized", "rejected credentials"),
        ("403 Forbidden", "forbade"),
        ("429 Too Many Requests", "rate limited"),
    ];
    for (status, expected) in cases {
        let (_temp, path) = temp_config("usage-fail");
        let log = new_log();
        let health = spawn_health(log.clone());
        let inference = start_server("inference", log.clone(), move |request, stream| {
            if request.path == "/usage" {
                write_response(stream, status, &[("Retry-After", "9")], b"denied");
            } else {
                let body = json!({"object": "list", "data": [{"id": "test-model"}]}).to_string();
                write_response(stream, "200 OK", &[], body.as_bytes());
            }
        });
        write_config(&path, &health.base, "test-model", "");
        let options = options_for(&path, &inference.base, Shutdown::new());
        let (code, out, err) = run_with_input("", options);
        assert_eq!(code, 1, "status {status}");
        assert!(out.is_empty(), "status {status}");
        assert!(err.contains(expected), "status {status}: {err}");
        assert!(err.contains("HTTP"), "status {status}: {err}");
        assert!(!err.contains('\x1b'));
        let entries = log.lock().expect("log").clone();
        assert_eq!(
            entries,
            vec![
                "strimserver GET /healthz".to_owned(),
                "inference GET /usage".to_owned(),
            ],
            "status {status}"
        );
    }

    let (_temp, path) = temp_config("usage-transport");
    let log = new_log();
    let health = spawn_health(log.clone());
    write_config(&path, &health.base, "test-model", "");
    let closed = closed_http_base();
    let options = options_for(&path, &closed, Shutdown::new());
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 1);
    assert!(out.is_empty());
    assert!(err.contains("unreachable"), "{err}");
    let entries = log.lock().expect("log").clone();
    assert_eq!(entries, vec!["strimserver GET /healthz".to_owned()]);
}

#[test]
fn missing_usage_endpoint_does_not_block_session() {
    let (_temp, path) = temp_config("usage-404");
    let log = new_log();
    let health = spawn_health(log.clone());
    let inference = start_server("inference", log, move |request, stream| match request.path.as_str() {
        "/models" => {
            let body = json!({"object": "list", "data": [{"id": "test-model"}]}).to_string();
            write_response(
                stream,
                "200 OK",
                &[("Content-Type", "application/json")],
                body.as_bytes(),
            );
        }
        _ => write_response(
            stream,
            "404 Not Found",
            &[("Content-Type", "application/json")],
            br#"{"error":{"message":"File Not Found","type":"not_found_error","code":404}}"#,
        ),
    });
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty(), "stderr: {err}");
    assert!(out.contains("[stats] summary"), "out: {out}");
    assert!(out.contains("usage unavailable"), "out: {out}");
}

#[test]
fn models_missing_and_malformed_fail_preflight() {
    for (body, expected) in [
        (
            json!({"object": "list", "data": [{"id": "other-model"}]}).to_string(),
            "test-model",
        ),
        ("not json".to_owned(), "invalid response"),
    ] {
        let (_temp, path) = temp_config("models-fail");
        let log = new_log();
        let health = spawn_health(log.clone());
        let inference = start_server("inference", log.clone(), move |request, stream| {
            if request.path == "/usage" {
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    usage_body().as_bytes(),
                );
            } else {
                write_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    body.as_bytes(),
                );
            }
        });
        write_config(&path, &health.base, "test-model", "");
        let options = options_for(&path, &inference.base, Shutdown::new());
        let (code, out, err) = run_with_input("", options);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains(expected), "{err}");
        let entries = log.lock().expect("log").clone();
        assert_eq!(
            entries,
            vec![
                "strimserver GET /healthz".to_owned(),
                "inference GET /usage".to_owned(),
                "inference GET /models".to_owned(),
            ]
        );
    }
}

#[test]
fn multi_turn_tool_loop_streaming_stats_and_reasoning_replay() {
    let (_temp, path) = temp_config("multi");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, bodies) = spawn_inference(log.clone(), "test-model", |index, _request, stream| {
        match index {
            0 => {
                let chunks = vec![
                    sse_delta_chunk("resp-0", "test-model", json!({"reasoning_content": "think-1"})),
                    sse_delta_chunk("resp-0", "test-model", json!({"content": "checking "})),
                    sse_delta_chunk(
                        "resp-0",
                        "test-model",
                        json!({
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": {"name": "current_time", "arguments": "{}"}
                            }]
                        }),
                    ),
                    sse_finish_chunk("resp-0", "test-model", "tool_calls"),
                    sse_usage_chunk("resp-0", "test-model"),
                ];
                respond_sse(
                    stream,
                    &[
                        ("x-opencode-log-id", "log-0"),
                        ("x-ratelimit-remaining", "42"),
                        ("Retry-After", "3"),
                    ],
                    &chunks,
                );
            }
            1 => {
                let chunks = vec![
                    sse_delta_chunk("resp-1", "test-model", json!({"content": "done"})),
                    sse_finish_chunk("resp-1", "test-model", "stop"),
                    sse_usage_chunk("resp-1", "test-model"),
                ];
                respond_sse(stream, &[("x-opencode-log-id", "log-1")], &chunks);
            }
            2 => {
                let chunks = vec![
                    sse_delta_chunk("resp-2", "test-model", json!({"content": "second"})),
                    sse_finish_chunk("resp-2", "test-model", "stop"),
                    sse_usage_chunk("resp-2", "test-model"),
                ];
                respond_sse(stream, &[("x-opencode-log-id", "log-2")], &chunks);
            }
            _ => write_response(stream, "500 Internal Server Error", &[], b"unexpected"),
        }
    });
    write_config(&path, &health.base, "test-model", "sys");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("first\nsecond\n", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert!(!out.contains('\x1b'));
    assert!(out.contains("think-1"));
    assert!(out.contains("checking "));
    assert!(out.contains("done"));
    assert!(out.contains("second"));
    assert!(out.contains("[current_time]\n"));
    assert!(out.contains("  {\"iso\":"));
    assert!(out.contains("[stats] assistant step=1 "));
    assert!(out.contains("[stats] tool step=2 current_time "));
    assert!(out.contains("[stats] assistant step=3 "));
    assert!(out.contains("[stats] assistant step=4 "));
    assert!(out.contains(
        "in=100 cached=40 uncached=60 out=20 reasoning=7 total=120 finish=tool_calls cost=$0.0012 allowance=$12.5 billing=subscription log=log-0 req=resp-0\n"
    ));
    let tool_line = out
        .lines()
        .find(|line| line.starts_with("[stats] tool step=2 current_time "))
        .expect("tool stats line");
    assert!(tool_line.ends_with("s ok"));
    assert!(!out.contains("── assistant step"));
    assert!(!out.contains("── tool step"));
    assert!(!out.contains("ttft"));
    assert!(!out.contains("cache-write"));
    assert!(!out.contains("http 200"));
    assert!(!out.contains("retry="));
    assert!(!out.contains("x-ratelimit-remaining"));
    assert!(!out.contains("opencode  input"));
    assert!(!out.contains("req=resp-0\n\n\n"));
    assert!(!out.contains("ok\n\n\n"));
    assert!(out.contains("turns=2 assistant_steps=3 tool_calls=1"));
    assert!(out.contains("cost=$0.0036 allowance=$12.5 billing=subscription"));
    assert!(out.contains("[stats] usage rolling=12.5% ok"));
    assert!(out.contains("[stats] tools current_time x1"));

    let captured = bodies.lock().expect("bodies").clone();
    assert_eq!(captured.len(), 3);
    let first = &captured[0]["messages"];
    assert_eq!(first[0]["role"], "system");
    assert_eq!(first[0]["content"], "sys");
    assert_eq!(first[1]["role"], "user");
    assert_eq!(first[1]["content"], "first");
    let second = &captured[1]["messages"];
    let assistant = second
        .as_array()
        .expect("array")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant history");
    assert_eq!(assistant["reasoning_content"], "think-1");
    assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
    assert_eq!(assistant["tool_calls"][0]["function"]["name"], "current_time");
    let tool_message = second
        .as_array()
        .expect("array")
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool history");
    assert_eq!(tool_message["tool_call_id"], "call_1");
    assert!(tool_message["content"].as_str().expect("content").starts_with("{\"iso\":"));
    let third = &captured[2]["messages"];
    let roles: Vec<&str> = third
        .as_array()
        .expect("array")
        .iter()
        .map(|message| message["role"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "tool", "assistant", "user"]);
    let log_entries = log.lock().expect("log").clone();
    assert_eq!(
        log_entries
            .iter()
            .filter(|entry| entry.as_str() == "inference GET /usage")
            .count(),
        2
    );
}

#[test]
fn rollback_removes_failed_turn_before_any_tool_call() {
    let (_temp, path) = temp_config("rollback-a");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, bodies) = spawn_inference(log.clone(), "test-model", |index, _request, stream| {
        match index {
            0 => write_response(stream, "500 Internal Server Error", &[], b"boom"),
            1 => respond_simple_success(stream, "resp-ok", "ok"),
            _ => write_response(stream, "500 Internal Server Error", &[], b"unexpected"),
        }
    });
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("bad\nnew\n", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.contains("HTTP 500"));
    assert!(out.contains("ok"));
    let captured = bodies.lock().expect("bodies").clone();
    assert_eq!(captured.len(), 2);
    let messages = captured[1]["messages"].as_array().expect("array");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "new");
}

#[test]
fn rollback_keeps_completed_tool_exchange_after_later_error() {
    let (_temp, path) = temp_config("rollback-b");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, bodies) = spawn_inference(log.clone(), "test-model", |index, _request, stream| {
        match index {
            0 => {
                let chunks = vec![
                    sse_delta_chunk(
                        "resp-0",
                        "test-model",
                        json!({
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_9",
                                "type": "function",
                                "function": {"name": "current_time", "arguments": "{}"}
                            }]
                        }),
                    ),
                    sse_finish_chunk("resp-0", "test-model", "tool_calls"),
                    sse_usage_chunk("resp-0", "test-model"),
                ];
                respond_sse(stream, &[], &chunks);
            }
            1 => write_response(stream, "500 Internal Server Error", &[], b"boom"),
            2 => respond_simple_success(stream, "resp-ok", "done"),
            _ => write_response(stream, "500 Internal Server Error", &[], b"unexpected"),
        }
    });
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, Shutdown::new());
    let (code, out, err) = run_with_input("turn\nnext\n", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.contains("HTTP 500"));
    assert!(out.contains("done"));
    let captured = bodies.lock().expect("bodies").clone();
    assert_eq!(captured.len(), 3);
    let messages = captured[2]["messages"].as_array().expect("array");
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "turn");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["tool_calls"][0]["id"], "call_9");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call_9");
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(messages[3]["content"], "next");
}

#[test]
fn shutdown_midstream_aborts_stream_prints_summary_and_exits_zero() {
    let (_temp, path) = temp_config("shutdown");
    let log = new_log();
    let health = spawn_health(log.clone());
    let shutdown = Shutdown::new();
    let shutdown_server = shutdown.clone();
    let (inference, _bodies) = spawn_inference(
        log.clone(),
        "test-model",
        move |_index, _request, stream| {
            let first = sse_delta_chunk("resp-s", "test-model", json!({"content": "partial"}));
            let rest = format!(
                "{}{}data: [DONE]\n\n",
                sse_finish_chunk("resp-s", "test-model", "stop"),
                sse_usage_chunk("resp-s", "test-model")
            );
            let body_len = first.len() + rest.len();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {body_len}\r\nConnection: close\r\nx-opencode-log-id: log-s\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(first.as_bytes());
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(60));
            shutdown_server.trigger();
            thread::sleep(Duration::from_millis(150));
            let _ = stream.write_all(rest.as_bytes());
            let _ = stream.flush();
        },
    );
    write_config(&path, &health.base, "test-model", "");
    let options = options_for(&path, &inference.base, shutdown.clone());
    let (code, out, err) = run_with_input("hello\n", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert!(out.contains("partial"));
    assert!(out.contains("[stats] summary"));
    assert!(out.contains("turns=1 assistant_steps=0 tool_calls=0"));
    assert!(out.contains("[stats] usage rolling=12.5% ok"));
    assert_eq!(shutdown.state(), ShutdownState::ShuttingDown);
    assert_eq!(shutdown.trigger(), ShutdownState::ForceExit);
    assert!(shutdown.force_exit_requested());
    let entries = log.lock().expect("log").clone();
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.as_str() == "inference GET /usage")
            .count(),
        2
    );
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.as_str() == "inference POST /chat/completions")
            .count(),
        1
    );
}

#[test]
fn tty_output_uses_ansi_while_stderr_stays_plain() {
    let (_temp, path) = temp_config("tty");
    let log = new_log();
    let health = spawn_health(log.clone());
    let (inference, _bodies) = spawn_inference(
        log.clone(),
        "test-model",
        |_index, _request, stream| respond_simple_success(stream, "resp-x", "unexpected"),
    );
    write_config(&path, &health.base, "test-model", "");
    let mut options = options_for(&path, &inference.base, Shutdown::new());
    options.stdout_is_tty = true;
    options.term = Some("xterm-256color".to_owned());
    options.color_probe = ColorProbe::Fixed(Some(256));
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert!(out.contains("\x1b[38;5;"));
    assert!(out.contains("[stats] summary wall=00:00:00 turns=0"));
}

#[test]
fn aborted_startup_summary_has_single_trailing_newline() {
    let (_temp, path) = temp_config("aborted-startup");
    let shutdown = Shutdown::new();
    assert_eq!(shutdown.trigger(), ShutdownState::ShuttingDown);
    let options = options_for(&path, &closed_http_base(), shutdown);
    let (code, out, err) = run_with_input("", options);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(
        out,
        concat!(
            "[stats] summary wall=00:00:00 turns=0 assistant_steps=0 tool_calls=0 in=0 cached=0 uncached=0 out=0 reasoning=0 total=0 cost=$0\n",
            "[stats] usage unavailable (aborted during startup)\n",
            "[stats] tools none\n",
        )
    );
}
