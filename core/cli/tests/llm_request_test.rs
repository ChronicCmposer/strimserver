use serde_json::{Value, json};
use strimserver_cli::config::Config;
use strimserver_cli::llm::request::{
    CHAT_COMPLETIONS_PATH, SESSION_HEADER, build_chat_request, build_headers, join_url, session_id,
};
use strimserver_cli::llm::{ChatMessage, ChatRequestInput, InferenceClient, ToolCall};

fn test_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user("what is the status?"),
        ChatMessage::assistant(
            "let me check",
            Some("need status tool".to_owned()),
            vec![ToolCall::function(
                "call_1",
                "strimserver_status",
                "{}",
            )],
        ),
        ChatMessage::tool("call_1", "egress: running"),
        ChatMessage::user("thanks"),
    ]
}

fn test_tools() -> Vec<Value> {
    vec![json!({
        "type": "function",
        "function": {
            "name": "strimserver_status",
            "description": "read status",
            "parameters": {"type": "object", "properties": {}}
        }
    })]
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[test]
fn request_headers_match_settled_design() {
    let headers = build_headers("secret-token", "session-123");
    assert_eq!(
        header_value(&headers, "Authorization"),
        Some("Bearer secret-token")
    );
    assert_eq!(
        header_value(&headers, "Content-Type"),
        Some("application/json")
    );
    assert_eq!(
        header_value(&headers, "User-Agent"),
        Some(format!("strimserver-cli/{}", strimserver_cli::VERSION).as_str())
    );
    assert_eq!(
        header_value(&headers, SESSION_HEADER),
        Some("session-123")
    );
    assert_eq!(headers.len(), 4);
}

#[test]
fn body_matches_pinned_parameters_and_omits_forbidden_fields() {
    let messages = test_messages();
    let tools = test_tools();
    let spec = build_chat_request(ChatRequestInput {
        base_url: "https://opencode.ai/inference/go/openai/v1",
        model: "deepseek-v4.1-flash-fast",
        api_token: "tok",
        session_id: "sid",
        system_prompt: "",
        messages: &messages,
        tools: &tools,
    });
    assert_eq!(
        spec.url,
        "https://opencode.ai/inference/go/openai/v1/chat/completions"
    );
    let object = spec.body.as_object().expect("object");
    assert_eq!(object.get("model"), Some(&json!("deepseek-v4.1-flash-fast")));
    assert_eq!(object.get("temperature"), Some(&json!(1.0)));
    assert_eq!(object.get("reasoning_effort"), Some(&json!("low")));
    assert_eq!(object.get("stream"), Some(&json!(true)));
    assert_eq!(
        object.get("stream_options"),
        Some(&json!({"include_usage": true}))
    );
    assert_eq!(object.get("tool_choice"), Some(&json!("auto")));
    assert_eq!(object.get("tools"), Some(&json!(tools)));
    for forbidden in [
        "prompt_cache_key",
        "store",
        "parallel_tool_calls",
        "max_completion_tokens",
    ] {
        assert!(!object.contains_key(forbidden), "forbidden field {forbidden}");
    }
}

#[test]
fn system_message_is_prepended_only_when_non_empty() {
    let messages = vec![ChatMessage::user("hi")];
    let tools: Vec<Value> = Vec::new();
    let without = build_chat_request(ChatRequestInput {
        base_url: "https://example.test/v1",
        model: "m",
        api_token: "t",
        session_id: "s",
        system_prompt: "",
        messages: &messages,
        tools: &tools,
    });
    let wire = without.body["messages"].as_array().expect("messages");
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0], json!({"role": "user", "content": "hi"}));

    let with = build_chat_request(ChatRequestInput {
        base_url: "https://example.test/v1",
        model: "m",
        api_token: "t",
        session_id: "s",
        system_prompt: "be concise",
        messages: &messages,
        tools: &tools,
    });
    let wire = with.body["messages"].as_array().expect("messages");
    assert_eq!(wire.len(), 2);
    assert_eq!(
        wire[0],
        json!({"role": "system", "content": "be concise"})
    );
    assert_eq!(wire[1], json!({"role": "user", "content": "hi"}));
}

#[test]
fn history_serializes_reasoning_tool_calls_and_order() {
    let messages = test_messages();
    let tools: Vec<Value> = Vec::new();
    let spec = build_chat_request(ChatRequestInput {
        base_url: "https://example.test/v1",
        model: "m",
        api_token: "t",
        session_id: "s",
        system_prompt: "sys",
        messages: &messages,
        tools: &tools,
    });
    let wire = spec.body["messages"].as_array().expect("messages");
    assert_eq!(wire.len(), 5);
    assert_eq!(wire[0]["role"], json!("system"));
    assert_eq!(wire[1]["role"], json!("user"));
    assert_eq!(wire[2]["role"], json!("assistant"));
    assert_eq!(wire[2]["content"], json!("let me check"));
    assert_eq!(wire[2]["reasoning_content"], json!("need status tool"));
    assert_eq!(
        wire[2]["tool_calls"],
        json!([{
            "id": "call_1",
            "type": "function",
            "function": {
                "name": "strimserver_status",
                "arguments": "{}"
            }
        }])
    );
    assert_eq!(
        wire[3],
        json!({
            "role": "tool",
            "tool_call_id": "call_1",
            "content": "egress: running"
        })
    );
    assert_eq!(wire[4], json!({"role": "user", "content": "thanks"}));

    let plain_assistant = ChatMessage::Assistant {
        content: None,
        reasoning_content: None,
        tool_calls: Vec::new(),
    };
    let value = plain_assistant.to_json();
    assert_eq!(value["role"], json!("assistant"));
    assert_eq!(value["content"], json!(""));
    assert!(value.get("reasoning_content").is_none());
    assert!(value.get("tool_calls").is_none());
}

#[test]
fn session_uuid_is_stable_and_well_formed() {
    let first = session_id();
    let second = session_id();
    assert_eq!(first, second);
    assert_eq!(first.len(), 36);
    let bytes = first.as_bytes();
    assert_eq!(bytes[8], b'-');
    assert_eq!(bytes[13], b'-');
    assert_eq!(bytes[18], b'-');
    assert_eq!(bytes[23], b'-');
    assert_eq!(bytes[14], b'4');
    assert!(matches!(bytes[19], b'8' | b'9' | b'a' | b'b'));
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            continue;
        }
        assert!(byte.is_ascii_hexdigit());
    }
}

#[test]
fn config_override_changes_base_model_and_client_headers() {
    let mut config =
        Config::with_required("config-token".to_owned(), "https://strimserver.test".to_owned());
    config.inference_base_url = "https://inference.example.test/custom/v1/".to_owned();
    config.model = "custom-wire-model".to_owned();
    let client = InferenceClient::from_config(&config).expect("client");
    let history = vec![ChatMessage::user("hello")];
    let spec = client.chat_request_spec("", &history, &[]);
    assert_eq!(
        spec.url,
        "https://inference.example.test/custom/v1/chat/completions"
    );
    assert_eq!(spec.body["model"], json!("custom-wire-model"));
    assert_eq!(
        header_value(&spec.headers, "Authorization"),
        Some("Bearer config-token")
    );
    assert_eq!(
        header_value(&spec.headers, SESSION_HEADER),
        Some(client.session_id())
    );
    assert_eq!(client.session_id(), session_id());
    assert_eq!(
        join_url("http://127.0.0.1:1/", CHAT_COMPLETIONS_PATH),
        "http://127.0.0.1:1/chat/completions"
    );
    let second = client.chat_request_spec("", &history, &[]);
    assert_eq!(
        header_value(&second.headers, SESSION_HEADER),
        Some(session_id())
    );
}
