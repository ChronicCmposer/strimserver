use std::fmt;

use serde::{Deserialize, Serialize};

use crate::probe::ProbeSummary;

pub const INGEST_SCHEMA_VERSION: u32 = 1;
const VALID_PBKEYLENS: [i32; 3] = [16, 24, 32];
const MAX_SRT_LATENCY_MS: u32 = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    Json(String),
    UnsupportedSchema(u32),
    Invalid(String),
    Unavailable(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(message) => write!(f, "invalid credential JSON: {message}"),
            Self::UnsupportedSchema(version) => {
                write!(f, "unsupported credential schema_version: {version}")
            }
            Self::Invalid(message) => write!(f, "invalid credential response: {message}"),
            Self::Unavailable(message) => write!(f, "credentials unavailable: {message}"),
        }
    }
}

impl std::error::Error for CredentialError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CredentialRequest {
    pub schema_version: u32,
    pub probe: ProbeSummary,
}

impl CredentialRequest {
    pub fn new(probe: ProbeSummary) -> Self {
        Self {
            schema_version: INGEST_SCHEMA_VERSION,
            probe,
        }
    }

    pub fn to_json(&self) -> Result<String, CredentialError> {
        serde_json::to_string(self).map_err(|error| CredentialError::Json(error.to_string()))
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct CredentialResponse {
    pub schema_version: u32,
    pub srt: SrtDescriptor,
}

impl CredentialResponse {
    pub fn parse(text: &str) -> Result<Self, CredentialError> {
        let response: Self = serde_json::from_str(text)
            .map_err(|error| CredentialError::Json(error.to_string()))?;
        response.validate()?;
        Ok(response)
    }

    pub fn validate(&self) -> Result<(), CredentialError> {
        if self.schema_version != INGEST_SCHEMA_VERSION {
            return Err(CredentialError::UnsupportedSchema(self.schema_version));
        }
        if self.srt.port == 0 {
            return Err(CredentialError::Invalid("srt.port must be nonzero".to_owned()));
        }
        if self.srt.streamid.is_empty() {
            return Err(CredentialError::Invalid(
                "srt.streamid must not be empty".to_owned(),
            ));
        }
        if self.srt.passphrase.is_empty() {
            return Err(CredentialError::Invalid(
                "srt.passphrase must not be empty".to_owned(),
            ));
        }
        if !VALID_PBKEYLENS.contains(&self.srt.pbkeylen) {
            return Err(CredentialError::Invalid(
                "srt.pbkeylen must be 16, 24, or 32".to_owned(),
            ));
        }
        if self.srt.latency_ms == 0 || self.srt.latency_ms > MAX_SRT_LATENCY_MS {
            return Err(CredentialError::Invalid(format!(
                "srt.latency_ms must be in 1..={MAX_SRT_LATENCY_MS}"
            )));
        }
        if self.srt.packet_size == 0 {
            return Err(CredentialError::Invalid(
                "srt.packet_size must be nonzero".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct SrtDescriptor {
    pub port: u16,
    pub streamid: String,
    pub passphrase: String,
    pub pbkeylen: i32,
    pub latency_ms: u32,
    pub packet_size: u32,
}

impl fmt::Debug for CredentialResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialResponse")
            .field("schema_version", &self.schema_version)
            .field("srt", &self.srt)
            .finish()
    }
}

impl fmt::Debug for SrtDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtDescriptor")
            .field("port", &self.port)
            .field("streamid", &self.streamid)
            .field("passphrase", &"<redacted>")
            .field("pbkeylen", &self.pbkeylen)
            .field("latency_ms", &self.latency_ms)
            .field("packet_size", &self.packet_size)
            .finish()
    }
}

pub fn endpoint_authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn redact_secrets(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find("passphrase") {
        output.push_str(&rest[..position]);
        output.push_str("passphrase");
        let after = &rest[position + "passphrase".len()..];
        let mut chars = after.char_indices().peekable();
        let mut colon = None;
        while let Some((index, ch)) = chars.next() {
            if ch == ':' {
                colon = Some(index);
                break;
            }
            if !ch.is_whitespace() && ch != '"' {
                break;
            }
        }
        let Some(colon) = colon else {
            rest = after;
            continue;
        };
        let value_start = &after[colon + 1..];
        let trimmed = value_start.trim_start();
        let offset = value_start.len() - trimmed.len();
        let mut quote = None;
        let mut end = trimmed.len();
        for (index, ch) in trimmed.char_indices() {
            match (quote, ch) {
                (None, '"') => quote = Some('"'),
                (Some('"'), '"') => {
                    end = index + 1;
                    break;
                }
                (None, ',' | '}' | '\n' | '\r') => {
                    end = index;
                    break;
                }
                _ => {}
            }
        }
        if quote.is_some() {
            output.push_str(&after[..colon + 1 + offset]);
            output.push_str("\"<redacted>\"");
            rest = &trimmed[end..];
        } else {
            output.push_str(&after[..colon + 1 + offset]);
            output.push_str("<redacted>");
            rest = &trimmed[end..];
        }
    }
    output.push_str(rest);
    output
}
