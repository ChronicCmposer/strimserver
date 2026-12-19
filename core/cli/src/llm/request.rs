use std::io::Read;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::llm::ChatMessage;

pub const CHAT_COMPLETIONS_PATH: &str = "/chat/completions";
pub const TEMPERATURE: f64 = 1.0;
pub const REASONING_EFFORT: &str = "low";
pub const TOOL_CHOICE: &str = "auto";
pub const SESSION_HEADER: &str = "x-opencode-session";

static SESSION_ID: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

pub struct ChatRequestInput<'a> {
    pub base_url: &'a str,
    pub model: &'a str,
    pub api_token: &'a str,
    pub session_id: &'a str,
    pub system_prompt: &'a str,
    pub messages: &'a [ChatMessage],
    pub tools: &'a [Value],
}

pub fn user_agent() -> String {
    format!("strimserver-cli/{}", crate::VERSION)
}

pub fn join_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

pub fn session_id() -> &'static str {
    SESSION_ID.get_or_init(generate_uuid_v4)
}

pub fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        let pid = std::process::id() as u64;
        let mut seed = nanos ^ (pid << 32) ^ 0x9e37_79b9_7f4a_7c15;
        for chunk in bytes.chunks_mut(8) {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mixed = splitmix64(seed);
            let raw = mixed.to_le_bytes();
            for (slot, source) in chunk.iter_mut().zip(raw.iter()) {
                *slot = *source;
            }
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_uuid(&bytes)
}

fn fill_random(bytes: &mut [u8]) -> bool {
    let Ok(mut file) = std::fs::File::open("/dev/urandom") else {
        return false;
    };
    file.read_exact(bytes).is_ok()
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    let mut output = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            output.push('-');
        }
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

pub fn build_headers(api_token: &str, session_id: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_owned(), format!("Bearer {api_token}")),
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("User-Agent".to_owned(), user_agent()),
        (SESSION_HEADER.to_owned(), session_id.to_owned()),
    ]
}

pub fn build_body(
    model: &str,
    system_prompt: &str,
    messages: &[ChatMessage],
    tools: &[Value],
) -> Value {
    let mut wire_messages = Vec::with_capacity(messages.len() + 1);
    if !system_prompt.is_empty() {
        wire_messages.push(json!({
            "role": "system",
            "content": system_prompt,
        }));
    }
    for message in messages {
        wire_messages.push(message.to_json());
    }
    json!({
        "model": model,
        "messages": wire_messages,
        "tools": tools,
        "temperature": TEMPERATURE,
        "reasoning_effort": REASONING_EFFORT,
        "stream": true,
        "stream_options": {
            "include_usage": true,
        },
        "tool_choice": TOOL_CHOICE,
    })
}

pub fn build_chat_request(input: ChatRequestInput<'_>) -> ChatRequestSpec {
    ChatRequestSpec {
        url: join_url(input.base_url, CHAT_COMPLETIONS_PATH),
        headers: build_headers(input.api_token, input.session_id),
        body: build_body(
            input.model,
            input.system_prompt,
            input.messages,
            input.tools,
        ),
    }
}
