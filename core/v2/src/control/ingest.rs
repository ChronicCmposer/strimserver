use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::media::ingest_srt::{PBKEYLEN, PUBLISH_STREAM_ID, SRT_PACKET_SIZE};
use crate::secret::SecretString;

pub const INGEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestError {
    BadRequest(String),
    Forbidden,
    NoProbeResponses,
    Internal(String),
}

impl IngestError {
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Forbidden => 403,
            Self::NoProbeResponses => 422,
            Self::Internal(_) => 500,
        }
    }

    pub fn body(&self) -> String {
        match self {
            Self::BadRequest(message) | Self::Internal(message) => format!("{message}\n"),
            Self::Forbidden => "forbidden\n".to_owned(),
            Self::NoProbeResponses => "probe received must be nonzero\n".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ProbeSummary {
    pub sent: u32,
    pub received: u32,
    pub min_rtt_us: u64,
    pub median_rtt_us: u64,
    pub max_rtt_us: u64,
}

impl ProbeSummary {
    pub fn validate(&self) -> Result<(), IngestError> {
        if self.received == 0 {
            return Err(IngestError::NoProbeResponses);
        }
        if self.sent == 0 || self.received > self.sent {
            return Err(IngestError::BadRequest(
                "probe received must be in 1..=sent".to_owned(),
            ));
        }
        if self.min_rtt_us > self.median_rtt_us || self.median_rtt_us > self.max_rtt_us {
            return Err(IngestError::BadRequest(
                "probe rtt values must satisfy min <= median <= max".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IngestRequest {
    pub schema_version: u32,
    pub probe: ProbeSummary,
}

impl IngestRequest {
    pub fn validate(&self) -> Result<(), IngestError> {
        if self.schema_version != INGEST_SCHEMA_VERSION {
            return Err(IngestError::BadRequest(format!(
                "unsupported schema_version: {}",
                self.schema_version
            )));
        }
        self.probe.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencyFormula {
    pub multiplier: u32,
    pub offset_ms: u32,
    pub min_ms: u32,
    pub max_ms: u32,
}

impl LatencyFormula {
    pub fn latency_ms(&self, probe: &ProbeSummary) -> Result<u32, IngestError> {
        if probe.received == 0 {
            return Err(IngestError::NoProbeResponses);
        }
        let numerator = u128::from(probe.max_rtt_us) * u128::from(self.multiplier)
            + u128::from(self.offset_ms) * 1_000;
        let rounded = numerator.div_ceil(1_000);
        let clamped = rounded
            .clamp(u128::from(self.min_ms), u128::from(self.max_ms));
        u32::try_from(clamped).map_err(|_| {
            IngestError::Internal("computed SRT latency exceeds the u32 range".to_owned())
        })
    }
}

pub struct IngestSettings {
    pub client_cns: Vec<String>,
    pub srt_port: u16,
    pub srt_passphrase: SecretString,
    pub srt_pbkeylen: i32,
    pub srt_packet_size: u32,
    pub formula: LatencyFormula,
}

impl IngestSettings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            client_cns: config.ingest_credential_client_cns.clone(),
            srt_port: config.srt_port,
            srt_passphrase: SecretString::new(config.srt_publish_passphrase.expose().to_owned()),
            srt_pbkeylen: PBKEYLEN,
            srt_packet_size: SRT_PACKET_SIZE,
            formula: LatencyFormula {
                multiplier: config.latency_formula_multiplier,
                offset_ms: config.latency_formula_offset_ms,
                min_ms: config.latency_formula_min_ms,
                max_ms: config.latency_formula_max_ms,
            },
        }
    }

    pub fn client_allowed(&self, common_name: &str) -> bool {
        self.client_cns.iter().any(|allowed| allowed == common_name)
    }

    pub fn descriptor(&self, latency_ms: u32) -> IngestDescriptor<'_> {
        IngestDescriptor {
            schema_version: INGEST_SCHEMA_VERSION,
            srt: SrtDescriptor {
                port: self.srt_port,
                streamid: PUBLISH_STREAM_ID,
                passphrase: self.srt_passphrase.expose(),
                pbkeylen: self.srt_pbkeylen,
                latency_ms,
                packet_size: self.srt_packet_size,
            },
        }
    }
}

impl fmt::Debug for IngestSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestSettings")
            .field("client_cns", &self.client_cns)
            .field("srt_port", &self.srt_port)
            .field("srt_passphrase", &"<redacted>")
            .field("srt_pbkeylen", &self.srt_pbkeylen)
            .field("srt_packet_size", &self.srt_packet_size)
            .field("formula", &self.formula)
            .finish()
    }
}

#[derive(Serialize)]
pub struct IngestDescriptor<'a> {
    pub schema_version: u32,
    pub srt: SrtDescriptor<'a>,
}

#[derive(Serialize)]
pub struct SrtDescriptor<'a> {
    pub port: u16,
    pub streamid: &'a str,
    pub passphrase: &'a str,
    pub pbkeylen: i32,
    pub latency_ms: u32,
    pub packet_size: u32,
}

impl fmt::Debug for IngestDescriptor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestDescriptor")
            .field("schema_version", &self.schema_version)
            .field("srt", &self.srt)
            .finish()
    }
}

impl fmt::Debug for SrtDescriptor<'_> {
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

pub fn decode_request(body: &[u8]) -> Result<IngestRequest, IngestError> {
    serde_json::from_slice(body).map_err(|error| {
        IngestError::BadRequest(format!(
            "bad json: {}",
            crate::logging::redact_error(&error.to_string())
        ))
    })
}

pub fn evaluate(body: &[u8], settings: &IngestSettings) -> Result<Vec<u8>, IngestError> {
    let request = decode_request(body)?;
    request.validate()?;
    let latency_ms = settings.formula.latency_ms(&request.probe)?;
    let descriptor = settings.descriptor(latency_ms);
    serde_json::to_vec(&descriptor).map_err(|error| {
        IngestError::Internal(format!(
            "encode ingest descriptor: {}",
            crate::logging::redact_error(&error.to_string())
        ))
    })
}

#[cfg(test)]
#[path = "ingest_test.rs"]
mod ingest_test;
