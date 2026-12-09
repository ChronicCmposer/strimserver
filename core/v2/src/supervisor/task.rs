//! Supervisor task model and the design's error taxonomy.
//!
//! One `supervisor` thread owns the task registry (§8.1); every other thread
//! reports only through a [`TaskEvent`] or a [`TaskError`].  This module is
//! intentionally pure data: it holds no channels and performs no I/O, so the
//! registry/backoff/shutdown logic in [`super::lifecycle`] stays unit-testable
//! without libav or a GPU.
//!
//! The error enums mirror design Appendix D exactly. `thiserror`'s derive is
//! replaced by hand-written [`fmt::Display`]/[`std::error::Error`] impls so this
//! module has no proc-macro dependency and can be type-checked standalone
//! before the crate wiring lands in wave 3; the rendered messages are identical.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Restart policy for a registered task (§4.2, §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RestartClass {
    /// A failure is unrecoverable: fail the supervisor and exit nonzero.
    Fatal,
    /// A failure consumes the 5-attempts/60-s budget before failing.
    Restartable,
    /// Handled inline by the owning thread; if it reaches the supervisor it is
    /// logged and ignored without restart accounting.
    Tolerated,
}

/// One registered task's immutable specification (§8.1).
///
/// The production supervisor thread is the task executor; there is no stored
/// `run` fn pointer here (MIN-31).
#[derive(Clone)]
pub struct TaskSpec {
    pub name: &'static str,
    pub class: RestartClass,
}

impl fmt::Debug for TaskSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskSpec")
            .field("name", &self.name)
            .field("class", &self.class)
            .finish_non_exhaustive()
    }
}

/// Per-task mutable runtime counters and state (§8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRuntime {
    pub restarts: u32,
    pub last_error: Option<String>,
    pub last_exit: Option<String>,
    pub state: TaskState,
}

impl Default for TaskRuntime {
    fn default() -> Self {
        Self {
            restarts: 0,
            last_error: None,
            last_exit: None,
            state: TaskState::Starting,
        }
    }
}

/// Lifecycle state of one task (§8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskState {
    Starting,
    Running,
    Backoff,
    Failed,
    Stopped,
}

/// Aggregate supervisor state (§8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SupervisorState {
    Starting,
    Healthy,
    Degraded,
    Failed,
}

/// A desired-stage command from `control` to `supervisor` (§4.4, §8.1).
///
/// `StopEgress` carries the timer's stop intent as well: timer expiry commits
/// `desired = stopped` through this command without stopping the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesiredCommand {
    StartEgress,
    StopEgress,
    Shutdown,
}

/// Actual egress stage reported back to `control` (§4.4, §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActualEgress {
    Stopped,
    Running,
}

/// Why a media run ended without a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopCause {
    /// A graceful stop/SIGINT completed the current GOP.
    Completed,
    /// The media-time timer expired at `generation`.
    TimerExpired { generation: u64 },
}

/// The aggregate the supervisor publishes to `control` (§4.4, §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActualState {
    pub egress: ActualEgress,
    /// The supervisor's own desired-egress bit. Control reconciles its
    /// `desired` projection from this authoritative value so a terminal
    /// failure can never leave `/status` showing `desired=running`.
    pub desired: bool,
    pub supervisor: SupervisorState,
    /// The terminal cause when `egress` just became `Stopped`; `None` for a
    /// plain running/stopped transition.
    pub cause: Option<StopCause>,
}

impl Default for ActualState {
    fn default() -> Self {
        Self {
            egress: ActualEgress::Stopped,
            desired: false,
            supervisor: SupervisorState::Starting,
            cause: None,
        }
    }
}

/// Event kinds on the `supervisor → control` channel (§4.4, §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskEventKind {
    Started,
    Running,
    Backoff,
    Restarting,
    Failed,
    Stopped,
    Tolerated,
}

/// One task event. `at` is a monotonic [`std::time::Instant`] captured by the
/// supervisor; the wire snapshot never serializes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEvent {
    pub name: &'static str,
    pub kind: TaskEventKind,
    pub error: Option<String>,
    pub at: std::time::Instant,
}

/// Cancellation token handed to every task thread.
///
/// There are two levels of stop, because the egress close is graceful:
///
/// * **soft stop** ([`Self::request_stop`]) asks the media loop to finish the
///   current output GOP and close the mux. It must **not** abort a blocking SRT
///   read or the pacer, which would truncate the GOP mid-flight;
/// * **hard cancel** ([`Self::cancel`]) is the derived-bound escape hatch: it
///   aborts every blocking read/pacing wait so a stuck stage can be joined.
///
/// Cloning shares both flags.
#[derive(Debug, Clone, Default)]
pub struct ShutdownToken {
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl ShutdownToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request a graceful stop. Idempotent; does not abort blocking I/O.
    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    /// True once [`Self::request_stop`] has been called.
    pub fn is_stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    /// A cloneable view of the soft-stop flag for callers that cannot hold the
    /// token itself.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop_requested.clone()
    }

    /// Raise the hard-cancellation flag. Idempotent.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// True once [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// A cloneable view of the hard-cancellation flag for blocking I/O
    /// callbacks (e.g. the SRT AVIO read path) that cannot hold the token.
    pub fn hard_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    /// Backwards-compatible alias for the hard flag used by blocking I/O.
    pub fn shared_flag(&self) -> Arc<AtomicBool> {
        self.hard_flag()
    }
}

/// The context a task body receives from the supervisor's executor.
#[derive(Debug, Clone)]
pub struct TaskCtx {
    pub name: &'static str,
    pub shutdown: ShutdownToken,
}

impl TaskCtx {
    pub fn new(name: &'static str, shutdown: ShutdownToken) -> Self {
        Self { name, shutdown }
    }
}

/// Top-level task failure (§8.2, Appendix D).
#[derive(Debug)]
pub enum TaskError {
    Fatal(FatalError),
    Restartable(RestartableError),
    Tolerated(ToleratedError),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fatal(inner) => write!(f, "fatal: {inner}"),
            Self::Restartable(inner) => write!(f, "restartable: {inner}"),
            Self::Tolerated(inner) => write!(f, "tolerated: {inner}"),
        }
    }
}

impl std::error::Error for TaskError {}

/// Unrecoverable startup/ownership failures (§8.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FatalError {
    Config(String),
    GpuInit(String),
    NvencInit(String),
    SrtBind(String),
    ControlBind(String),
    OfflineFile(String),
}

impl fmt::Display for FatalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(detail) => write!(f, "config: {detail}"),
            Self::GpuInit(detail) => write!(f, "gpu init: {detail}"),
            Self::NvencInit(detail) => write!(f, "nvenc init: {detail}"),
            Self::SrtBind(detail) => write!(f, "srt bind: {detail}"),
            Self::ControlBind(detail) => write!(f, "control bind: {detail}"),
            Self::OfflineFile(detail) => write!(f, "offline file: {detail}"),
        }
    }
}

impl std::error::Error for FatalError {}

/// Mid-run recoverable failures (§8.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartableError {
    RtmpDisconnect(String),
    DecodeDied(String),
    EncodeDied(String),
    OfflineDecode(String),
    Join(String),
}

impl fmt::Display for RestartableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RtmpDisconnect(detail) => write!(f, "rtmp disconnect: {detail}"),
            Self::DecodeDied(detail) => write!(f, "decode died: {detail}"),
            Self::EncodeDied(detail) => write!(f, "encode died: {detail}"),
            Self::OfflineDecode(detail) => write!(f, "offline decode: {detail}"),
            Self::Join(detail) => write!(f, "task join: {detail}"),
        }
    }
}

impl std::error::Error for RestartableError {}

/// Session-local end of an `srt-ingest` session (§5.1, §8.2).
///
/// This is deliberately **not** a [`TaskError`]: publisher loss never reaches
/// the supervisor and never consumes restart budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    PublisherLost,
    ReadTimeout,
    Overridden,
    ProbeFailed(String),
}

impl fmt::Display for SessionEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PublisherLost => f.write_str("publisher lost"),
            Self::ReadTimeout => f.write_str("read timeout"),
            Self::Overridden => f.write_str("overridden"),
            Self::ProbeFailed(detail) => write!(f, "probe failed: {detail}"),
        }
    }
}

impl std::error::Error for SessionEnd {}

/// Conditions that are counted/logged and otherwise ignored (§8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToleratedError {
    CorruptTs,
    DecodeError,
    NonKeyDrop,
    AudioOverflow,
    MuxBackpressure,
}

impl fmt::Display for ToleratedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptTs => f.write_str("corrupt ts packet"),
            Self::DecodeError => f.write_str("decode error"),
            Self::NonKeyDrop => f.write_str("non-key drop"),
            Self::AudioOverflow => f.write_str("audio overflow"),
            Self::MuxBackpressure => f.write_str("mux backpressure"),
        }
    }
}

impl std::error::Error for ToleratedError {}
