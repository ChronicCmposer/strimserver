use crate::secret::SecretString;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};

use core::ffi::c_int;

use crate::ffi::srt::consts::{
    SRT_EASYNCRCV, SRT_EASYNCSND, SRT_ECONNLOST, SRT_ESCLOSED, SRT_ETIMEOUT, SRTO_LATENCY,
    SRTO_PASSPHRASE, SRTO_PBKEYLEN, SRTO_RCVTIMEO, SRTO_REUSEADDR, SRTO_SNDTIMEO, SRTO_TRANSTYPE,
    SRTT_LIVE,
};
use crate::ffi::srt::SRT_SOCKOPT;

use crate::media::patpmt::ProbeError;

pub const DEFAULT_SRT_PORT: u16 = 9000;
pub const DEFAULT_LATENCY_MS: u32 = 200;
pub const RECV_TIMEOUT_MS: i32 = 12_000;
pub const SEND_TIMEOUT_MS: i32 = 12_000;
pub const PBKEYLEN: i32 = 16;
pub const LISTEN_BACKLOG: i32 = 2;
pub const PUBLISH_STREAM_ID: &str = "publish:ingress0";
pub const EPOLL_WAIT_SLICE_MS: i64 = 250;

pub struct ListenerConfig {
    bind_addr: SocketAddrV4,
    latency_ms: u32,
    passphrase: SecretString,
}

impl ListenerConfig {
    pub fn new(port: u16, latency_ms: u32, passphrase: impl Into<String>) -> Result<Self, SrtConfigError> {
        if port == 0 {
            return Err(SrtConfigError::ZeroPort);
        }
        if !(1..=8000).contains(&latency_ms) {
            return Err(SrtConfigError::LatencyOutOfRange(latency_ms));
        }
        let passphrase = SecretString::new(passphrase.into());
        if passphrase.is_empty() {
            return Err(SrtConfigError::EmptyPassphrase);
        }
        Ok(Self {
            bind_addr: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port),
            latency_ms,
            passphrase,
        })
    }

    pub fn bind_addr(&self) -> SocketAddrV4 {
        self.bind_addr
    }

    pub fn latency_ms(&self) -> u32 {
        self.latency_ms
    }

    pub fn passphrase(&self) -> &str {
        self.passphrase.expose()
    }
}

impl fmt::Debug for ListenerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListenerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("latency_ms", &self.latency_ms)
            .field("passphrase", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrtConfigError {
    ZeroPort,
    LatencyOutOfRange(u32),
    EmptyPassphrase,
}

impl fmt::Display for SrtConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SrtConfigError::ZeroPort => f.write_str("SRT port must be nonzero"),
            SrtConfigError::LatencyOutOfRange(ms) => {
                write!(f, "SRT latency {ms} ms outside 1..=8000")
            }
            SrtConfigError::EmptyPassphrase => f.write_str("SRT passphrase is empty"),
        }
    }
}

impl std::error::Error for SrtConfigError {}

pub enum SockOptValue {
    Int(i32),
    Str(String),
}

pub struct SockOpt {
    pub option: SRT_SOCKOPT,
    pub name: &'static str,
    pub value: SockOptValue,
}

impl fmt::Debug for SockOpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.value {
            SockOptValue::Int(value) => f
                .debug_struct("SockOpt")
                .field("name", &self.name)
                .field("value", value)
                .finish(),
            SockOptValue::Str(_) if self.option == SRTO_PASSPHRASE => f
                .debug_struct("SockOpt")
                .field("name", &self.name)
                .field("value", &"<redacted>")
                .finish(),
            SockOptValue::Str(value) => f
                .debug_struct("SockOpt")
                .field("name", &self.name)
                .field("value", value)
                .finish(),
        }
    }
}

pub fn live_socket_options(config: &ListenerConfig) -> Vec<SockOpt> {
    vec![
        SockOpt {
            option: SRTO_TRANSTYPE,
            name: "SRTO_TRANSTYPE",
            value: SockOptValue::Int(SRTT_LIVE),
        },
        SockOpt {
            option: SRTO_LATENCY,
            name: "SRTO_LATENCY",
            value: SockOptValue::Int(config.latency_ms.min(i32::MAX as u32) as i32),
        },
        SockOpt {
            option: SRTO_PASSPHRASE,
            name: "SRTO_PASSPHRASE",
            value: SockOptValue::Str(config.passphrase.expose().to_owned()),
        },
        SockOpt {
            option: SRTO_PBKEYLEN,
            name: "SRTO_PBKEYLEN",
            value: SockOptValue::Int(PBKEYLEN),
        },
        SockOpt {
            option: SRTO_RCVTIMEO,
            name: "SRTO_RCVTIMEO",
            value: SockOptValue::Int(RECV_TIMEOUT_MS),
        },
        SockOpt {
            option: SRTO_SNDTIMEO,
            name: "SRTO_SNDTIMEO",
            value: SockOptValue::Int(SEND_TIMEOUT_MS),
        },
        SockOpt {
            option: SRTO_REUSEADDR,
            name: "SRTO_REUSEADDR",
            value: SockOptValue::Int(1),
        },
    ]
}

pub fn c_string_bytes(buffer: &[u8]) -> &[u8] {
    match buffer.iter().position(|&byte| byte == 0) {
        Some(end) => &buffer[..end],
        None => buffer,
    }
}

pub fn stream_id_allowed(stream_id: &[u8]) -> bool {
    stream_id == PUBLISH_STREAM_ID.as_bytes()
}

pub fn stream_id_allowed_c(buffer: &[u8]) -> bool {
    stream_id_allowed(c_string_bytes(buffer))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptDecision {
    Accept,
    RejectStreamId,
}

pub fn decide_accept(stream_id: &[u8]) -> AcceptDecision {
    if stream_id_allowed(stream_id) {
        AcceptDecision::Accept
    } else {
        AcceptDecision::RejectStreamId
    }
}

impl AcceptDecision {
    pub fn reject_reason(self) -> Option<&'static str> {
        match self {
            AcceptDecision::Accept => None,
            AcceptDecision::RejectStreamId => Some("streamid"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PublisherId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublisherTransition {
    First(PublisherId),
    Replaced {
        previous: PublisherId,
        current: PublisherId,
    },
    Duplicate(PublisherId),
}

#[derive(Debug, Default)]
pub struct PublisherTracker {
    current: Option<PublisherId>,
}

impl PublisherTracker {
    pub fn new() -> Self {
        Self { current: None }
    }

    pub fn current(&self) -> Option<PublisherId> {
        self.current
    }

    pub fn is_active(&self) -> bool {
        self.current.is_some()
    }

    pub fn on_accept(&mut self, id: PublisherId) -> PublisherTransition {
        let previous = self.current.replace(id);
        match previous {
            None => PublisherTransition::First(id),
            Some(previous) if previous == id => PublisherTransition::Duplicate(id),
            Some(previous) => PublisherTransition::Replaced {
                previous,
                current: id,
            },
        }
    }

    pub fn on_end(&mut self, id: PublisherId) -> bool {
        if self.current == Some(id) {
            self.current = None;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveOutcome {
    Bytes(usize),
    TimedOut,
    Closed,
}

pub fn classify_receive(rc: c_int, last_error: c_int) -> ReceiveOutcome {
    if rc >= 0 {
        return ReceiveOutcome::Bytes(rc as usize);
    }
    match last_error {
        SRT_ETIMEOUT | SRT_EASYNCRCV => ReceiveOutcome::TimedOut,
        SRT_ECONNLOST | SRT_ESCLOSED => ReceiveOutcome::Closed,
        _ => ReceiveOutcome::Closed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Sent(usize),
    TimedOut,
    Closed,
}

pub fn classify_send(rc: c_int, last_error: c_int) -> SendOutcome {
    if rc >= 0 {
        return SendOutcome::Sent(rc as usize);
    }
    match last_error {
        SRT_ETIMEOUT | SRT_EASYNCSND => SendOutcome::TimedOut,
        _ => SendOutcome::Closed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReadyReason {
    NoPublisher,
    Probing,
    ProbeFailed,
    UnsupportedCodec,
    StreamIdRejected,
    ReadTimeout,
    Replaced,
    Cancelled,
}

impl NotReadyReason {
    pub fn metric_reason(self) -> Option<&'static str> {
        match self {
            NotReadyReason::ProbeFailed => Some("probe"),
            NotReadyReason::UnsupportedCodec => Some("codec"),
            NotReadyReason::StreamIdRejected => Some("streamid"),
            NotReadyReason::NoPublisher
            | NotReadyReason::Probing
            | NotReadyReason::ReadTimeout
            | NotReadyReason::Replaced
            | NotReadyReason::Cancelled => None,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            NotReadyReason::NoPublisher => "no publisher",
            NotReadyReason::Probing => "probing",
            NotReadyReason::ProbeFailed => "probe failed",
            NotReadyReason::UnsupportedCodec => "unsupported video codec",
            NotReadyReason::StreamIdRejected => "streamid rejected",
            NotReadyReason::ReadTimeout => "SRT read timeout",
            NotReadyReason::Replaced => "publisher replaced",
            NotReadyReason::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngressReadiness {
    NotReady(NotReadyReason),
    Ready,
}

impl IngressReadiness {
    pub fn is_ready(self) -> bool {
        matches!(self, IngressReadiness::Ready)
    }

    pub fn reason(self) -> Option<NotReadyReason> {
        match self {
            IngressReadiness::NotReady(reason) => Some(reason),
            IngressReadiness::Ready => None,
        }
    }
}

#[derive(Debug)]
pub struct IngestSession {
    readiness: IngressReadiness,
    cancelled: bool,
    publisher: Option<PublisherId>,
}

impl Default for IngestSession {
    fn default() -> Self {
        Self::new()
    }
}

impl IngestSession {
    pub fn new() -> Self {
        Self {
            readiness: IngressReadiness::NotReady(NotReadyReason::NoPublisher),
            cancelled: false,
            publisher: None,
        }
    }

    pub fn readiness(&self) -> IngressReadiness {
        self.readiness
    }

    pub fn is_ready(&self) -> bool {
        self.readiness.is_ready()
    }

    pub fn publisher(&self) -> Option<PublisherId> {
        self.publisher
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn on_publisher_connected(&mut self, publisher: PublisherId) {
        self.publisher = Some(publisher);
        self.cancelled = false;
        self.readiness = IngressReadiness::NotReady(NotReadyReason::Probing);
    }

    pub fn on_probe_ok(&mut self) {
        self.readiness = IngressReadiness::Ready;
    }

    pub fn on_probe_failed(&mut self, _error: &ProbeError) {
        self.readiness = IngressReadiness::NotReady(NotReadyReason::ProbeFailed);
    }

    pub fn on_codec_rejected(&mut self) {
        self.readiness = IngressReadiness::NotReady(NotReadyReason::UnsupportedCodec);
    }

    pub fn on_stream_id_rejected(&mut self) {
        if self.publisher.is_none() {
            self.readiness =
                IngressReadiness::NotReady(NotReadyReason::StreamIdRejected);
        }
    }

    pub fn on_publisher_loss(&mut self, reason: NotReadyReason) {
        self.publisher = None;
        self.readiness = IngressReadiness::NotReady(reason);
    }

    pub fn session_should_end(&self) -> bool {
        self.cancelled
            || matches!(
                self.readiness,
                IngressReadiness::NotReady(
                    NotReadyReason::ReadTimeout
                        | NotReadyReason::Replaced
                        | NotReadyReason::Cancelled
                )
            )
    }
}
