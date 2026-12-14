use core::fmt;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::av::EncodedPacket;

pub const DEFAULT_RTMP_WRITE_STALL_MS: u64 = 2_000;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandwidthTest {
    Enabled,
    Disabled,
}

impl BandwidthTest {
    pub fn query_parameter(self) -> &'static str {
        match self {
            BandwidthTest::Enabled => "?bandwidthtest=true",
            BandwidthTest::Disabled => "",
        }
    }
}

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

    pub fn url(&self) -> String {
        format!(
            "rtmp://{}/app/{}{}",
            self.server,
            self.stream_key,
            self.bandwidth.query_parameter()
        )
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlvOptions {
    pub no_duration_filesize: bool,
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

#[derive(Clone, Copy, Debug)]
pub struct MuxConfig {
    pub flv: FlvOptions,
    pub write_stall: Duration,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            flv: FlvOptions::default(),
            write_stall: Duration::from_millis(DEFAULT_RTMP_WRITE_STALL_MS),
        }
    }
}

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

pub struct WriteDeadline {
    deadline_us: AtomicI64,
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

    pub fn arm(&self, stall: Duration) {
        self.aborted.store(false, Ordering::Release);
        let stall_us = duration_us(stall);
        self.last_arm_us.store(stall_us, Ordering::Release);
        let deadline = now_us().saturating_add(stall_us);
        self.deadline_us.store(deadline, Ordering::Release);
    }

    pub fn last_arm(&self) -> Option<Duration> {
        let us = self.last_arm_us.load(Ordering::Acquire);
        if us == DISARMED {
            None
        } else {
            Some(Duration::from_micros(us.max(0) as u64))
        }
    }

    pub fn is_armed(&self) -> bool {
        self.deadline_us.load(Ordering::Acquire) != DISARMED
    }

    pub fn disarm(&self) {
        self.deadline_us.store(DISARMED, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    pub fn expired(&self) -> bool {
        let deadline = self.deadline_us.load(Ordering::Acquire);
        if deadline == DISARMED || now_us() <= deadline {
            return false;
        }
        self.aborted.store(true, Ordering::Release);
        true
    }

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

pub use crate::ffi::av::avformat::TcpInfo;

pub trait RtmpSession {
    fn write_header(&mut self) -> Result<(), MuxError>;
    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError>;
    fn write_trailer(&mut self) -> Result<(), MuxError>;
    fn tcp_info(&self) -> Option<TcpInfo> {
        None
    }
}

fn now_us() -> i64 {
    monotonic_origin()
        .elapsed()
        .as_micros()
        .min(i64::MAX as u128) as i64
}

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
