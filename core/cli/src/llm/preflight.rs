use std::fmt;

use serde_json::Value;

use crate::curl::{CurlError, HttpRequest, HttpResponse, TransportKind};
use crate::llm::client::{
    CONNECT_TIMEOUT_MS, PROBE_READ_CAP_BYTES, InferenceClient, probe_join_url,
    probe_user_agent,
};
use crate::signal::Shutdown;

pub const PREFLIGHT_TIMEOUT_MS: u64 = CONNECT_TIMEOUT_MS;

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub status: String,
    pub percent: f64,
    pub resets_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageSnapshot {
    pub rolling: QuotaWindow,
    pub weekly: QuotaWindow,
    pub monthly: QuotaWindow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelsSnapshot {
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreflightReport {
    pub usage: UsageSnapshot,
    pub models: ModelsSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightErrorClass {
    Transport,
    Aborted,
    Unauthorized,
    Forbidden,
    RateLimited,
    Http,
    InvalidResponse,
    ModelMissing,
    InvalidRequest,
}

impl PreflightErrorClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Aborted => "aborted",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::RateLimited => "rate-limited",
            Self::Http => "http",
            Self::InvalidResponse => "invalid-response",
            Self::ModelMissing => "model-missing",
            Self::InvalidRequest => "invalid-request",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreflightError {
    pub class: PreflightErrorClass,
    pub http_status: Option<u16>,
    pub transport_kind: Option<TransportKind>,
    pub retry_after: Option<String>,
    pub retry_after_ms: Option<String>,
    pub body_excerpt: Option<String>,
    pub log_id: Option<String>,
    pub message: String,
}

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PreflightError {}

impl PreflightError {
    pub fn is_transport(&self) -> bool {
        self.class == PreflightErrorClass::Transport
    }

    pub fn is_aborted(&self) -> bool {
        self.class == PreflightErrorClass::Aborted
    }

    pub fn is_not_found(&self) -> bool {
        self.http_status == Some(404)
    }
}

impl InferenceClient {
    pub fn probe_usage(&self, shutdown: Option<&Shutdown>) -> Result<UsageSnapshot, PreflightError> {
        let url = usage_probe_url(&self.base_url);
        let response = self.preflight_get(url, true, shutdown)?;
        if response.truncated {
            return Err(invalid_response("usage response body exceeded 1 MiB cap"));
        }
        parse_usage_snapshot(&response.body)
    }

    pub fn probe_models(&self, shutdown: Option<&Shutdown>) -> Result<ModelsSnapshot, PreflightError> {
        let url = probe_join_url(&self.base_url, "/models");
        let response = self.preflight_get(url, false, shutdown)?;
        if response.truncated {
            return Err(invalid_response("models response body exceeded 1 MiB cap"));
        }
        parse_models_snapshot(&response.body, &self.model)
    }

    pub fn preflight(&self, shutdown: Option<&Shutdown>) -> Result<PreflightReport, PreflightError> {
        let usage = self.probe_usage(shutdown)?;
        let models = self.probe_models(shutdown)?;
        Ok(PreflightReport { usage, models })
    }

    fn preflight_get(
        &self,
        url: String,
        with_auth: bool,
        shutdown: Option<&Shutdown>,
    ) -> Result<HttpResponse, PreflightError> {
        if shutdown.is_some_and(|flag| flag.is_shutting_down()) {
            return Err(aborted_error());
        }
        let mut request = HttpRequest::get(url.clone())
            .timeout_ms(PREFLIGHT_TIMEOUT_MS)
            .connect_timeout_ms(PREFLIGHT_TIMEOUT_MS)
            .max_body_bytes(Some(PROBE_READ_CAP_BYTES))
            .header("User-Agent", probe_user_agent());
        if with_auth {
            request = request.header("Authorization", format!("Bearer {}", self.api_token));
        }
        if let Some(handle) = shutdown {
            request = request.abort(handle.clone());
        }
        match self.http.send(&request) {
            Ok(response) => {
                if response.status == 200 {
                    Ok(response)
                } else {
                    Err(self.preflight_status_error(&response))
                }
            }
            Err(error) => Err(self.preflight_transport_error(&url, error, shutdown)),
        }
    }

    fn preflight_status_error(&self, response: &HttpResponse) -> PreflightError {
        let status = response.status;
        let class = match status {
            401 => PreflightErrorClass::Unauthorized,
            403 => PreflightErrorClass::Forbidden,
            429 => PreflightErrorClass::RateLimited,
            _ => PreflightErrorClass::Http,
        };
        let excerpt = self.preflight_excerpt(response);
        let log_id = response.header("x-opencode-log-id").map(str::to_owned);
        let base = match class {
            PreflightErrorClass::Unauthorized => {
                format!("inference API rejected credentials during preflight (HTTP {status})")
            }
            PreflightErrorClass::Forbidden => {
                format!("inference API forbade preflight request (HTTP {status})")
            }
            PreflightErrorClass::RateLimited => {
                format!("inference API rate limited preflight request (HTTP {status})")
            }
            _ => format!("inference preflight request failed (HTTP {status})"),
        };
        let mut message = base;
        if let Some(excerpt) = excerpt.as_deref() {
            if !excerpt.is_empty() {
                message.push_str(": ");
                message.push_str(excerpt);
            }
        }
        if let Some(log_id) = log_id.as_deref() {
            message.push_str(" [log-id: ");
            message.push_str(log_id);
            message.push(']');
        }
        PreflightError {
            class,
            http_status: Some(status),
            transport_kind: None,
            retry_after: response.header("retry-after").map(str::to_owned),
            retry_after_ms: response.header("retry-after-ms").map(str::to_owned),
            body_excerpt: excerpt,
            log_id,
            message: self.safe(&message),
        }
    }

    fn preflight_transport_error(
        &self,
        url: &str,
        error: CurlError,
        shutdown: Option<&Shutdown>,
    ) -> PreflightError {
        let kind = error.transport_kind().unwrap_or(TransportKind::Other);
        if kind == TransportKind::Aborted
            || shutdown.is_some_and(|flag| flag.is_shutting_down())
        {
            return aborted_error();
        }
        let safe_url = self.safe(url);
        let reason = self.safe(&error.to_string());
        PreflightError {
            class: PreflightErrorClass::Transport,
            http_status: None,
            transport_kind: Some(kind),
            retry_after: None,
            retry_after_ms: None,
            body_excerpt: None,
            log_id: None,
            message: format!("inference API unreachable at {safe_url}: {reason}"),
        }
    }
}

fn aborted_error() -> PreflightError {
    PreflightError {
        class: PreflightErrorClass::Aborted,
        http_status: None,
        transport_kind: Some(TransportKind::Aborted),
        retry_after: None,
        retry_after_ms: None,
        body_excerpt: None,
        log_id: None,
        message: "inference preflight request aborted by shutdown".to_owned(),
    }
}

fn invalid_response(detail: impl Into<String>) -> PreflightError {
    PreflightError {
        class: PreflightErrorClass::InvalidResponse,
        http_status: None,
        transport_kind: None,
        retry_after: None,
        retry_after_ms: None,
        body_excerpt: None,
        log_id: None,
        message: format!("inference preflight returned an invalid response: {}", detail.into()),
    }
}

fn model_missing(model: &str) -> PreflightError {
    PreflightError {
        class: PreflightErrorClass::ModelMissing,
        http_status: None,
        transport_kind: None,
        retry_after: None,
        retry_after_ms: None,
        body_excerpt: None,
        log_id: None,
        message: format!("configured model {model} is not present in the inference model catalog"),
    }
}

pub fn usage_probe_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if let Some(prefix) = base.strip_suffix("/openai/v1") {
        format!("{prefix}/v1/usage")
    } else {
        probe_join_url(base, "/usage")
    }
}

pub fn parse_usage_snapshot(bytes: &[u8]) -> Result<UsageSnapshot, PreflightError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| invalid_response(describe_json_error(&error)))?;
    let usage = value
        .get("usage")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid_response("usage response is missing a usage object"))?;
    Ok(UsageSnapshot {
        rolling: parse_window(usage.get("rolling"), "usage.rolling")?,
        weekly: parse_window(usage.get("weekly"), "usage.weekly")?,
        monthly: parse_window(usage.get("monthly"), "usage.monthly")?,
    })
}

fn parse_window(value: Option<&Value>, name: &str) -> Result<QuotaWindow, PreflightError> {
    let object = value
        .and_then(Value::as_object)
        .ok_or_else(|| invalid_response(format!("{name} is not an object")))?;
    let status = object
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_response(format!("{name}.status is missing or not a string")))?
        .to_owned();
    let percent = object
        .get("percent")
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid_response(format!("{name}.percent is missing or not a number")))?;
    let resets_at = match object.get("resetsAt") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => {
            return Err(invalid_response(format!(
                "{name}.resetsAt is missing or has an invalid type"
            )));
        }
    };
    Ok(QuotaWindow {
        status,
        percent,
        resets_at,
    })
}

pub fn parse_models_snapshot(
    bytes: &[u8],
    configured_model: &str,
) -> Result<ModelsSnapshot, PreflightError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| invalid_response(describe_json_error(&error)))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_response("models response has no data array"))?;
    let mut models = Vec::with_capacity(data.len());
    for item in data {
        let object = item
            .as_object()
            .ok_or_else(|| invalid_response("models data item is not an object"))?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid_response("models data item has no string id"))?;
        models.push(id.to_owned());
    }
    if !models.iter().any(|id| id == configured_model) {
        return Err(model_missing(configured_model));
    }
    Ok(ModelsSnapshot { models })
}

fn describe_json_error(error: &serde_json::Error) -> String {
    if error.is_syntax() || error.is_eof() {
        "not JSON".to_owned()
    } else {
        format!("invalid shape: {error}")
    }
}
