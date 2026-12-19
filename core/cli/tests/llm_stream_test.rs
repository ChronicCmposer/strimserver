use std::io::{Read, Write};
use std::net::{Shutdown as SocketShutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use strimserver_cli::llm::request::SESSION_HEADER;
use strimserver_cli::llm::sse::{StreamAssembler, StreamEvent};
use strimserver_cli::llm::{ChatErrorClass, ChatMessage, InferenceClient};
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

fn serve_stream(
    status: &'static str,
    headers: Vec<(String, String)>,
    chunks: Vec<Vec<u8>>,
    pause_ms: u64,
) -> (String, thread::JoinHandle<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let captured = read_request(&mut stream);
        let total: usize = chunks.iter().map(Vec::len).sum();
        let mut output = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {total}\r\nConnection: close\r\n"
        );
        for (name, value) in &headers {
            output.push_str(&format!("{name}: {value}\r\n"));
        }
        output.push_str("\r\n");
        if stream.write_all(output.as_bytes()).is_err() {
            let _ = stream.shutdown(SocketShutdown::Write);
            return captured;
        }
        for (index, chunk) in chunks.iter().enumerate() {
            if index > 0 && pause_ms > 0 {
                thread::sleep(Duration::from_millis(pause_ms));
            }
            if stream.write_all(chunk).is_err() {
                break;
            }
            let _ = stream.flush();
        }
        let _ = stream.shutdown(SocketShutdown::Write);
        captured
    });
    (format!("http://{address}"), handle)
}

fn sse_line(value: Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}

fn closed_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{address}")
}

fn noop_observer(_event: &StreamEvent) {}

#[test]
fn streaming_assembles_events_metadata_usage_and_request() {
    let usage = json!({
        "prompt_tokens": 100,
        "completion_tokens": 30,
        "total_tokens": 130,
        "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 10, "other": 1},
        "completion_tokens_details": {"reasoning_tokens": 12},
        "cost": 0.0012,
        "opencode": {
            "billing_source": "allowance",
            "list_cost": 0.0025,
            "estimated": false,
            "allowance": {"remaining": 5},
            "tokens": {
                "input": 100,
                "output": 30,
                "reasoning": 12,
                "cache_read": 40,
                "cache_write_5m": 10,
                "cache_write_1h": 2
            }
        },
        "unknown_extra": {"ignored": true}
    });
    let chunks = vec![
        sse_line(json!({
            "id": "chatcmpl-1",
            "model": "deepseek-v4.1-flash-fast",
            "choices": [{"index": 0, "delta": {"role": "assistant", "reasoning_content": "think "}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-1",
            "choices": [{"index": 0, "delta": {"content": "Hello"}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-1",
            "choices": [{"index": 0, "delta": {"reasoning_content": "more"}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-1",
            "choices": [{"index": 0, "delta": {"content": " world"}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-1",
            "model": "deepseek-v4.1-flash-fast",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": usage
        })),
        b"data: [DONE]\n\n".to_vec(),
    ];
    let headers = vec![
        ("Content-Type".to_owned(), "text/event-stream".to_owned()),
        ("x-opencode-log-id".to_owned(), "log-123".to_owned()),
        (
            "x-ratelimit-remaining-requests".to_owned(),
            "9".to_owned(),
        ),
        (
            "anthropic-ratelimit-tokens-remaining".to_owned(),
            "100".to_owned(),
        ),
        ("retry-after".to_owned(), "7".to_owned()),
        ("retry-after-ms".to_owned(), "7000".to_owned()),
        ("x-unrelated".to_owned(), "ignored".to_owned()),
    ];
    let (base, server) = serve_stream("200 OK", headers, chunks, 0);
    let client = InferenceClient::new(&format!("{base}/v1"), "test-token", "deepseek-v4.1-flash-fast")
        .expect("client");
    let mut events = Vec::new();
    let outcome = client
        .stream_chat(
            "be brief",
            &[ChatMessage::user("hi")],
            &[json!({"type": "function", "function": {"name": "t"}})],
            &mut |event| events.push(event.clone()),
            None,
        )
        .expect("stream outcome");
    assert_eq!(outcome.message.content, "Hello world");
    assert_eq!(outcome.message.reasoning_content.as_deref(), Some("think more"));
    assert!(outcome.message.tool_calls.is_empty());
    let metadata = &outcome.metadata;
    assert_eq!(metadata.http_status, 200);
    assert_eq!(metadata.log_id.as_deref(), Some("log-123"));
    assert_eq!(metadata.response_id.as_deref(), Some("chatcmpl-1"));
    assert_eq!(metadata.model.as_deref(), Some("deepseek-v4.1-flash-fast"));
    assert_eq!(metadata.finish_reason.as_deref(), Some("stop"));
    assert_eq!(metadata.retry_after.as_deref(), Some("7"));
    assert_eq!(metadata.retry_after_ms.as_deref(), Some("7000"));
    assert_eq!(metadata.rate_limit_headers.len(), 2);
    let usage = &metadata.usage;
    assert_eq!(usage.prompt_tokens, 100);
    assert_eq!(usage.completion_tokens, 30);
    assert_eq!(usage.total_tokens, 130);
    assert_eq!(usage.cached_tokens, 40);
    assert_eq!(usage.cache_write_tokens, 10);
    assert_eq!(usage.reasoning_tokens, 12);
    assert_eq!(usage.cost, Some(0.0012));
    let opencode = usage.opencode.as_ref().expect("opencode usage");
    assert_eq!(opencode.billing_source.as_deref(), Some("allowance"));
    assert_eq!(opencode.list_cost, Some(0.0025));
    assert_eq!(opencode.estimated, Some(false));
    assert_eq!(opencode.allowance, Some(json!({"remaining": 5})));
    let tokens = opencode.tokens.as_ref().expect("opencode tokens");
    assert_eq!(tokens.input, 100);
    assert_eq!(tokens.output, 30);
    assert_eq!(tokens.reasoning, 12);
    assert_eq!(tokens.cache_read, 40);
    assert_eq!(tokens.cache_write_5m, 10);
    assert_eq!(tokens.cache_write_1h, 2);

    let content_events: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Content(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(content_events, vec!["Hello", " world"]);
    let reasoning_events: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Reasoning(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning_events, vec!["think ", "more"]);
    assert!(events
        .iter()
        .any(|event| matches!(event, StreamEvent::Finish(reason) if reason == "stop")));

    let captured = server.join().expect("server");
    assert_eq!(captured.method(), "POST");
    assert_eq!(captured.path(), "/v1/chat/completions");
    assert_eq!(
        captured.header("authorization").as_deref(),
        Some("Bearer test-token")
    );
    assert_eq!(
        captured.header("content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        captured.header("user-agent").as_deref(),
        Some(format!("strimserver-cli/{}", strimserver_cli::VERSION).as_str())
    );
    assert_eq!(
        captured.header(SESSION_HEADER).as_deref(),
        Some(client.session_id())
    );
    let request_body: Value = serde_json::from_slice(&captured.body).expect("request json");
    assert_eq!(request_body["model"], json!("deepseek-v4.1-flash-fast"));
    assert_eq!(request_body["stream"], json!(true));
    assert_eq!(request_body["tool_choice"], json!("auto"));
    assert_eq!(request_body["messages"][0]["role"], json!("system"));
    assert!(request_body.get("prompt_cache_key").is_none());
    assert!(request_body.get("store").is_none());
    assert!(request_body.get("parallel_tool_calls").is_none());
    assert!(request_body.get("max_completion_tokens").is_none());
}

#[test]
fn streaming_assembles_fragmented_parallel_tool_calls() {
    let chunks = vec![
        sse_line(json!({
            "id": "chatcmpl-tools",
            "choices": [{"index": 0, "delta": {
                "content": "ok",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_a",
                    "type": "function",
                    "function": {"name": "get_", "arguments": ""}
                }]
            }}]
        })),
        sse_line(json!({
            "id": "chatcmpl-tools",
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0,
                "function": {"name": "status", "arguments": "{\"x\":"}
            }]}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-tools",
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 1,
                "id": "call_b",
                "type": "function",
                "function": {"name": "current_time", "arguments": ""}
            }]}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-tools",
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0,
                "function": {"arguments": "1}"}
            }]}}]
        })),
        sse_line(json!({
            "id": "chatcmpl-tools",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
        })),
    ];
    let (base, server) = serve_stream(
        "200 OK",
        vec![("Content-Type".to_owned(), "text/event-stream".to_owned())],
        chunks,
        0,
    );
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let mut events = Vec::new();
    let outcome = client
        .stream_chat("", &[ChatMessage::user("go")], &[], &mut |event| events.push(event.clone()), None)
        .expect("outcome");
    assert_eq!(outcome.message.content, "ok");
    assert_eq!(outcome.metadata.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(outcome.message.tool_calls.len(), 2);
    let first = &outcome.message.tool_calls[0];
    assert_eq!(first.id, "call_a");
    assert_eq!(first.kind, "function");
    assert_eq!(first.function.name, "get_status");
    assert_eq!(first.function.arguments, "{\"x\":1}");
    let second = &outcome.message.tool_calls[1];
    assert_eq!(second.id, "call_b");
    assert_eq!(second.function.name, "current_time");
    assert_eq!(second.function.arguments, "");
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::ToolCallDelta { index: 0, name: Some(name), .. } if name == "get_"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::ToolCallDelta { index: 0, arguments: Some(args), .. } if args == "1}"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::ToolCallDelta { index: 1, id: Some(id), .. } if id == "call_b"
    )));
    let _ = server.join();
}

#[test]
fn streaming_closes_on_eof_without_done_or_trailing_newline() {
    let chunk = b"data: {\"id\":\"chatcmpl-eof\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"tail\"},\"finish_reason\":\"stop\"}]}".to_vec();
    let (base, server) = serve_stream(
        "200 OK",
        vec![("Content-Type".to_owned(), "text/event-stream".to_owned())],
        vec![chunk],
        0,
    );
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let outcome = client
        .stream_chat("", &[ChatMessage::user("hi")], &[], &mut noop_observer, None)
        .expect("outcome");
    assert_eq!(outcome.message.content, "tail");
    assert_eq!(outcome.metadata.finish_reason.as_deref(), Some("stop"));
    assert_eq!(outcome.metadata.response_id.as_deref(), Some("chatcmpl-eof"));
    let _ = server.join();
}

#[test]
fn assembler_handles_byte_splits_crlf_keepalives_and_malformed_lines() {
    let raw = concat!(
        ": keepalive\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"héllo\"}}]}\r\n\r\n",
        "data: broken\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\"}}],\"usage\":{\"prompt_tokens\":5,\"prompt_cache_hit_tokens\":2}}\r\n\r\n"
    )
    .as_bytes();
    let mut assembler = StreamAssembler::new();
    let mut events = Vec::new();
    for byte in raw {
        assembler.feed_bytes(&[*byte], &mut |event| events.push(event.clone()));
    }
    assembler.finish(&mut |event| events.push(event.clone()));
    let message = assembler.message();
    assert_eq!(message.content, "héllo");
    assert_eq!(message.reasoning_content.as_deref(), Some("thinking"));
    assert_eq!(assembler.malformed_events(), 1);
    assert!(!assembler.done_seen());
    let usage = assembler.usage().expect("usage");
    assert_eq!(usage.prompt_tokens, 5);
    assert_eq!(usage.cached_tokens, 2);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StreamEvent::Content(text) if text == "héllo"))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StreamEvent::Reasoning(text) if text == "thinking"))
            .count(),
        1
    );
}

#[test]
fn assembler_falls_back_to_id_matching_when_tool_index_is_absent() {
    let raw = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_x\",\"type\":\"function\",\"function\":{\"name\":\"alpha\",\"arguments\":\"{\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"}\"}}]}}]}\n\n",
        "data: [DONE]\n\n"
    )
    .as_bytes();
    let mut assembler = StreamAssembler::new();
    let mut events = Vec::new();
    assembler.feed_bytes(raw, &mut |event| events.push(event.clone()));
    assembler.finish(&mut |_event| {});
    assert!(assembler.done_seen());
    let message = assembler.message();
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].id, "call_x");
    assert_eq!(message.tool_calls[0].function.name, "alpha");
    assert_eq!(message.tool_calls[0].function.arguments, "{}");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolCallDelta { .. }))
            .count(),
        2
    );
}

#[test]
fn streaming_aborts_mid_stream_when_shutdown_is_triggered() {
    let chunks = vec![
        sse_line(json!({"choices": [{"index": 0, "delta": {"content": "first"}}]})),
        sse_line(json!({"choices": [{"index": 0, "delta": {"content": "second"}}]})),
        sse_line(json!({"choices": [{"index": 0, "delta": {"content": "third"}}]})),
    ];
    let (base, server) = serve_stream(
        "200 OK",
        vec![("Content-Type".to_owned(), "text/event-stream".to_owned())],
        chunks,
        400,
    );
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let shutdown = Shutdown::new();
    let trigger = shutdown.clone();
    let mut saw_first = false;
    let error = client
        .stream_chat(
            "",
            &[ChatMessage::user("hi")],
            &[],
            &mut |event| {
                if !saw_first {
                    if let StreamEvent::Content(text) = event {
                        if text == "first" {
                            saw_first = true;
                            trigger.trigger();
                        }
                    }
                }
            },
            Some(&shutdown),
        )
        .expect_err("aborted");
    assert!(saw_first);
    assert!(error.is_aborted());
    assert_eq!(error.class, ChatErrorClass::Aborted);
    let _ = server.join();
}

#[test]
fn streaming_maps_http_statuses_with_excerpt_retry_and_redaction() {
    let cases: Vec<(&'static str, ChatErrorClass)> = vec![
        ("400 Bad Request", ChatErrorClass::Http400),
        ("401 Unauthorized", ChatErrorClass::Http401),
        ("402 Payment Required", ChatErrorClass::Http402),
        ("403 Forbidden", ChatErrorClass::Http403),
        ("404 Not Found", ChatErrorClass::Http404),
        ("410 Gone", ChatErrorClass::Http410),
        ("413 Payload Too Large", ChatErrorClass::Http413),
        ("429 Too Many Requests", ChatErrorClass::Http429),
        ("418 I'm a teapot", ChatErrorClass::Http4xx),
        ("503 Service Unavailable", ChatErrorClass::Http5xx),
    ];
    for (status, expected_class) in cases {
        let body = br#"{"error":{"message":"bad secret-token thing"}}"#.to_vec();
        let headers = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Retry-After".to_owned(), "30".to_owned()),
            ("Retry-After-Ms".to_owned(), "30000".to_owned()),
            ("x-opencode-log-id".to_owned(), "log-err".to_owned()),
        ];
        let (base, server) = serve_stream(status, headers, vec![body], 0);
        let client = InferenceClient::new(&base, "secret-token", "model").expect("client");
        let error = client
            .stream_chat("", &[ChatMessage::user("hi")], &[], &mut noop_observer, None)
            .expect_err("http error");
        assert_eq!(error.class, expected_class, "status {status}");
        assert_eq!(error.http_status, Some(status[..3].parse::<u16>().expect("code")));
        assert_eq!(error.retry_after.as_deref(), Some("30"));
        assert_eq!(error.retry_after_ms.as_deref(), Some("30000"));
        assert_eq!(error.log_id.as_deref(), Some("log-err"));
        let excerpt = error.body_excerpt.as_deref().expect("excerpt");
        assert!(excerpt.contains("bad"));
        assert!(!excerpt.contains("secret-token"));
        assert!(!error.message.contains("secret-token"));
        assert!(error.message.contains("***"));
        let _ = server.join();
    }
}

#[test]
fn streaming_maps_transport_and_abort_errors() {
    let base = closed_base();
    let client = InferenceClient::new(&base, "tok", "model").expect("client");
    let error = client
        .stream_chat("", &[ChatMessage::user("hi")], &[], &mut noop_observer, None)
        .expect_err("transport");
    assert_eq!(error.class, ChatErrorClass::Transport);
    assert_eq!(error.http_status, None);
    assert!(error.transport_kind.is_some());
    assert!(error.message.contains("unreachable"));

    let shutdown = Shutdown::new();
    shutdown.trigger();
    let error = client
        .stream_chat(
            "",
            &[ChatMessage::user("hi")],
            &[],
            &mut noop_observer,
            Some(&shutdown),
        )
        .expect_err("abort");
    assert!(error.is_aborted());
}
