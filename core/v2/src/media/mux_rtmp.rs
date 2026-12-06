//! FLV/RTMP output muxing (§5.9, §5.10, §5.14).
//!
//! This module owns the output side of the encoded pipeline:
//!
//! * build the ingest URL from the server, stream key and `BANDWIDTH_TEST`;
//! * keep the two encoded mux queues and merge them by DTS;
//! * own the reconnect/backoff state machine and the write-stall deadline;
//! * never drop an encoded packet individually while a session is up, and
//!   discard the whole backlog only when reconnecting (§5.10).
//!
//! The actual libav `AVFormatContext`/`AVIOContext` calls live behind the
//! [`RtmpSession`] seam so this module contains no `unsafe` (CONTRACT §1).
//! The libav-backed implementation is provided by the FFI wiring and must
//! create a fresh context per connection, copy `AVCodecParameters` into the
//! FLV streams, and use the supplied [`WriteDeadline`] as its
//! `interrupt_callback` opaque payload.

use core::fmt;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::av::EncodedPacket;

/// Initial reconnect delay (§5.10).
pub const RECONNECT_INITIAL_MS: u64 = 1_000;
/// Reconnect delay cap (§5.10).
pub const RECONNECT_CAP_MS: u64 = 30_000;
/// A connection held this long resets the backoff (§5.10).
pub const RECONNECT_STABLE_MS: u64 = 30_000;
/// Default `RTMP_WRITE_STALL_MS` (§5.10, §7).
pub const DEFAULT_RTMP_WRITE_STALL_MS: u64 = 2_000;
/// `BANDWIDTH_TEST` values accepted by the v1 shell (§5.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandwidthTest {
    Enabled,
    Disabled,
}

impl BandwidthTest {
    /// `?bandwidthtest=true` when enabled, otherwise an empty string.
    pub fn query_parameter(self) -> &'static str {
        match self {
            BandwidthTest::Enabled => "?bandwidthtest=true",
            BandwidthTest::Disabled => "",
        }
    }
}

/// Parse `BANDWIDTH_TEST` exactly like `core/transcode.sh:274-285` (§5.9).
///
/// Empty or absent is a startup error; membership is case-insensitive.
pub fn parse_bandwidth_test(raw: Option<&str>) -> Result<BandwidthTest, MuxError> {
    let value = raw.map(str::trim).filter(|value| !value.is_empty());
    let Some(value) = value else {
        return Err(MuxError::MissingBandwidthTest);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Ok(BandwidthTest::Enabled),
        "0" | "false" | "no" | "n" | "off" => Ok(BandwidthTest::Disabled),
        _ => Err(MuxError::InvalidBandwidthTest(value.to_owned())),
    }
}

/// The redacted ingest URL.  The stream key is never rendered by `Debug` or
/// `Display`; only [`IngestUrl::url`] exposes it to libav itself (§5.9).
#[derive(Clone, PartialEq, Eq)]
pub struct IngestUrl {
    server: String,
    stream_key: String,
    bandwidth: BandwidthTest,
}

impl IngestUrl {
    pub fn new(server: impl Into<String>, stream_key: impl Into<String>, bandwidth: BandwidthTest) -> Self {
        Self {
            server: server.into(),
            stream_key: stream_key.into(),
            bandwidth,
        }
    }

    /// Build from the environment values, validating `BANDWIDTH_TEST`.
    pub fn from_env(
        server: impl Into<String>,
        stream_key: impl Into<String>,
        bandwidth_test: Option<&str>,
    ) -> Result<Self, MuxError> {
        Ok(Self::new(
            server,
            stream_key,
            parse_bandwidth_test(bandwidth_test)?,
        ))
    }

    /// The URL handed to libavformat.  Never log this value unredacted.
    pub fn url(&self) -> String {
        format!(
            "rtmp://{}/app/{}{}",
            self.server,
            self.stream_key,
            self.bandwidth.query_parameter()
        )
    }

    /// Safe for logs and errors (§4, §9).
    pub fn redacted(&self) -> String {
        format!(
            "rtmp://{}/app/<redacted>{}",
            self.server,
            self.bandwidth.query_parameter()
        )
    }
}

impl fmt::Debug for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestUrl")
            .field("url", &self.redacted())
            .finish()
    }
}

impl fmt::Display for IngestUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// FLV/RTMP output options reproducing the v1 command line (§5.9).
///
/// v1 passed `-avioflags direct`, but ffmpeg's muxer opens the output with
/// `AVIO_FLAG_WRITE` only (`fftools/ffmpeg_mux_init.c:3429`); `avio_flags` is
/// applied on demux, not mux (`libavformat/demux.c:180`).  The option was a
/// no-op in v1.  Direct AVIO on the RTMP output breaks FLV's onMetaData size
/// back-patch (`libavformat/aviobuf.c` requires `!direct` for an in-buffer
/// seek), so it is deliberately not part of this profile (D112).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlvOptions {
    /// `-flvflags no_duration_filesize`.
    pub no_duration_filesize: bool,
    /// `-flush_packets 1` / `AVFMT_FLAG_FLUSH_PACKETS`.
    pub flush_packets: bool,
}

impl Default for FlvOptions {
    fn default() -> Self {
        Self {
            no_duration_filesize: true,
            flush_packets: true,
        }
    }
}

/// Runtime tuning for the mux/reconnect loop.
#[derive(Clone, Copy, Debug)]
pub struct MuxConfig {
    pub flv: FlvOptions,
    pub write_stall: Duration,
    pub stable_after: Duration,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            flv: FlvOptions::default(),
            write_stall: Duration::from_millis(DEFAULT_RTMP_WRITE_STALL_MS),
            stable_after: Duration::from_millis(RECONNECT_STABLE_MS),
        }
    }
}

/// Output-side failures.  Variants never carry the unredacted URL or key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MuxError {
    MissingBandwidthTest,
    InvalidBandwidthTest(String),
    Connect(String),
    Header(String),
    Write(String),
    Trailer(String),
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MuxError::MissingBandwidthTest => {
                f.write_str("BANDWIDTH_TEST is required (use true/false)")
            }
            MuxError::InvalidBandwidthTest(value) => {
                write!(f, "Invalid BANDWIDTH_TEST: '{}' (use true/false)", value)
            }
            MuxError::Connect(detail) => write!(f, "RTMP connect failed: {detail}"),
            MuxError::Header(detail) => write!(f, "FLV header failed: {detail}"),
            MuxError::Write(detail) => write!(f, "RTMP write failed: {detail}"),
            MuxError::Trailer(detail) => write!(f, "FLV trailer failed: {detail}"),
        }
    }
}

impl std::error::Error for MuxError {}

/// A lock-free deadline shared with libav's interrupt callback.
///
/// Before each `av_interleaved_write_frame` the writer arms the deadline; the
/// callback calls [`WriteDeadline::interrupt`], which returns 1 once the clock
/// passes the deadline and latches `aborted` (§5.10).
pub struct WriteDeadline {
    deadline_us: AtomicI64,
    /// Last stall passed to `arm`, in microseconds; inspection for EF5 tests
    /// (MAJ-13 proves header/trailer use the configured value).
    last_arm_us: AtomicI64,
    aborted: AtomicBool,
}

const DISARMED: i64 = i64::MAX;

impl WriteDeadline {
    pub fn new() -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED),
            last_arm_us: AtomicI64::new(DISARMED),
            aborted: AtomicBool::new(false),
        }
    }

    /// Arm the deadline `stall` from now.
    pub fn arm(&self, stall: Duration) {
        self.aborted.store(false, Ordering::Release);
        let stall_us = duration_us(stall);
        self.last_arm_us.store(stall_us, Ordering::Release);
        let deadline = now_us().saturating_add(stall_us);
        self.deadline_us.store(deadline, Ordering::Release);
    }

    /// The stall passed to the most recent `arm`, or `None` if never armed.
    pub fn last_arm(&self) -> Option<Duration> {
        let us = self.last_arm_us.load(Ordering::Acquire);
        if us == DISARMED {
            None
        } else {
            Some(Duration::from_micros(us.max(0) as u64))
        }
    }

    /// `true` while a write deadline is armed (inspection for EF5 tests).
    pub fn is_armed(&self) -> bool {
        self.deadline_us.load(Ordering::Acquire) != DISARMED
    }

    /// Disarm and clear any abort latch after a successful write.
    pub fn disarm(&self) {
        self.deadline_us.store(DISARMED, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    /// `true` when an armed deadline has passed.  Latches `aborted`.
    pub fn expired(&self) -> bool {
        let deadline = self.deadline_us.load(Ordering::Acquire);
        if deadline == DISARMED || now_us() <= deadline {
            return false;
        }
        self.aborted.store(true, Ordering::Release);
        true
    }

    /// libav interrupt callback body: 1 means abort, 0 continue.
    pub fn interrupt(&self) -> i32 {
        if self.expired() {
            1
        } else {
            0
        }
    }

    pub fn aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }
}

impl Default for WriteDeadline {
    fn default() -> Self {
        Self::new()
    }
}

/// Jittered exponential reconnect backoff (§5.10).
#[derive(Clone, Copy, Debug)]
pub struct ReconnectBackoff {
    next_ms: u64,
    cap_ms: u64,
}

impl ReconnectBackoff {
    pub fn new() -> Self {
        Self {
            next_ms: RECONNECT_INITIAL_MS,
            cap_ms: RECONNECT_CAP_MS,
        }
    }

    /// Return this attempt's delay and advance to the next doubling step.
    /// `jitter` is a unit value in `[0.0, 1.0]`; the applied factor is
    /// `0.5 + 0.5 * jitter`, i.e. `[0.5, 1.0]` (§5.10).
    pub fn next_delay(&mut self, jitter: f64) -> Duration {
        let base = self.next_ms;
        self.next_ms = self.next_ms.saturating_mul(2).min(self.cap_ms);
        let factor = 0.5 + 0.5 * jitter.clamp(0.0, 1.0);
        let micros = (base as f64 * factor * 1_000.0).round() as u64;
        Duration::from_micros(micros)
    }

    /// Reset after a connection has stayed up long enough (§5.10).
    pub fn reset(&mut self) {
        self.next_ms = RECONNECT_INITIAL_MS;
    }

    pub fn next_ms(&self) -> u64 {
        self.next_ms
    }
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self::new()
    }
}

/// The libav-backed connection abstraction.  A session owns one
/// `AVFormatContext`/`AVIOContext` and must drop it when returned.
pub trait RtmpSession {
    /// Write the FLV header and start the RTMP session.
    fn write_header(&mut self) -> Result<(), MuxError>;
    /// Write one packet (the backend sets `stream_index` and rescales
    /// timestamps to the stream time base).
    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError>;
    /// Write the FLV trailer/END on graceful stop only.
    fn write_trailer(&mut self) -> Result<(), MuxError>;
}

fn now_us() -> i64 {
    monotonic_origin()
        .elapsed()
        .as_micros()
        .min(i64::MAX as u128) as i64
}

/// Process-local monotonic origin.  Deadline arithmetic must not use the wall
/// clock: an NTP step would otherwise extend or shorten a bounded wait (D72).
fn monotonic_origin() -> &'static Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now)
}

fn duration_us(duration: Duration) -> i64 {
    duration.as_micros().min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn write_deadline_uses_a_monotonic_clock() {
        // D72: the deadline is computed from a monotonic origin; arming then
        // waiting past it must expire, and disarming must clear the latch.
        let deadline = WriteDeadline::new();
        assert!(!deadline.is_armed());
        deadline.arm(Duration::from_millis(50));
        assert!(deadline.is_armed());
        assert!(!deadline.expired());
        std::thread::sleep(Duration::from_millis(120));
        assert!(deadline.expired());
        assert_eq!(deadline.interrupt(), 1);
        assert!(deadline.aborted());
        deadline.disarm();
        assert!(!deadline.is_armed());
        assert_eq!(deadline.interrupt(), 0);
    }

    #[test]
    fn zero_stall_never_arms_a_wait_beyond_the_interval() {
        let deadline = WriteDeadline::new();
        deadline.arm(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        assert!(deadline.expired());
        deadline.disarm();
    }
}
