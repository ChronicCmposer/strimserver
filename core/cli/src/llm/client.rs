use serde_json::Value;

use crate::config::Config;
use crate::curl::{CurlError, HttpClient, HttpRequest, TransportKind};
use crate::llm::request::{
    ChatRequestInput, ChatRequestSpec, build_chat_request, join_url, session_id, user_agent,
};
use crate::llm::sse::{StreamAssembler, StreamEvent};
use crate::llm::{
    ChatError, ChatErrorClass, ChatMessage, ChatStreamOutcome, StreamMetadata,
};
use crate::signal::Shutdown;
use crate::strimserver::{redact_text, strip_userinfo};

pub const CONNECT_TIMEOUT_MS: u64 = 10_000;
pub const BODY_EXCERPT_BYTES: usize = 4_096;
const READ_CAP_BYTES: usize = 1_048_576;

#[derive(Debug, Clone)]
pub struct InferenceClient {
    pub(crate) base_url: String,
    pub(crate) api_token: String,
    pub(crate) model: String,
    pub(crate) session_id: String,
    pub(crate) http: HttpClient,
}

impl InferenceClient {
    pub fn from_config(config: &Config) -> Result<Self, ChatError> {
        Self::new(
            &config.inference_base_url,
            &config.opencode_api_token,
            &config.model,
        )
    }

    pub fn new(base_url: &str, api_token: &str, model: &str) -> Result<Self, ChatError> {
        let base = base_url.trim();
        if base.is_empty()
            || base
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(invalid_request(
                "inference base URL must be a non-empty URL",
            ));
        }
        let Some(separator) = base.find("://") else {
            return Err(invalid_request(
                "inference base URL must be an absolute URL",
            ));
        };
        let scheme = base[..separator].to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(invalid_request(
                "inference base URL must use http or https",
            ));
        }
        let rest = &base[separator + 3..];
        if rest.is_empty() {
            return Err(invalid_request("inference base URL must include a host"));
        }
        let authority_end = rest
            .find(|character| character == '/' || character == '?' || character == '#')
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty() {
            return Err(invalid_request("inference base URL must include a host"));
        }
        if authority.contains('@') {
            return Err(invalid_request(
                "inference base URL must not contain userinfo",
            ));
        }
        if api_token.trim().is_empty() {
            return Err(invalid_request("inference API token must not be empty"));
        }
        if model.trim().is_empty() || model != model.trim() {
            return Err(invalid_request("inference model must not be empty"));
        }
        let http = HttpClient::new().map_err(|error| {
            let mut mapped = invalid_request("failed to initialize transport");
            mapped.class = ChatErrorClass::Transport;
            mapped.transport_kind = Some(TransportKind::Other);
            mapped.message = strip_userinfo(&error.to_string());
            mapped
        })?;
        Ok(Self {
            base_url: base.to_owned(),
            api_token: api_token.to_owned(),
            model: model.to_owned(),
            session_id: session_id().to_owned(),
            http,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn chat_request_spec(
        &self,
        system_prompt: &str,
        history: &[ChatMessage],
        tools: &[Value],
    ) -> ChatRequestSpec {
        build_chat_request(ChatRequestInput {
            base_url: &self.base_url,
            model: &self.model,
            api_token: &self.api_token,
            session_id: &self.session_id,
            system_prompt,
            messages: history,
            tools,
        })
    }

    pub fn stream_chat(
        &self,
        system_prompt: &str,
        history: &[ChatMessage],
        tools: &[Value],
        observer: &mut dyn FnMut(&StreamEvent),
        shutdown: Option<&Shutdown>,
    ) -> Result<ChatStreamOutcome, ChatError> {
        if shutdown.is_some_and(|flag| flag.is_shutting_down()) {
            return Err(self.aborted_error());
        }
        let spec = self.chat_request_spec(system_prompt, history, tools);
        let body = serde_json::to_vec(&spec.body).map_err(|error| {
            self.simple_error(
                ChatErrorClass::InvalidRequest,
                format!("encode chat request: {error}"),
            )
        })?;
        let mut request = HttpRequest::post(spec.url.clone(), body)
            .connect_timeout_ms(CONNECT_TIMEOUT_MS)
            .max_body_bytes(None);
        for (name, value) in &spec.headers {
            request = request.header(name.clone(), value.clone());
        }
        let shutdown_handle = shutdown.cloned();
        if let Some(handle) = &shutdown_handle {
            request = request.abort(handle.clone());
        }

        let mut assembler = StreamAssembler::new();
        let mut body_buffer = Vec::new();
        let mut body_truncated = false;
        let stream_result = self.http.stream(&request, &mut |chunk| {
            if let Some(handle) = &shutdown_handle {
                if handle.is_shutting_down() {
                    return Err("aborted by shutdown".to_owned());
                }
            }
            if body_buffer.len() < BODY_EXCERPT_BYTES {
                let remaining = BODY_EXCERPT_BYTES - body_buffer.len();
                if chunk.len() > remaining {
                    body_buffer.extend_from_slice(&chunk[..remaining]);
                    body_truncated = true;
                } else {
                    body_buffer.extend_from_slice(chunk);
                }
            } else {
                body_truncated = true;
            }
            assembler.feed_bytes(chunk, &mut *observer);
            if let Some(handle) = &shutdown_handle {
                if handle.is_shutting_down() {
                    return Err("aborted by shutdown".to_owned());
                }
            }
            Ok(())
        });

        let response = match stream_result {
            Ok(response) => response,
            Err(error) => {
                return Err(self.map_transport_error(&spec.url, error, shutdown_handle.as_ref()));
            }
        };

        let log_id = response.header("x-opencode-log-id").map(str::to_owned);
        let retry_after = response.header("retry-after").map(str::to_owned);
        let retry_after_ms = response.header("retry-after-ms").map(str::to_owned);
        if !(200..=299).contains(&response.status) {
            let excerpt = self.excerpt(&body_buffer, body_truncated);
            let class = class_for_status(response.status);
            let message = self.status_message(class, response.status, excerpt.as_deref(), log_id.as_deref());
            return Err(ChatError {
                class,
                http_status: Some(response.status),
                transport_kind: None,
                retry_after,
                retry_after_ms,
                body_excerpt: excerpt,
                log_id,
                message: self.safe(&message),
            });
        }

        assembler.finish(&mut *observer);
        let message = assembler.message();
        let metadata = StreamMetadata {
            http_status: response.status,
            log_id,
            response_id: assembler.response_id().map(str::to_owned),
            model: assembler.model().map(str::to_owned),
            finish_reason: assembler.finish_reason().map(str::to_owned),
            usage: assembler.usage().cloned().unwrap_or_default(),
            rate_limit_headers: collect_rate_limit_headers(&response.headers),
            retry_after,
            retry_after_ms,
        };
        Ok(ChatStreamOutcome { message, metadata })
    }

    pub(crate) fn preflight_excerpt(&self, response: &crate::curl::HttpResponse) -> Option<String> {
        self.excerpt(&response.body, response.truncated)
    }

    pub(crate) fn excerpt(&self, bytes: &[u8], truncated: bool) -> Option<String> {
        if bytes.is_empty() {
            return None;
        }
        let raw = String::from_utf8_lossy(bytes);
        let mut excerpt = truncate_utf8(&raw, BODY_EXCERPT_BYTES);
        if truncated {
            excerpt.push_str("…<truncated>");
        }
        Some(self.safe(&excerpt))
    }

    pub(crate) fn safe(&self, text: &str) -> String {
        strip_userinfo(&redact_text(text, Some(&self.api_token)))
    }

    fn map_transport_error(
        &self,
        url: &str,
        error: CurlError,
        shutdown: Option<&Shutdown>,
    ) -> ChatError {
        let kind = error.transport_kind().unwrap_or(TransportKind::Other);
        if kind == TransportKind::Aborted
            || shutdown.is_some_and(|flag| flag.is_shutting_down())
        {
            return self.aborted_error();
        }
        let safe_url = self.safe(url);
        let reason = self.safe(&error.to_string());
        let message = format!("inference API unreachable at {safe_url}: {reason}");
        ChatError {
            class: ChatErrorClass::Transport,
            http_status: None,
            transport_kind: Some(kind),
            retry_after: None,
            retry_after_ms: None,
            body_excerpt: None,
            log_id: None,
            message,
        }
    }

    fn aborted_error(&self) -> ChatError {
        ChatError {
            class: ChatErrorClass::Aborted,
            http_status: None,
            transport_kind: Some(TransportKind::Aborted),
            retry_after: None,
            retry_after_ms: None,
            body_excerpt: None,
            log_id: None,
            message: "inference request aborted by shutdown".to_owned(),
        }
    }

    fn simple_error(&self, class: ChatErrorClass, message: String) -> ChatError {
        ChatError {
            class,
            http_status: None,
            transport_kind: None,
            retry_after: None,
            retry_after_ms: None,
            body_excerpt: None,
            log_id: None,
            message: self.safe(&message),
        }
    }

    fn status_message(
        &self,
        class: ChatErrorClass,
        status: u16,
        excerpt: Option<&str>,
        log_id: Option<&str>,
    ) -> String {
        let base = match class {
            ChatErrorClass::Http400 => format!("inference API rejected request (HTTP {status})"),
            ChatErrorClass::Http401 => {
                format!("inference API rejected credentials (HTTP {status})")
            }
            ChatErrorClass::Http402 => {
                format!("inference API billing or quota error (HTTP {status})")
            }
            ChatErrorClass::Http403 => {
                format!("inference API forbade request (HTTP {status})")
            }
            ChatErrorClass::Http404 => {
                format!("inference API endpoint not found (HTTP {status})")
            }
            ChatErrorClass::Http410 => {
                format!("inference API model or endpoint gone (HTTP {status})")
            }
            ChatErrorClass::Http413 => {
                format!("inference API request too large (HTTP {status})")
            }
            ChatErrorClass::Http429 => {
                format!("inference API rate limited request (HTTP {status})")
            }
            ChatErrorClass::Http4xx => format!("inference API refused request (HTTP {status})"),
            ChatErrorClass::Http5xx => format!("inference API error (HTTP {status})"),
            _ => format!("inference API returned HTTP {status}"),
        };
        let mut message = base;
        if let Some(excerpt) = excerpt {
            if !excerpt.is_empty() {
                message.push_str(": ");
                message.push_str(excerpt);
            }
        }
        if let Some(log_id) = log_id {
            message.push_str(" [log-id: ");
            message.push_str(log_id);
            message.push(']');
        }
        message
    }
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub(crate) fn class_for_status(status: u16) -> ChatErrorClass {
    match status {
        400 => ChatErrorClass::Http400,
        401 => ChatErrorClass::Http401,
        402 => ChatErrorClass::Http402,
        403 => ChatErrorClass::Http403,
        404 => ChatErrorClass::Http404,
        410 => ChatErrorClass::Http410,
        413 => ChatErrorClass::Http413,
        429 => ChatErrorClass::Http429,
        400..=499 => ChatErrorClass::Http4xx,
        500..=599 => ChatErrorClass::Http5xx,
        _ => ChatErrorClass::InvalidResponse,
    }
}

fn invalid_request(message: &str) -> ChatError {
    ChatError {
        class: ChatErrorClass::InvalidRequest,
        http_status: None,
        transport_kind: None,
        retry_after: None,
        retry_after_ms: None,
        body_excerpt: None,
        log_id: None,
        message: message.to_owned(),
    }
}

fn collect_rate_limit_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("x-ratelimit-") || lower.starts_with("anthropic-ratelimit-")
        })
        .cloned()
        .collect()
}

pub(crate) fn probe_user_agent() -> String {
    user_agent()
}

pub(crate) fn probe_join_url(base_url: &str, path: &str) -> String {
    join_url(base_url, path)
}

pub(crate) const PROBE_READ_CAP_BYTES: usize = READ_CAP_BYTES;
