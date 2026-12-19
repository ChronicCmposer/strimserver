use serde_json::{Map, Value, json};

pub mod client;
pub mod preflight;
pub mod request;
pub mod sse;

pub use client::InferenceClient;
pub use preflight::{
    ModelsSnapshot, PreflightError, PreflightErrorClass, PreflightReport, QuotaWindow,
    UsageSnapshot,
};
pub use request::{ChatRequestInput, ChatRequestSpec, build_chat_request, session_id};
pub use sse::{StreamAssembler, StreamEvent, parse_usage};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub kind: String,
    pub function: FunctionCall,
}

impl ToolCall {
    pub fn function(id: impl Into<String>, name: impl Into<String>, arguments: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: "function".to_owned(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "type": self.kind,
            "function": {
                "name": self.function.name,
                "arguments": self.function.arguments,
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssistantMessage {
    pub content: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatMessage {
    User {
        content: String,
    },
    Assistant {
        content: Option<String>,
        reasoning_content: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl ChatMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    pub fn assistant(
        content: impl Into<String>,
        reasoning_content: Option<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self::Assistant {
            content: Some(content.into()),
            reasoning_content,
            tool_calls,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::Tool {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
        }
    }

    pub fn from_assistant(message: &AssistantMessage) -> Self {
        Self::Assistant {
            content: Some(message.content.clone()),
            reasoning_content: message.reasoning_content.clone(),
            tool_calls: message.tool_calls.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::User { content } => json!({
                "role": "user",
                "content": content,
            }),
            Self::Assistant {
                content,
                reasoning_content,
                tool_calls,
            } => {
                let mut object = Map::new();
                object.insert("role".to_owned(), json!("assistant"));
                object.insert(
                    "content".to_owned(),
                    json!(content.clone().unwrap_or_default()),
                );
                if !tool_calls.is_empty() {
                    object.insert(
                        "tool_calls".to_owned(),
                        Value::Array(tool_calls.iter().map(ToolCall::to_json).collect()),
                    );
                }
                if let Some(reasoning) = reasoning_content {
                    object.insert("reasoning_content".to_owned(), json!(reasoning));
                }
                Value::Object(object)
            }
            Self::Tool {
                tool_call_id,
                content,
            } => json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": content,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenCodeTokens {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct OpenCodeUsage {
    pub billing_source: Option<String>,
    pub list_cost: Option<f64>,
    pub estimated: Option<bool>,
    pub allowance: Option<Value>,
    pub tokens: Option<OpenCodeTokens>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageMetadata {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost: Option<f64>,
    pub opencode: Option<OpenCodeUsage>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamMetadata {
    pub http_status: u16,
    pub log_id: Option<String>,
    pub response_id: Option<String>,
    pub model: Option<String>,
    pub finish_reason: Option<String>,
    pub usage: UsageMetadata,
    pub rate_limit_headers: Vec<(String, String)>,
    pub retry_after: Option<String>,
    pub retry_after_ms: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatStreamOutcome {
    pub message: AssistantMessage,
    pub metadata: StreamMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatErrorClass {
    Transport,
    Aborted,
    Http400,
    Http401,
    Http402,
    Http403,
    Http404,
    Http410,
    Http413,
    Http429,
    Http4xx,
    Http5xx,
    InvalidResponse,
    InvalidRequest,
}

impl ChatErrorClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Aborted => "aborted",
            Self::Http400 => "http-400",
            Self::Http401 => "http-401",
            Self::Http402 => "http-402",
            Self::Http403 => "http-403",
            Self::Http404 => "http-404",
            Self::Http410 => "http-410",
            Self::Http413 => "http-413",
            Self::Http429 => "http-429",
            Self::Http4xx => "http-4xx",
            Self::Http5xx => "http-5xx",
            Self::InvalidResponse => "invalid-response",
            Self::InvalidRequest => "invalid-request",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatError {
    pub class: ChatErrorClass,
    pub http_status: Option<u16>,
    pub transport_kind: Option<crate::curl::TransportKind>,
    pub retry_after: Option<String>,
    pub retry_after_ms: Option<String>,
    pub body_excerpt: Option<String>,
    pub log_id: Option<String>,
    pub message: String,
}

impl ChatError {
    pub fn is_aborted(&self) -> bool {
        self.class == ChatErrorClass::Aborted
    }

    pub fn is_transport(&self) -> bool {
        self.class == ChatErrorClass::Transport
    }
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ChatError {}
