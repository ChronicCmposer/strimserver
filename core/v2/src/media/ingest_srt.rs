//! SRT ingest listener policy and per-publisher session state (§5.1, §4.2).
//!
//! This module owns the parts of SRT ingest that are pure decisions: listener
//! socket options, the mandatory `SRTO_STREAMID` gate, `overridePublisher`
//! replacement tracking, read-result classification, and the
//! `Discard`/`Pipeline` readiness state machine. The blocking
//! `srt_startup`/`srt_create_socket`/`srt_accept`/`srt_recvmsg2` loop and the
//! custom AVIO callback live in the safe FFI/SRT owner (they need `unsafe`
//! calls to the raw externs; CONTRACT §1 keeps `unsafe` out of this file).
//!
//! The passphrase is held only as a value to hand to `srt_setsockflag`; it is
//! never formatted. [`ListenerConfig`]'s `Debug` impl redacts it.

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

use crate::media::demux::IngestMode;
use crate::media::patpmt::ProbeError;

/// Default SRT listen port (`STRIMSERVER_SRT_PORT`, §5.1).
pub const DEFAULT_SRT_PORT: u16 = 9000;
/// Default SRT latency in milliseconds.
pub const DEFAULT_LATENCY_MS: u32 = 200;
/// SRT receive timeout (`SRTO_RCVTIMEO`, §5.1).
pub const RECV_TIMEOUT_MS: i32 = 12_000;
/// SRT send timeout (`SRTO_SNDTIMEO`, §5.1).
pub const SEND_TIMEOUT_MS: i32 = 12_000;
/// Negotiated 128-bit AES key length (`SRTO_PBKEYLEN`).
pub const PBKEYLEN: i32 = 16;
/// Listen backlog (`srt_listen(listener, 2)`).
pub const LISTEN_BACKLOG: i32 = 2;
/// The only accepted publisher stream ID (byte-equal, §5.1).
pub const PUBLISH_STREAM_ID: &str = "publish:ingress0";
/// Epoll wait slice used to observe the session cancellation flag.
pub const EPOLL_WAIT_SLICE_MS: i64 = 250;

/// Listener configuration after validation.
///
/// The passphrase is intentionally private so it cannot be formatted by
/// accident; use [`passphrase`](Self::passphrase) only at the `setsockflag`
/// boundary.
pub struct ListenerConfig {
    bind_addr: SocketAddrV4,
    latency_ms: u32,
    passphrase: SecretString,
}

impl ListenerConfig {
    /// Build and validate listener config.
    ///
    /// The caller supplies the passphrase already resolved from
    /// `SRT_PUBLISH_PASSPHRASE`/`SRT_PUBLISH_PASSPHRASE_FILE`.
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

    /// Bind address (`0.0.0.0:${STRIMSERVER_SRT_PORT}`, host namespace).
    pub fn bind_addr(&self) -> SocketAddrV4 {
        self.bind_addr
    }

    pub fn latency_ms(&self) -> u32 {
        self.latency_ms
    }

    /// The passphrase for `SRTO_PASSPHRASE`. Callers must not log it.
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

/// Listener validation failures (fail-fast at startup, §3/§7.4).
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

/// A socket option value to apply through `srt_setsockflag`.
///
/// The actual `srt_setsockflag` call is made by the FFI owner; this type only
/// carries the intended value so the policy is testable without a socket.
pub enum SockOptValue {
    Int(i32),
    Str(String),
}

/// One listener socket option.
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

/// The exact live-listener socket options from §5.1, in application order.
///
/// `SRTO_TRANSTYPE = SRTT_LIVE`, latency, passphrase, 128-bit key length, 12 s
/// read/write timeouts, and address reuse. `srt_listen` is called with
/// [`LISTEN_BACKLOG`] after these are applied.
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

/// Return `buffer` up to its first NUL, mirroring a C string as returned by
/// `srt_getsockflag(SRTO_STREAMID)`.
pub fn c_string_bytes(buffer: &[u8]) -> &[u8] {
    match buffer.iter().position(|&byte| byte == 0) {
        Some(end) => &buffer[..end],
        None => buffer,
    }
}

/// The mandatory stream-ID gate: exactly `publish:ingress0`, byte-equal.
pub fn stream_id_allowed(stream_id: &[u8]) -> bool {
    stream_id == PUBLISH_STREAM_ID.as_bytes()
}

/// Stream-ID gate for a raw `SRTO_STREAMID` buffer. The retrieval path is
/// mandatory: a buffer that cannot be read must be treated as a rejection by
/// the caller, never bypassed (R22).
pub fn stream_id_allowed_c(buffer: &[u8]) -> bool {
    stream_id_allowed(c_string_bytes(buffer))
}

/// What the listener should do with a freshly accepted session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptDecision {
    /// Correct stream ID: install as the active publisher.
    Accept,
    /// Wrong/missing stream ID: close the socket and count `streamid`.
    RejectStreamId,
}

/// Apply the stream-ID gate.
pub fn decide_accept(stream_id: &[u8]) -> AcceptDecision {
    if stream_id_allowed(stream_id) {
        AcceptDecision::Accept
    } else {
        AcceptDecision::RejectStreamId
    }
}

impl AcceptDecision {
    /// `strimserver_srt_rejected_total` label for a rejection.
    pub fn reject_reason(self) -> Option<&'static str> {
        match self {
            AcceptDecision::Accept => None,
            AcceptDecision::RejectStreamId => Some("streamid"),
        }
    }
}

/// Identity of one accepted publisher session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PublisherId(pub u64);

/// Result of installing an accepted publisher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublisherTransition {
    /// No publisher was active.
    First(PublisherId),
    /// A previous publisher was replaced (`overridePublisher`); the listener
    /// must join the old session before returning here.
    Replaced {
        previous: PublisherId,
        current: PublisherId,
    },
    /// The same identity was accepted again (should not normally happen).
    Duplicate(PublisherId),
}

/// Tracks the single active publisher and models `overridePublisher`.
///
/// Replacement is replacement, not loss: the listener joins the old session
/// before installing the new handle, and the old-session loss is sequenced as
/// offline/new-live by the arbiter (§5.12, M7).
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

    /// Record a new accepted publisher and return whether it replaced one.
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

    /// Record a session end. Returns true when `id` was the active publisher;
    /// a stale/old session ending after replacement must not clear the new one.
    pub fn on_end(&mut self, id: PublisherId) -> bool {
        if self.current == Some(id) {
            self.current = None;
            true
        } else {
            false
        }
    }
}

/// Result of one `srt_recvmsg2` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveOutcome {
    /// `rc` payload bytes.
    Bytes(usize),
    /// `SRTO_RCVTIMEO` elapsed (or a non-blocking would-block result).
    TimedOut,
    /// Peer closed, connection lost, or the socket was cancelled.
    Closed,
}

/// Classify a receive result given the `srt_getlasterror` code.
///
/// A timeout is a session event bounded by `SRTO_RCVTIMEO`; it does not consume
/// supervisor restart budget. The caller closes its own socket in-thread.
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

/// Result of one `srt_sendmsg2` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Sent(usize),
    TimedOut,
    Closed,
}

/// Classify a send result given the `srt_getlasterror` code.
pub fn classify_send(rc: c_int, last_error: c_int) -> SendOutcome {
    if rc >= 0 {
        return SendOutcome::Sent(rc as usize);
    }
    match last_error {
        SRT_ETIMEOUT | SRT_EASYNCSND => SendOutcome::TimedOut,
        _ => SendOutcome::Closed,
    }
}

/// Why the ingress path is not ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReadyReason {
    /// No publisher connected.
    NoPublisher,
    /// Publisher connected, PAT/PMT + HEVC probe in progress.
    Probing,
    /// The probe failed (missing PAT/PMT or non-HEVC PMT stream).
    ProbeFailed,
    /// The demuxed video codec is not HEVC (`reason="codec"`).
    UnsupportedCodec,
    /// The stream-ID gate rejected the publisher.
    StreamIdRejected,
    /// SRT read timed out / connection lost.
    ReadTimeout,
    /// A new publisher replaced this session.
    Replaced,
    /// Shutdown or explicit cancellation.
    Cancelled,
}

impl NotReadyReason {
    /// Metric label for `strimserver_srt_rejected_total`, or `None` when the
    /// transition is not a rejection.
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

    /// Short `not-ready` reason rendered into `/status` and logs.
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

/// `paths.ingress0` readiness.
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

/// State machine for one listener-owned `srt-ingest` session.
///
/// The session is not a supervisor task: publisher loss returns it to the
/// listener with no restart accounting (§4.2/§8.2). It starts in `Discard`
/// when egress is stopped.
#[derive(Debug)]
pub struct IngestSession {
    mode: IngestMode,
    readiness: IngressReadiness,
    cancelled: bool,
    publisher: Option<PublisherId>,
}

impl IngestSession {
    pub fn new(mode: IngestMode) -> Self {
        Self {
            mode,
            readiness: IngressReadiness::NotReady(NotReadyReason::NoPublisher),
            cancelled: false,
            publisher: None,
        }
    }

    pub fn mode(&self) -> IngestMode {
        self.mode
    }

    /// Egress start/stop flips the mode without reconnecting (§4.2).
    pub fn set_mode(&mut self, mode: IngestMode) {
        self.mode = mode;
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

    /// Request cancellation. The owning thread observes this between bounded
    /// epoll/recv waits and closes its own socket in-thread.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// A publisher with the correct stream ID was installed.
    pub fn on_publisher_connected(&mut self, publisher: PublisherId) {
        self.publisher = Some(publisher);
        self.cancelled = false;
        self.readiness = IngressReadiness::NotReady(NotReadyReason::Probing);
    }

    /// The PAT/PMT + HEVC probe passed: publisher connected and validated.
    /// No decoded frame is required for readiness (§5.3).
    pub fn on_probe_ok(&mut self) {
        self.readiness = IngressReadiness::Ready;
    }

    /// The probe failed closed. PMT-level non-HEVC is `reason="probe"`; the
    /// demux-level codec gate uses [`on_codec_rejected`](Self::on_codec_rejected).
    pub fn on_probe_failed(&mut self, _error: &ProbeError) {
        self.readiness = IngressReadiness::NotReady(NotReadyReason::ProbeFailed);
    }

    /// The demuxed `AVCodecParameters.codec_id` was not HEVC (`reason="codec"`).
    pub fn on_codec_rejected(&mut self) {
        self.readiness = IngressReadiness::NotReady(NotReadyReason::UnsupportedCodec);
    }

    /// The `SRTO_STREAMID` gate rejected the connection; readiness is
    /// unaffected because no publisher was ever installed.
    pub fn on_stream_id_rejected(&mut self) {
        if self.publisher.is_none() {
            self.readiness =
                IngressReadiness::NotReady(NotReadyReason::StreamIdRejected);
        }
    }

    /// Publisher loss (close, read timeout, or override of this session).
    pub fn on_publisher_loss(&mut self, reason: NotReadyReason) {
        self.publisher = None;
        self.readiness = IngressReadiness::NotReady(reason);
    }

    /// True when the caller should close the socket and return to `accept`.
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
