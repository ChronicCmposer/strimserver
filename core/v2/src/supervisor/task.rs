use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RestartClass {
    Fatal,
    Restartable,
    Tolerated,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskState {
    Starting,
    Running,
    Backoff,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SupervisorState {
    Starting,
    Healthy,
    Degraded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesiredCommand {
    StartEgress,
    StopEgress,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActualEgress {
    Stopped,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopCause {
    Completed,
    TimerExpired { generation: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActualState {
    pub egress: ActualEgress,
    pub desired: bool,
    pub supervisor: SupervisorState,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEvent {
    pub name: &'static str,
    pub kind: TaskEventKind,
    pub error: Option<String>,
    pub at: std::time::Instant,
}

#[derive(Debug, Clone, Default)]
pub struct ShutdownToken {
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl ShutdownToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
    }

    pub fn is_stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stop_requested.clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn hard_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub fn shared_flag(&self) -> Arc<AtomicBool> {
        self.hard_flag()
    }
}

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
