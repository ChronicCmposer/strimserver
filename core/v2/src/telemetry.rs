use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use flate2::write::GzEncoder;
use flate2::Compression;

use crate::control::metrics::{Metrics, RTMP_TCP_FIELDS, SRT_SNAPSHOT_FIELDS};
use crate::control::telemetry::TelemetryBus;
use crate::ffi::srt::SrtRecvTiming;

pub const SCHEMA_VERSION: u32 = 1;
pub const STAGE_COUNT: usize = 7;
pub const STAGE_NAMES: [&str; STAGE_COUNT] = [
    "srt", "demux", "decode", "filter", "encode", "mux", "rtmp",
];

pub const STAGE_SRT: usize = 0;
pub const STAGE_DEMUX: usize = 1;
pub const STAGE_DECODE: usize = 2;
pub const STAGE_FILTER: usize = 3;
pub const STAGE_ENCODE: usize = 4;
pub const STAGE_MUX: usize = 5;
pub const STAGE_RTMP: usize = 6;

pub const SUMMARY_MAX_SAMPLES_PER_STAGE: usize = 4096;
pub const SUMMARY_LOG_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub const MEDIA_VIDEO: u8 = 0;
pub const MEDIA_AUDIO: u8 = 1;
pub const SOURCE_LIVE: u8 = 0;
pub const SOURCE_OFFLINE: u8 = 1;

pub const DROP_DECODE_ERROR: u8 = 0;
pub const DROP_FILTER_ERROR: u8 = 1;
pub const DROP_LEDGER: u8 = 2;
pub const DROP_BOUNDARY: u8 = 3;
const DROP_REASON_NAMES: [&str; 4] = ["decode-error", "filter-error", "ledger", "boundary"];

static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_FRAME_SEQ: AtomicU64 = AtomicU64::new(1);
static EPOCH: AtomicU64 = AtomicU64::new(1);
static CLOCK_EPOCH_UNIX_NS: AtomicU64 = AtomicU64::new(0);

fn init_clock_anchor() -> u64 {
    let anchor = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    CLOCK_EPOCH_UNIX_NS.store(anchor, Ordering::Relaxed);
    anchor
}

pub fn clock_epoch_unix_ns() -> u64 {
    let current = CLOCK_EPOCH_UNIX_NS.load(Ordering::Relaxed);
    if current != 0 {
        return current;
    }
    init_clock_anchor()
}

pub fn monotonic_ns() -> u64 {
    crate::ffi::av::monotonic_ns()
}

pub fn unix_now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockAnchor {
    pub unix_ns: u64,
    pub mono_ns: u64,
}

impl ClockAnchor {
    pub fn now() -> Self {
        Self {
            unix_ns: unix_now_ns(),
            mono_ns: monotonic_ns(),
        }
    }

    pub fn step_from(self, previous: ClockAnchor) -> i128 {
        let unix_delta = i128::from(self.unix_ns) - i128::from(previous.unix_ns);
        let mono_delta = i128::from(self.mono_ns) - i128::from(previous.mono_ns);
        unix_delta - mono_delta
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObsSeiFields {
    pub session_id: u64,
    pub frame_id: u64,
    pub timeline_ns: u64,
    pub unix_ns: u64,
    pub clock_offset_ns: i64,
}

pub fn set_epoch(epoch: u64) {
    EPOCH.store(epoch, Ordering::Relaxed);
}

pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Relaxed)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StageSpan {
    pub enter_ns: u64,
    pub exit_ns: u64,
    pub bytes: u64,
    pub wait_ns: u64,
    pub gpu_enter_ns: u64,
    pub gpu_exit_ns: u64,
    pub gpu_present: u8,
    pub present: u8,
    pub transport: SrtRecvTiming,
}

impl StageSpan {
    pub fn mark(&mut self, enter_ns: u64, exit_ns: u64) {
        self.enter_ns = enter_ns;
        self.exit_ns = exit_ns;
        self.present = 1;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FrameTrace {
    pub trace_id: u64,
    pub epoch: u64,
    pub frame_seq: u64,
    pub source: u8,
    pub media: u8,
    pub keyframe: u8,
    pub dropped: u8,
    pub drop_stage: u8,
    pub drop_reason: u8,
    pub generation: u64,
    pub pts_us: i64,
    pub dts_us: i64,
    pub mono_ns: u64,
    pub unix_ns: Option<u64>,
    pub obs: Option<ObsSeiFields>,
    pub encode_output_ns: Option<u64>,
    pub encode_latency_ns: Option<u64>,
    pub encode_wait_ns: Option<u64>,
    pub residence_ns: Option<u64>,
    pub out_bytes: u64,
    pub out_stream_index: i32,
    pub stages: [StageSpan; STAGE_COUNT],
}

impl FrameTrace {
    pub fn new(media: u8, source: u8, generation: u64) -> Self {
        let mono_ns = monotonic_ns();
        Self {
            trace_id: NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed),
            epoch: epoch(),
            frame_seq: NEXT_FRAME_SEQ.fetch_add(1, Ordering::Relaxed),
            source,
            media,
            keyframe: 0,
            dropped: 0,
            drop_stage: 0,
            drop_reason: 0,
            generation,
            pts_us: 0,
            dts_us: 0,
            mono_ns,
            unix_ns: Some(unix_now_ns()),
            obs: None,
            encode_output_ns: None,
            encode_latency_ns: None,
            encode_wait_ns: None,
            residence_ns: None,
            out_bytes: 0,
            out_stream_index: -1,
            stages: [StageSpan::default(); STAGE_COUNT],
        }
    }

    pub fn stage_mut(&mut self, stage: usize) -> &mut StageSpan {
        &mut self.stages[stage]
    }

    pub fn mark_drop(&mut self, stage: usize, reason: u8) {
        self.dropped = 1;
        self.drop_stage = stage as u8;
        self.drop_reason = reason;
    }

    fn stage_residence_ns(&self) -> Option<u64> {
        let srt = &self.stages[STAGE_SRT];
        let mux = &self.stages[STAGE_MUX];
        if srt.present == 0 || mux.present == 0 {
            return None;
        }
        Some(mux.exit_ns.saturating_sub(srt.enter_ns))
    }

    fn resolve_encode_latency_ns(&self) -> Option<u64> {
        if let Some(latency_ns) = self.encode_latency_ns {
            return Some(latency_ns);
        }
        let output_ns = self.encode_output_ns?;
        let stage = &self.stages[STAGE_ENCODE];
        if stage.present == 0 || stage.exit_ns == output_ns {
            return None;
        }
        Some(output_ns.saturating_sub(stage.exit_ns))
    }

    fn write_json<W: Write>(&self, out: &mut W) -> io::Result<()> {
        write!(
            out,
            "{{\"schema_version\":{},\"trace_id\":{},\"epoch\":{},\"frame_seq\":{},\"source\":\"{}\",\"media\":\"{}\",\"pts_us\":{},\"dts_us\":{},\"keyframe\":{},\"mono_ns\":{},\"generation\":{}",
            SCHEMA_VERSION,
            self.trace_id,
            self.epoch,
            self.frame_seq,
            source_name(self.source),
            media_name(self.media),
            self.pts_us,
            self.dts_us,
            self.keyframe,
            self.mono_ns,
            self.generation,
        )?;
        if let Some(unix_ns) = self.unix_ns {
            write!(out, ",\"unix_ns\":{unix_ns}")?;
        }
        if let Some(obs) = self.obs {
            write!(
                out,
                ",\"obs_session_id\":{},\"obs_frame_id\":{},\"obs_timeline_ns\":{},\"obs_unix_ns\":{},\"obs_clock_offset_ns\":{}",
                obs.session_id,
                obs.frame_id,
                obs.timeline_ns,
                obs.unix_ns,
                obs.clock_offset_ns,
            )?;
        }
        if let Some(output_ns) = self.encode_output_ns {
            write!(out, ",\"encode_output_ns\":{output_ns}")?;
        }
        if let Some(latency_ns) = self.resolve_encode_latency_ns() {
            write!(out, ",\"encode_latency_ns\":{latency_ns}")?;
        }
        if let Some(wait_ns) = self.encode_wait_ns {
            write!(out, ",\"encode_wait_ns\":{wait_ns}")?;
        }
        if let Some(residence_ns) = self.residence_ns.or_else(|| self.stage_residence_ns()) {
            write!(out, ",\"residence_ns\":{residence_ns}")?;
        }
        out.write_all(b",\"stages\":[")?;
        let mut first = true;
        for (index, stage) in self.stages.iter().enumerate() {
            if stage.present == 0 {
                continue;
            }
            if !first {
                out.write_all(b",")?;
            }
            first = false;
            write!(
                out,
                "{{\"name\":\"{}\",\"enter_ns\":{},\"exit_ns\":{},\"bytes\":{}",
                STAGE_NAMES[index], stage.enter_ns, stage.exit_ns, stage.bytes
            )?;
            if stage.wait_ns != 0 {
                write!(out, ",\"wait_ns\":{}", stage.wait_ns)?;
            }
            if stage.gpu_present != 0 {
                write!(
                    out,
                    ",\"gpu_enter_ns\":{},\"gpu_exit_ns\":{}",
                    stage.gpu_enter_ns, stage.gpu_exit_ns
                )?;
            }
            if stage.transport.recv_msgs != 0 {
                write!(
                    out,
                    ",\"first_srctime\":{},\"last_srctime\":{},\"first_pktseq\":{},\"last_pktseq\":{},\"first_msgno\":{},\"last_msgno\":{},\"recv_msgs\":{},\"recv_start_ns\":{},\"recv_end_ns\":{}",
                    stage.transport.first_srctime,
                    stage.transport.last_srctime,
                    stage.transport.first_pktseq,
                    stage.transport.last_pktseq,
                    stage.transport.first_msgno,
                    stage.transport.last_msgno,
                    stage.transport.recv_msgs,
                    stage.transport.recv_start_ns,
                    stage.transport.recv_end_ns,
                )?;
            }
            out.write_all(b"}")?;
        }
        write!(
            out,
            "],\"out\":{{\"bytes\":{},\"stream_index\":{}}},\"drop\":",
            self.out_bytes, self.out_stream_index
        )?;
        if self.dropped != 0 {
            write!(
                out,
                "{{\"stage\":\"{}\",\"reason\":\"{}\"}}",
                STAGE_NAMES
                    .get(self.drop_stage as usize)
                    .copied()
                    .unwrap_or("unknown"),
                DROP_REASON_NAMES
                    .get(self.drop_reason as usize)
                    .copied()
                    .unwrap_or("unknown")
            )?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b"}\n")
    }
}

/// Outcome of a non-blocking GPU timing resolution attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuResolution {
    Ready,
    Pending,
    Error,
}

/// Non-Copy owner for a trace whose GPU timing events are still unresolved.
/// Derefs to the underlying `FrameTrace`; dropping it destroys any events that
/// were never finalized. `finish` folds non-blocking elapsed results into the
/// numeric trace fields before the events are destroyed.
pub struct PendingTrace {
    trace: FrameTrace,
    filter_gpu_start: Option<crate::ffi::av::gpu::GpuEvent>,
    filter_gpu_end: Option<crate::ffi::av::gpu::GpuEvent>,
    encode_gpu_start: Option<crate::ffi::av::gpu::GpuEvent>,
    encode_gpu_end: Option<crate::ffi::av::gpu::GpuEvent>,
}

impl PendingTrace {
    pub fn new(trace: FrameTrace) -> Self {
        Self {
            trace,
            filter_gpu_start: None,
            filter_gpu_end: None,
            encode_gpu_start: None,
            encode_gpu_end: None,
        }
    }

    pub fn set_filter_gpu_start(&mut self, event: Option<crate::ffi::av::gpu::GpuEvent>) {
        self.filter_gpu_start = event;
    }

    pub fn set_filter_gpu_end(&mut self, event: Option<crate::ffi::av::gpu::GpuEvent>) {
        self.filter_gpu_end = event;
    }

    pub fn set_encode_gpu_start(&mut self, event: Option<crate::ffi::av::gpu::GpuEvent>) {
        self.encode_gpu_start = event;
    }

    pub fn set_encode_gpu_end(&mut self, event: Option<crate::ffi::av::gpu::GpuEvent>) {
        self.encode_gpu_end = event;
    }

    /// True while this trace still owns at least one unresolved GPU event that
    /// must be routed through the deferred media-thread queue.
    pub fn has_gpu_events(&self) -> bool {
        self.filter_gpu_start.is_some()
            || self.filter_gpu_end.is_some()
            || self.encode_gpu_start.is_some()
            || self.encode_gpu_end.is_some()
    }

    pub fn finish(self) -> FrameTrace {
        let PendingTrace {
            mut trace,
            filter_gpu_start,
            filter_gpu_end,
            encode_gpu_start,
            encode_gpu_end,
        } = self;
        populate_gpu_stage(
            &mut trace.stages[STAGE_FILTER],
            filter_gpu_start.as_ref(),
            filter_gpu_end.as_ref(),
        );
        populate_gpu_stage(
            &mut trace.stages[STAGE_ENCODE],
            encode_gpu_start.as_ref(),
            encode_gpu_end.as_ref(),
        );
        trace
    }

    /// Non-blocking resolution used by the deferred queue. All unresolved
    /// pairs are queried before any trace mutation: any error dominates a
    /// not-ready status, not-ready keeps the trace pending, and only an
    /// all-ready result writes numeric GPU fields.
    pub fn resolve_gpu_timings(&mut self) -> GpuResolution {
        let filter = resolve_pair(
            self.filter_gpu_start.as_ref(),
            self.filter_gpu_end.as_ref(),
        );
        let encode = resolve_pair(
            self.encode_gpu_start.as_ref(),
            self.encode_gpu_end.as_ref(),
        );
        if matches!(filter, PairResolution::Error)
            || matches!(encode, PairResolution::Error)
        {
            return GpuResolution::Error;
        }
        if matches!(filter, PairResolution::Pending)
            || matches!(encode, PairResolution::Pending)
        {
            return GpuResolution::Pending;
        }
        if let PairResolution::Elapsed(ns) = filter {
            set_gpu_stage(&mut self.trace.stages[STAGE_FILTER], ns);
        }
        if let PairResolution::Elapsed(ns) = encode {
            set_gpu_stage(&mut self.trace.stages[STAGE_ENCODE], ns);
        }
        GpuResolution::Ready
    }

    /// Consume a trace after a successful `resolve_gpu_timings`, keeping the
    /// numeric fields it wrote and destroying all owned events exactly once.
    pub fn finish_resolved(self) -> FrameTrace {
        let PendingTrace { trace, .. } = self;
        trace
    }

    /// Consume a trace without GPU timings, clearing any GPU fields and
    /// destroying all owned events exactly once.
    pub fn finish_without_gpu(self) -> FrameTrace {
        let PendingTrace { mut trace, .. } = self;
        clear_gpu_stage(&mut trace.stages[STAGE_FILTER]);
        clear_gpu_stage(&mut trace.stages[STAGE_ENCODE]);
        trace
    }
}

impl std::ops::Deref for PendingTrace {
    type Target = FrameTrace;

    fn deref(&self) -> &Self::Target {
        &self.trace
    }
}

impl std::ops::DerefMut for PendingTrace {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.trace
    }
}

impl From<FrameTrace> for PendingTrace {
    fn from(trace: FrameTrace) -> Self {
        Self::new(trace)
    }
}

enum PairResolution {
    Absent,
    Pending,
    Error,
    Elapsed(u64),
}

fn resolve_pair(
    start: Option<&crate::ffi::av::gpu::GpuEvent>,
    end: Option<&crate::ffi::av::gpu::GpuEvent>,
) -> PairResolution {
    let (Some(start), Some(end)) = (start, end) else {
        return PairResolution::Absent;
    };
    use crate::ffi::av::gpu::GpuQuery;
    let start_query = start.query();
    let end_query = end.query();
    if matches!(start_query, GpuQuery::Error(_)) || matches!(end_query, GpuQuery::Error(_)) {
        return PairResolution::Error;
    }
    if start_query != GpuQuery::Complete || end_query != GpuQuery::Complete {
        return PairResolution::Pending;
    }
    match start.elapsed_since(end) {
        Ok(ns) => PairResolution::Elapsed(ns),
        Err(_) => PairResolution::Error,
    }
}

fn set_gpu_stage(stage: &mut StageSpan, elapsed_ns: u64) {
    stage.gpu_enter_ns = 0;
    stage.gpu_exit_ns = elapsed_ns;
    stage.gpu_present = 1;
}

fn clear_gpu_stage(stage: &mut StageSpan) {
    stage.gpu_enter_ns = 0;
    stage.gpu_exit_ns = 0;
    stage.gpu_present = 0;
}

fn populate_gpu_stage(
    stage: &mut StageSpan,
    start: Option<&crate::ffi::av::gpu::GpuEvent>,
    end: Option<&crate::ffi::av::gpu::GpuEvent>,
) {
    let (Some(start), Some(end)) = (start, end) else {
        return;
    };
    if let Some((enter, exit)) = crate::ffi::av::gpu::elapsed(start, end) {
        stage.gpu_enter_ns = enter;
        stage.gpu_exit_ns = exit;
        stage.gpu_present = 1;
    }
}

fn source_name(source: u8) -> &'static str {
    if source == SOURCE_OFFLINE {
        "offline"
    } else {
        "live"
    }
}

fn media_name(media: u8) -> &'static str {
    if media == MEDIA_AUDIO {
        "audio"
    } else {
        "video"
    }
}

#[derive(Clone, Debug)]
pub struct TelemetryConfig {
    pub dir: PathBuf,
    pub rotate_seconds: u64,
    pub file_max_bytes: u64,
    pub compress: bool,
    pub summary_seconds: u64,
    pub buffer_seconds: u64,
    pub sse_max_clients: usize,
    pub clock_anchor_seconds: u64,
    pub clock_step_warn_ns: u64,
}

impl TelemetryConfig {
    pub fn queue_capacity(&self) -> usize {
        const EXPECTED_RATE: u64 = 160;
        (EXPECTED_RATE.saturating_mul(self.buffer_seconds.max(1)) as usize).clamp(64, 1_000_000)
    }
}

#[derive(Default)]
pub struct TelemetryCounters {
    pub disk_overflow_blocks: AtomicU64,
    pub disk_queue_depth: AtomicU64,
    pub events_written: AtomicU64,
    pub stage_events: [AtomicU64; STAGE_COUNT],
}

impl TelemetryCounters {
    fn inc_stage(&self, stage: usize) {
        if let Some(counter) = self.stage_events.get(stage) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub struct TelemetryHandle {
    tx: Sender<FrameTrace>,
    counters: Arc<TelemetryCounters>,
}

impl TelemetryHandle {
    pub fn disabled() -> Self {
        let (tx, rx) = bounded(1);
        drop(rx);
        Self {
            tx,
            counters: Arc::new(TelemetryCounters::default()),
        }
    }

    #[cfg(feature = "software")]
    #[doc(hidden)]
    pub fn recording() -> (Self, Receiver<FrameTrace>) {
        let (tx, rx) = bounded(1024);
        (
            Self {
                tx,
                counters: Arc::new(TelemetryCounters::default()),
            },
            rx,
        )
    }

    pub fn record(&self, trace: FrameTrace) {
        self.counters
            .disk_queue_depth
            .store(self.tx.len() as u64, Ordering::Relaxed);
        match self.tx.try_send(trace) {
            Ok(()) => {}
            Err(TrySendError::Full(trace)) => {
                let blocks = self
                    .counters
                    .disk_overflow_blocks
                    .fetch_add(1, Ordering::Relaxed);
                if blocks.is_power_of_two() {
                    log::warn!(
                        target: "telemetry",
                        "telemetry disk queue full; blocking media thread (block #{})",
                        blocks
                    );
                }
                let _ = self.tx.send(trace);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
        self.counters
            .disk_queue_depth
            .store(self.tx.len() as u64, Ordering::Relaxed);
    }

    pub fn counters(&self) -> &Arc<TelemetryCounters> {
        &self.counters
    }
}

pub struct TelemetryService {
    handle: TelemetryHandle,
    shutdown: Arc<AtomicBool>,
    writer: Option<JoinHandle<()>>,
    compressor_tx: Option<Sender<PathBuf>>,
    compressor: Option<JoinHandle<()>>,
}

impl TelemetryService {
    pub fn start(
        config: TelemetryConfig,
        bus: Arc<TelemetryBus>,
        metrics: Arc<Metrics>,
    ) -> io::Result<Self> {
        init_clock_anchor();
        fs::create_dir_all(&config.dir)?;

        let (tx, rx) = bounded(config.queue_capacity());
        let (compressor_tx, compressor_rx) = bounded::<PathBuf>(64);
        let writer_compressor_tx = compressor_tx.clone();
        let counters = Arc::new(TelemetryCounters::default());
        let shutdown = Arc::new(AtomicBool::new(false));

        let writer = {
            let config = config.clone();
            let counters = counters.clone();
            let shutdown = shutdown.clone();
            let bus = bus.clone();
            let metrics = metrics.clone();
            thread::Builder::new()
                .name("telemetry-writer".to_owned())
                .spawn(move || {
                    run_writer(config, rx, writer_compressor_tx, counters, bus, metrics, shutdown);
                })?
        };
        let compressor = {
            let shutdown = shutdown.clone();
            thread::Builder::new()
                .name("telemetry-compressor".to_owned())
                .spawn(move || run_compressor(compressor_rx, shutdown))?
        };

        Ok(Self {
            handle: TelemetryHandle { tx, counters },
            shutdown,
            writer: Some(writer),
            compressor_tx: Some(compressor_tx),
            compressor: Some(compressor),
        })
    }

    pub fn handle(&self) -> TelemetryHandle {
        self.handle.clone()
    }

    pub fn counters(&self) -> &Arc<TelemetryCounters> {
        &self.handle.counters
    }

    pub fn shutdown(&mut self, bound: Duration) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.writer.take() {
            join_bounded(handle, bound, "telemetry writer");
        }
        self.compressor_tx.take();
        if let Some(handle) = self.compressor.take() {
            join_bounded(handle, bound, "telemetry compressor");
        }
    }
}

impl Drop for TelemetryService {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(5));
    }
}

fn join_bounded(handle: JoinHandle<()>, bound: Duration, name: &str) {
    let (done_tx, done_rx) = bounded(1);
    let joiner = thread::Builder::new()
        .name(format!("{name}-join"))
        .spawn(move || {
            let _ = handle.join();
            let _ = done_tx.send(());
        });
    match joiner {
        Ok(_) => {
            if done_rx.recv_timeout(bound).is_err() {
                log::warn!(target: "telemetry", "{name} did not stop within {bound:?}");
            }
        }
        Err(error) => log::warn!(target: "telemetry", "{name} join spawn failed: {error}"),
    }
}

struct CurrentFile {
    file: BufWriter<File>,
    path: PathBuf,
    segment_start: SystemTime,
    segment_start_mono: Instant,
    bytes: u64,
    segment_index: u64,
}

impl CurrentFile {
    fn open(dir: &Path, index: u64) -> io::Result<Self> {
        let path = dir.join("telemetry.ndjson");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let metadata = file.metadata()?;
        Ok(Self {
            file: BufWriter::new(file),
            path,
            segment_start: SystemTime::now(),
            segment_start_mono: Instant::now(),
            bytes: metadata.len(),
            segment_index: index,
        })
    }

    fn write_line(&mut self, line: &[u8]) -> io::Result<()> {
        self.file.write_all(line)?;
        self.file.flush()?;
        self.bytes = self.bytes.saturating_add(line.len() as u64);
        Ok(())
    }

    fn rotate(&mut self, dir: &Path) -> io::Result<Option<PathBuf>> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        let rotated = rotated_name(dir, self.segment_start, self.segment_index);
        fs::rename(&self.path, &rotated)?;
        self.segment_start = SystemTime::now();
        self.segment_start_mono = Instant::now();
        self.bytes = 0;
        self.segment_index = self.segment_index.wrapping_add(1);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.file = BufWriter::new(file);
        Ok(Some(rotated))
    }
}

fn utc_iso_stamp(at: SystemTime) -> String {
    let seconds = at
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs / 3_600;
    let minute = (secs % 3_600) / 60;
    let second = secs % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn rotated_name(dir: &Path, at: SystemTime, index: u64) -> PathBuf {
    unique_name(dir, &utc_iso_stamp(at), "telemetry-", ".ndjson", index)
}

fn summary_rotated_name(dir: &Path, at: SystemTime, index: u64) -> PathBuf {
    unique_name(dir, &utc_iso_stamp(at), "telemetry-summary-", ".log", index)
}

fn unique_name(
    dir: &Path,
    stamp: &str,
    prefix: &str,
    suffix: &str,
    start: u64,
) -> PathBuf {
    let base = dir.join(format!("{prefix}{stamp}{suffix}"));
    if !base.exists() {
        return base;
    }
    let mut index = start;
    loop {
        let candidate = dir.join(format!("{prefix}{stamp}-{index}{suffix}"));
        if !candidate.exists() {
            return candidate;
        }
        index = index.wrapping_add(1);
    }
}

struct SummaryLog {
    dir: PathBuf,
    path: PathBuf,
    file: BufWriter<File>,
    bytes: u64,
    max_bytes: u64,
    index: u64,
}

impl SummaryLog {
    fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with_cap(dir, SUMMARY_LOG_MAX_BYTES)
    }

    fn open_with_cap(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let path = dir.join("telemetry-summary.log");
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            dir: dir.to_path_buf(),
            path,
            file: BufWriter::new(file),
            bytes,
            max_bytes,
            index: 0,
        })
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let bytes = line.len() as u64;
        if self.bytes > 0 && self.bytes.saturating_add(bytes) > self.max_bytes {
            self.rotate()?;
        }
        self.file.write_all(line.as_bytes())?;
        self.file.flush()?;
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        let rotated = summary_rotated_name(&self.dir, SystemTime::now(), self.index);
        fs::rename(&self.path, &rotated)?;
        self.index = self.index.wrapping_add(1);
        self.bytes = 0;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.file = BufWriter::new(file);
        Ok(())
    }

    fn sync(&mut self) {
        let _ = self.file.flush();
        let _ = self.file.get_ref().sync_data();
    }
}

#[derive(Default)]
struct StageStats {
    count: u64,
    min_ns: u64,
    max_ns: u64,
    sum_ns: u128,
    samples: Vec<u64>,
}

impl StageStats {
    fn absorb(&mut self, duration_ns: u64) {
        self.count += 1;
        if self.count == 1 {
            self.min_ns = duration_ns;
            self.max_ns = duration_ns;
        } else {
            self.min_ns = self.min_ns.min(duration_ns);
            self.max_ns = self.max_ns.max(duration_ns);
        }
        self.sum_ns = self.sum_ns.saturating_add(duration_ns as u128);
        if self.samples.len() < SUMMARY_MAX_SAMPLES_PER_STAGE {
            self.samples.push(duration_ns);
        }
    }

    fn mean_ns(&self) -> u64 {
        if self.count == 0 {
            0
        } else {
            (self.sum_ns / self.count as u128).min(u64::MAX as u128) as u64
        }
    }

    fn percentile_ns(&self, percentile: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let rank = ((percentile * sorted.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1);
        sorted[rank]
    }

    fn to_json(&self) -> String {
        format!(
            "{{\"count\":{},\"min_ns\":{},\"mean_ns\":{},\"max_ns\":{},\"p50_ns\":{},\"p95_ns\":{},\"p99_ns\":{}}}",
            self.count,
            if self.count == 0 { 0 } else { self.min_ns },
            self.mean_ns(),
            if self.count == 0 { 0 } else { self.max_ns },
            self.percentile_ns(0.50),
            self.percentile_ns(0.95),
            self.percentile_ns(0.99),
        )
    }
}

struct Summary {
    frames: u64,
    video: u64,
    audio: u64,
    dropped: u64,
    bytes_out: u64,
    stages: [StageStats; STAGE_COUNT],
    residence: StageStats,
    filter_gpu: StageStats,
    encode_gpu: StageStats,
    range_end_ns: u64,
    window_start_unix_ns: Option<u64>,
}

impl Summary {
    fn new(start_ns: u64) -> Self {
        Self {
            frames: 0,
            video: 0,
            audio: 0,
            dropped: 0,
            bytes_out: 0,
            stages: std::array::from_fn(|_| StageStats::default()),
            residence: StageStats::default(),
            filter_gpu: StageStats::default(),
            encode_gpu: StageStats::default(),
            range_end_ns: start_ns,
            window_start_unix_ns: None,
        }
    }

    fn absorb(&mut self, trace: &FrameTrace) {
        self.frames += 1;
        if trace.media == MEDIA_AUDIO {
            self.audio += 1;
        } else {
            self.video += 1;
        }
        if trace.dropped != 0 {
            self.dropped += 1;
        }
        self.bytes_out = self.bytes_out.saturating_add(trace.out_bytes);
        self.range_end_ns = trace.mono_ns;
        for (index, stage) in trace.stages.iter().enumerate() {
            if stage.present != 0 {
                self.stages[index].absorb(stage.exit_ns.saturating_sub(stage.enter_ns));
            }
        }
        if let Some(residence_ns) = trace.residence_ns.or_else(|| trace.stage_residence_ns()) {
            self.residence.absorb(residence_ns);
        }
        let filter = &trace.stages[STAGE_FILTER];
        if filter.gpu_present != 0 {
            self.filter_gpu
                .absorb(filter.gpu_exit_ns.saturating_sub(filter.gpu_enter_ns));
        }
        let encode = &trace.stages[STAGE_ENCODE];
        if encode.gpu_present != 0 {
            self.encode_gpu
                .absorb(encode.gpu_exit_ns.saturating_sub(encode.gpu_enter_ns));
        }
    }

    fn to_json(&self, window_ns: u64, metrics: &Metrics) -> String {
        let stage_json: Vec<String> = self
            .stages
            .iter()
            .enumerate()
            .map(|(index, stats)| format!("\"{}\":{}", STAGE_NAMES[index], stats.to_json()))
            .collect();
        let residence = self.residence.to_json();
        let gpu = format!(
            "{{\"filter\":{},\"encode\":{}}}",
            self.filter_gpu.to_json(),
            self.encode_gpu.to_json()
        );
        let srt = snapshot_json(SRT_SNAPSHOT_FIELDS, &metrics.srt_snapshot_values());
        let tcp = snapshot_json(RTMP_TCP_FIELDS, &metrics.rtmp_tcp_values());
        let window_start = match self.window_start_unix_ns {
            Some(unix_ns) => format!(",\"window_start_unix_ns\":{unix_ns}"),
            None => String::new(),
        };
        format!(
            "{{\"schema_version\":{},\"type\":\"summary\",\"window_ns\":{}{},\"frames\":{},\"video\":{},\"audio\":{},\"dropped\":{},\"out_bytes\":{},\"stages\":{{{}}},\"residence\":{},\"gpu\":{},\"srt\":{{{}}},\"rtmp_tcp\":{{{}}}}}\n",
            SCHEMA_VERSION,
            window_ns,
            window_start,
            self.frames,
            self.video,
            self.audio,
            self.dropped,
            self.bytes_out,
            stage_json.join(","),
            residence,
            gpu,
            srt,
            tcp
        )
    }
}

fn clock_anchor_line(sample: ClockAnchor) -> String {
    format!(
        "{{\"schema_version\":{},\"type\":\"clock_anchor\",\"unix_ns\":{},\"mono_ns\":{}}}\n",
        SCHEMA_VERSION, sample.unix_ns, sample.mono_ns
    )
}

fn snapshot_json(fields: &[(&str, &str, &str)], values: &[u64]) -> String {
    fields
        .iter()
        .zip(values)
        .map(|((name, _, _), value)| format!("\"{name}\":{value}"))
        .collect::<Vec<_>>()
        .join(",")
}

const WRITER_POLL_INTERVAL: Duration = Duration::from_millis(200);

struct WriterState {
    config: TelemetryConfig,
    current: CurrentFile,
    summary: Summary,
    summary_log: Option<SummaryLog>,
    summary_interval: Duration,
    rotate_interval: Duration,
    clock_anchor_interval: Duration,
    clock_step_warn_ns: u64,
    last_summary: Instant,
    last_clock_anchor: Instant,
    last_clock_anchor_sample: Option<ClockAnchor>,
    pending_audio: Vec<String>,
    compressor_tx: Sender<PathBuf>,
    counters: Arc<TelemetryCounters>,
    bus: Arc<TelemetryBus>,
    metrics: Arc<Metrics>,
}

impl WriterState {
    fn open(
        config: TelemetryConfig,
        compressor_tx: Sender<PathBuf>,
        counters: Arc<TelemetryCounters>,
        bus: Arc<TelemetryBus>,
        metrics: Arc<Metrics>,
    ) -> io::Result<Self> {
        let current = CurrentFile::open(&config.dir, 0)?;
        let summary_interval = Duration::from_secs(config.summary_seconds.max(1));
        let rotate_interval = Duration::from_secs(config.rotate_seconds.max(1));
        let clock_anchor_interval = Duration::from_secs(config.clock_anchor_seconds.max(1));
        let clock_step_warn_ns = config.clock_step_warn_ns;
        let mut summary = Summary::new(monotonic_ns());
        summary.window_start_unix_ns = Some(unix_now_ns());
        let last_summary = Instant::now();
        let last_clock_anchor = Instant::now();
        let summary_log = match SummaryLog::open(&config.dir) {
            Ok(log) => Some(log),
            Err(error) => {
                log::error!(target: "telemetry", "open summary log: {error}");
                None
            }
        };
        Ok(Self {
            config,
            current,
            summary,
            summary_log,
            summary_interval,
            rotate_interval,
            clock_anchor_interval,
            clock_step_warn_ns,
            last_summary,
            last_clock_anchor,
            last_clock_anchor_sample: None,
            pending_audio: Vec::new(),
            compressor_tx,
            counters,
            bus,
            metrics,
        })
    }

    fn handle_trace(&mut self, trace: &FrameTrace, queue_depth: u64) {
        self.counters
            .disk_queue_depth
            .store(queue_depth, Ordering::Relaxed);
        let mut line = Vec::with_capacity(512);
        if trace.write_json(&mut line).is_err() {
            return;
        }
        if self.current.write_line(&line).is_err() {
            log::error!(target: "telemetry", "write telemetry file failed");
            return;
        }
        self.counters.events_written.fetch_add(1, Ordering::Relaxed);
        self.summary.absorb(trace);
        note_trace_metrics(&self.metrics, &self.counters, trace);
        publish_trace(&self.bus, trace, &mut self.pending_audio);
    }

    fn write_summary_if_due(&mut self, now: Instant) {
        if now.duration_since(self.last_summary) < self.summary_interval {
            return;
        }
        let window_ns = now.duration_since(self.last_summary).as_nanos() as u64;
        let line = self.summary.to_json(window_ns, &self.metrics);
        if self.current.write_line(line.as_bytes()).is_err() {
            log::error!(target: "telemetry", "write telemetry summary failed");
        }
        if let Some(log) = self.summary_log.as_mut() {
            if let Err(error) = log.write_line(&line) {
                log::error!(target: "telemetry", "write telemetry summary log failed: {error}");
            }
        }
        self.bus.publish(summary_sse(line.trim_end()).into_bytes());
        if window_ns > 0 {
            let bitrate = (self.summary.bytes_out as u128)
                .saturating_mul(8)
                .saturating_mul(1_000_000_000)
                / window_ns as u128;
            self.metrics
                .set_telemetry_egress_bitrate_bps(bitrate.min(u64::MAX as u128) as u64);
        }
        self.last_summary = now;
        self.summary = Summary::new(monotonic_ns());
        self.summary.window_start_unix_ns = Some(unix_now_ns());
    }

    fn emit_clock_anchor(&mut self, sample: ClockAnchor) -> io::Result<Option<i128>> {
        let line = clock_anchor_line(sample);
        self.current.write_line(line.as_bytes())?;
        let step = self
            .last_clock_anchor_sample
            .map(|previous| sample.step_from(previous));
        self.last_clock_anchor_sample = Some(sample);
        let warned = step.filter(|delta| delta.unsigned_abs() > u128::from(self.clock_step_warn_ns));
        if let Some(delta) = warned {
            log::warn!(
                target: "telemetry",
                "clock step detected: unix-mono drift {} ns exceeds {} ns warning threshold",
                delta,
                self.clock_step_warn_ns
            );
        }
        Ok(warned)
    }

    fn write_clock_anchor_if_due(&mut self, now: Instant) -> bool {
        if now.duration_since(self.last_clock_anchor) < self.clock_anchor_interval {
            return false;
        }
        let result = self.emit_clock_anchor(ClockAnchor::now());
        self.last_clock_anchor = now;
        match result {
            Ok(_) => true,
            Err(error) => {
                log::error!(target: "telemetry", "write telemetry clock anchor failed: {error}");
                false
            }
        }
    }

    fn rotate_if_due(&mut self, now: Instant) {
        let due = now.duration_since(self.current.segment_start_mono) >= self.rotate_interval
            || self.current.bytes >= self.config.file_max_bytes;
        if !due {
            return;
        }
        match self.current.rotate(&self.config.dir) {
            Ok(Some(path)) => {
                if self.config.compress && self.compressor_tx.send(path).is_err() {
                    log::warn!(target: "telemetry", "compressor channel closed");
                }
            }
            Ok(None) => {}
            Err(error) => log::error!(target: "telemetry", "rotate telemetry file: {error}"),
        }
    }

    fn drain_on_shutdown(&mut self, rx: &Receiver<FrameTrace>) {
        while let Ok(trace) = rx.try_recv() {
            let mut line = Vec::with_capacity(512);
            if trace.write_json(&mut line).is_ok() {
                let _ = self.current.write_line(&line);
            }
        }
        let _ = self.current.file.flush();
    }

    fn finish(&mut self) {
        if let Some(log) = self.summary_log.as_mut() {
            log.sync();
        }
        self.counters.disk_queue_depth.store(0, Ordering::Relaxed);
    }
}

fn run_writer(
    config: TelemetryConfig,
    rx: Receiver<FrameTrace>,
    compressor_tx: Sender<PathBuf>,
    counters: Arc<TelemetryCounters>,
    bus: Arc<TelemetryBus>,
    metrics: Arc<Metrics>,
    shutdown: Arc<AtomicBool>,
) {
    let mut state = match WriterState::open(config, compressor_tx, counters, bus, metrics) {
        Ok(state) => state,
        Err(error) => {
            log::error!(target: "telemetry", "open telemetry file: {error}");
            return;
        }
    };

    loop {
        let stopping = shutdown.load(Ordering::Relaxed);
        match rx.recv_timeout(WRITER_POLL_INTERVAL) {
            Ok(trace) => state.handle_trace(&trace, rx.len() as u64),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
        let now = Instant::now();
        state.write_summary_if_due(now);
        state.write_clock_anchor_if_due(now);
        state.rotate_if_due(now);
        if stopping {
            state.drain_on_shutdown(&rx);
            break;
        }
    }
    state.finish();
}

fn note_trace_metrics(metrics: &Metrics, counters: &TelemetryCounters, trace: &FrameTrace) {
    for (index, stage) in trace.stages.iter().enumerate() {
        if stage.present != 0 {
            counters.inc_stage(index);
            metrics.inc_telemetry_stage_event(STAGE_NAMES[index]);
        }
    }
    metrics.set_telemetry_disk_queue_depth(
        counters.disk_queue_depth.load(Ordering::Relaxed),
    );
    metrics.set_telemetry_disk_overflow_blocks(
        counters.disk_overflow_blocks.load(Ordering::Relaxed),
    );
}

fn publish_trace(bus: &TelemetryBus, trace: &FrameTrace, pending_audio: &mut Vec<String>) {
    if trace.media == MEDIA_AUDIO {
        let mut line = Vec::with_capacity(512);
        if trace.write_json(&mut line).is_ok() {
            let mut text = String::from_utf8_lossy(&line).into_owned();
            while text.ends_with('\n') {
                text.pop();
            }
            pending_audio.push(text);
            if pending_audio.len() > 256 {
                pending_audio.remove(0);
            }
        }
        return;
    }
    let mut video = Vec::with_capacity(512);
    if trace.write_json(&mut video).is_err() {
        return;
    }
    let mut text = String::from_utf8_lossy(&video).into_owned();
    while text.ends_with('\n') {
        text.pop();
    }
    let audio = pending_audio.join(",");
    pending_audio.clear();
    let payload = format!(
        "{{\"type\":\"trace\",\"video\":{},\"audio\":[{}]}}",
        text, audio
    );
    bus.publish(trace_sse(&payload).into_bytes());
}

fn trace_sse(payload: &str) -> String {
    format!("event: trace\ndata: {payload}\n\n")
}

fn summary_sse(payload: &str) -> String {
    format!("event: summary\ndata: {payload}\n\n")
}

fn run_compressor(rx: Receiver<PathBuf>, shutdown: Arc<AtomicBool>) {
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(path) => {
                if let Err(error) = compress_file(&path) {
                    log::warn!(
                        target: "telemetry",
                        "compress {} failed: {error}; leaving original in place",
                        path.display()
                    );
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if shutdown.load(Ordering::Relaxed) && rx.is_empty() {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub fn compress_file(path: &Path) -> io::Result<PathBuf> {
    let gz = path.with_extension("ndjson.gz");
    let tmp = path.with_extension("ndjson.gz.tmp");
    {
        let input = File::open(path)?;
        let output = File::create(&tmp)?;
        let mut encoder = GzEncoder::new(output, Compression::default());
        let mut reader = io::BufReader::new(input);
        io::copy(&mut reader, &mut encoder)?;
        let output = encoder.finish()?;
        output.sync_all()?;
    }
    fs::rename(&tmp, &gz)?;
    if let Some(parent) = gz.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    fs::remove_file(path)?;
    Ok(gz)
}

pub fn gunzip_to_vec(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let file = File::open(path)?;
    let mut decoder = flate2::read::GzDecoder::new(file);
    let mut bytes = Vec::new();
    decoder.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn trace_json_for_test(trace: &FrameTrace) -> String {
    let mut line = Vec::new();
    trace.write_json(&mut line).expect("in-memory JSON write");
    String::from_utf8(line).expect("utf8")
}

pub type SharedWriter = Mutex<Option<BufWriter<File>>>;

#[cfg(test)]
#[path = "telemetry_test.rs"]
mod tests;
