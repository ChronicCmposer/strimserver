use std::fmt;
use std::path::Path;

use serde_json::Error as JsonError;
use strimserver_control_types::ControlRequest;
use strimserver_status_types::StatusSnapshot;

use crate::config::Config;
use crate::curl::{
    ClientCertificate, CurlError, HttpClient, HttpMethod, HttpResponse, HttpRequest, TransportKind,
};
use crate::pki::{PkiPaths, load_pki_paths, validate_pki};

pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
pub const READ_CAP_BYTES: usize = 1_048_576;
pub const EXCERPT_BYTES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    Transport,
    Redirect,
    Http400,
    Http404,
    Http4xx,
    Http5xx,
    InvalidStatus,
    InvalidRequest,
}

impl ErrorClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Redirect => "redirect",
            Self::Http400 => "http-400",
            Self::Http404 => "http-404",
            Self::Http4xx => "http-4xx",
            Self::Http5xx => "http-5xx",
            Self::InvalidStatus => "invalid-status",
            Self::InvalidRequest => "invalid-request",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    pub reachable: bool,
    pub class: ErrorClass,
    pub http_status: Option<u16>,
    pub transport_kind: Option<TransportKind>,
    pub message: String,
}

impl ClientError {
    pub fn is_transport(&self) -> bool {
        self.class == ErrorClass::Transport
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClientError {}

pub fn redact_text(text: &str, token: Option<&str>) -> String {
    let Some(token) = token else {
        return text.to_owned();
    };
    if token.is_empty() {
        return text.to_owned();
    }
    text.split(token).collect::<Vec<_>>().join("***")
}

pub fn strip_userinfo(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(separator) = rest.find("://") {
        let (before, after) = rest.split_at(separator + 3);
        result.push_str(before);
        let mut at = None;
        for (index, character) in after.char_indices() {
            if character == '@' {
                at = Some(index);
                break;
            }
            if character == '/' || character == '?' || character == '#' || character.is_whitespace()
            {
                break;
            }
        }
        match at {
            Some(index) => rest = &after[index + 1..],
            None => {
                result.push_str(after);
                rest = "";
                break;
            }
        }
    }
    result.push_str(rest);
    result
}

#[derive(Debug, Clone)]
pub struct StrimserverClient {
    base_url: String,
    token: Option<String>,
    timeout_ms: u64,
    http: HttpClient,
    client_certificate: ClientCertificate,
}

impl StrimserverClient {
    pub fn from_config(
        config: &Config,
        pki_dir_override: Option<&Path>,
    ) -> Result<Self, ClientError> {
        let pki = load_pki_paths(pki_dir_override).map_err(invalid_request_error)?;
        Self::new(
            &config.strimserver_base_url,
            config.strimserver_auth_token.as_deref(),
            &pki,
        )
    }

    pub fn new(base_url: &str, token: Option<&str>, pki: &PkiPaths) -> Result<Self, ClientError> {
        let normalized = normalize_base_url(base_url).map_err(invalid_request_error)?;
        validate_pki(pki).map_err(invalid_request_error)?;
        let client_certificate = client_certificate_from(pki)?;
        let token = token.filter(|value| !value.is_empty()).map(str::to_owned);
        let http = HttpClient::new().map_err(|error| ClientError {
            reachable: false,
            class: ErrorClass::Transport,
            http_status: None,
            transport_kind: Some(TransportKind::Other),
            message: strip_userinfo(&error.to_string()),
        })?;
        Ok(Self {
            base_url: normalized,
            token,
            timeout_ms: REQUEST_TIMEOUT_MS,
            http,
            client_certificate,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub fn status(&self) -> Result<StatusSnapshot, ClientError> {
        let response = self.get("/status", true)?;
        if response.truncated {
            return Err(self.invalid_status_error(response.status, "response body exceeded 1 MiB cap"));
        }
        match serde_json::from_slice::<StatusSnapshot>(&response.body) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                let detail = describe_json_error(&error);
                Err(self.invalid_status_error(response.status, &detail))
            }
        }
    }

    pub fn status_json(&self) -> Result<serde_json::Value, ClientError> {
        let response = self.get("/status", true)?;
        if response.truncated {
            return Err(self.invalid_status_error(response.status, "response body exceeded 1 MiB cap"));
        }
        match serde_json::from_slice::<serde_json::Value>(&response.body) {
            Ok(value) => Ok(value),
            Err(error) => {
                let detail = describe_json_error(&error);
                Err(self.invalid_status_error(response.status, &detail))
            }
        }
    }

    fn invalid_status_error(&self, status: u16, detail: &str) -> ClientError {
        self.client_error(
            true,
            ErrorClass::InvalidStatus,
            Some(status),
            None,
            format!("controller returned an invalid status response: {detail}"),
        )
    }

    pub fn control(&self, request: &ControlRequest) -> Result<(), ClientError> {
        let body = serde_json::to_vec(request).map_err(|error| {
            self.client_error(
                false,
                ErrorClass::InvalidRequest,
                None,
                None,
                format!("encode control request: {error}"),
            )
        })?;
        let response = self.send(
            HttpMethod::Post,
            "/control",
            Some(body.as_slice()),
            true,
        )?;
        let _ = self.check_status("/control", response)?;
        Ok(())
    }

    pub fn healthz(&self) -> Result<(), ClientError> {
        let response = self.get("/healthz", false)?;
        if response.status == 200 {
            return Ok(());
        }
        Err(self.client_error(
            true,
            ErrorClass::InvalidStatus,
            Some(response.status),
            None,
            format!(
                "controller returned an invalid health response: unexpected HTTP {}",
                response.status
            ),
        ))
    }

    fn get(&self, path: &str, with_auth: bool) -> Result<HttpResponse, ClientError> {
        let response = self.send(HttpMethod::Get, path, None, with_auth)?;
        self.check_status(path, response)
    }

    fn send(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<&[u8]>,
        with_auth: bool,
    ) -> Result<HttpResponse, ClientError> {
        let url = self.join_url(path);
        let mut request = match method {
            HttpMethod::Get => HttpRequest::get(url.clone()),
            HttpMethod::Post => HttpRequest::post(url.clone(), body.unwrap_or(&[]).to_vec()),
        }
        .timeout_ms(self.timeout_ms)
        .connect_timeout_ms(self.timeout_ms)
        .max_body_bytes(Some(READ_CAP_BYTES))
        .client_certificate(self.client_certificate.clone());

        if body.is_some() {
            request = request.header("Content-Type", "application/json");
        }
        if with_auth {
            if let Some(token) = &self.token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
        }

        self.http
            .send(&request)
            .map_err(|error| self.transport_error(&url, error))
    }

    fn join_url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("{}{}", self.base_url, path)
        } else {
            format!("{}/{}", self.base_url, path)
        }
    }

    fn check_status(
        &self,
        path: &str,
        response: HttpResponse,
    ) -> Result<HttpResponse, ClientError> {
        let status = response.status;
        if (300..=399).contains(&status) {
            return Err(self.client_error(
                true,
                ErrorClass::Redirect,
                Some(status),
                None,
                format!("controller redirected request (HTTP {status}) — refusing to follow"),
            ));
        }
        if status == 400 {
            let excerpt = self.build_excerpt(&response);
            return Err(self.client_error(
                true,
                ErrorClass::Http400,
                Some(status),
                None,
                format!("controller rejected request (HTTP 400): {excerpt}"),
            ));
        }
        if status == 404 || status == 405 {
            return Err(self.client_error(
                true,
                ErrorClass::Http404,
                Some(status),
                None,
                format!(
                    "controller does not expose {path} (HTTP {status}) — is this a strimserver controller?"
                ),
            ));
        }
        if (400..=499).contains(&status) {
            let excerpt = self.build_excerpt(&response);
            return Err(self.client_error(
                true,
                ErrorClass::Http4xx,
                Some(status),
                None,
                format!("controller refused request (HTTP {status}): {excerpt}"),
            ));
        }
        if (500..=599).contains(&status) {
            let excerpt = self.build_excerpt(&response);
            return Err(self.client_error(
                true,
                ErrorClass::Http5xx,
                Some(status),
                None,
                format!("controller error (HTTP {status}): {excerpt}"),
            ));
        }
        if (200..=299).contains(&status) {
            return Ok(response);
        }
        Err(self.client_error(
            true,
            ErrorClass::InvalidStatus,
            Some(status),
            None,
            format!("controller returned an invalid status response: unexpected HTTP {status}"),
        ))
    }

    fn build_excerpt(&self, response: &HttpResponse) -> String {
        let raw = String::from_utf8_lossy(&response.body);
        let mut excerpt = truncate_utf8(&raw, EXCERPT_BYTES);
        if response.truncated {
            excerpt.push_str("…<truncated>");
        }
        let safe = self.safe(&excerpt);
        truncate_utf8(&safe, EXCERPT_BYTES)
    }

    fn transport_error(&self, url: &str, error: CurlError) -> ClientError {
        let kind = error.transport_kind().unwrap_or(TransportKind::Other);
        let redacted_url = self.safe(url);
        let reason = self.safe(&error.to_string());
        let summary = match kind {
            TransportKind::Tls => {
                format!("controller TLS handshake failed at {redacted_url}: {reason}")
            }
            _ => format!("controller unreachable at {redacted_url}: {reason}"),
        };
        self.client_error(false, ErrorClass::Transport, None, Some(kind), summary)
    }

    fn client_error(
        &self,
        reachable: bool,
        class: ErrorClass,
        http_status: Option<u16>,
        transport_kind: Option<TransportKind>,
        message: String,
    ) -> ClientError {
        ClientError {
            reachable,
            class,
            http_status,
            transport_kind,
            message: self.safe(&message),
        }
    }

    fn safe(&self, text: &str) -> String {
        strip_userinfo(&redact_text(text, self.token.as_deref()))
    }
}

fn invalid_request_error(message: String) -> ClientError {
    ClientError {
        reachable: false,
        class: ErrorClass::InvalidRequest,
        http_status: None,
        transport_kind: None,
        message,
    }
}

fn client_certificate_from(pki: &PkiPaths) -> Result<ClientCertificate, ClientError> {
    Ok(ClientCertificate {
        cert_path: path_string(&pki.cert, "client certificate")?,
        key_path: path_string(&pki.key, "client key")?,
        ca_path: path_string(&pki.ca, "client CA")?,
    })
}

fn path_string(path: &Path, label: &str) -> Result<String, ClientError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        invalid_request_error(format!("{label} path is not valid UTF-8"))
    })
}

fn describe_json_error(error: &JsonError) -> String {
    if error.is_syntax() || error.is_eof() {
        "not JSON".to_owned()
    } else {
        format!("invalid shape: {error}")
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

fn normalize_base_url(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.chars().any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("strimserver base URL must be a non-empty URL".to_owned());
    }
    let separator = raw
        .find("://")
        .ok_or_else(|| "strimserver base URL must be an absolute URL".to_owned())?;
    let scheme = raw[..separator].to_ascii_lowercase();
    if scheme != "https" {
        return Err("strimserver base URL must use https".to_owned());
    }
    let rest = &raw[separator + 3..];
    if rest.is_empty() {
        return Err("strimserver base URL must include a host".to_owned());
    }
    let authority_end = rest
        .find(|character| character == '/' || character == '?' || character == '#')
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err("strimserver base URL must include a host".to_owned());
    }
    if authority.contains('@') {
        return Err("strimserver base URL must not contain userinfo".to_owned());
    }
    if raw.contains('?') || raw.contains('#') {
        return Ok(raw.to_owned());
    }
    let mut normalized = raw.to_owned();
    let minimum = scheme.len() + 3 + authority.len();
    while normalized.ends_with('/') && normalized.len() > minimum {
        normalized.pop();
    }
    Ok(normalized)
}
