//! Always-on per-stage telemetry (trace writer, disk persistence, SSE feed).
//!
//! The media thread only builds a fixed-size [`FrameTrace`] POD and hands it to
//! a bounded channel.  A dedicated writer thread is the only place that
//! formats JSON, touches the disk, rotates/gzips files, and publishes the
//! pre-serialized SSE payload.  Disk is written first (lossless); the SSE bus
//! is best-effort and bounded, so a slow network client can never block media.
//!
//! All durations are derived from `CLOCK_MONOTONIC` nanoseconds.  Wall-clock
//! time is used only for the process anchor and the rotated-file name.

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

/// Disk schema version for every NDJSON object.
pub const SCHEMA_VERSION: u32 = 1;
/// Number of physical stages in the trace chain.
pub const STAGE_COUNT: usize = 7;
/// Stage names, indexed by the [`Stage`] discriminants.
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

/// Per-stage latency samples retained for one summary window.  The count and
/// min/max/mean always cover every span; percentiles are exact up to this cap
/// and ignore further samples so writer memory stays bounded.
pub const SUMMARY_MAX_SAMPLES_PER_STAGE: usize = 4096;
/// Rotate `telemetry-summary.log` before a line would push it past this size.
pub const SUMMARY_LOG_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub const MEDIA_VIDEO: u8 = 0;
pub const MEDIA_AUDIO: u8 = 1;
pub const SOURCE_LIVE: u8 = 0;
pub const SOURCE_OFFLINE: u8 = 1;

/// Drop reason codes; serialized as readable names.
pub const DROP_DECODE_ERROR: u8 = 0;
pub const DROP_FILTER_ERROR: u8 = 1;
pub const DROP_LEDGER: u8 = 2;
pub const DROP_BOUNDARY: u8 = 3;
const DROP_REASON_NAMES: [&str; 4] = ["decode-error", "filter-error", "ledger", "boundary"];

/// `true` when the current process build can emit CUDA stream events.
static GPU_TIMING_READY: AtomicBool = AtomicBool::new(false);
/// Process-local trace identity counter (no hashing).
static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);
/// Process-local completed-frame sequence counter.
static NEXT_FRAME_SEQ: AtomicU64 = AtomicU64::new(1);
/// Media epoch; bumped by the runtime on a new source epoch.
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// Wall-clock anchor captured once at process start.
static CLOCK_EPOCH_UNIX_NS: AtomicU64 = AtomicU64::new(0);

fn init_clock_anchor() -> u64 {
    let anchor = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    CLOCK_EPOCH_UNIX_NS.store(anchor, Ordering::Relaxed);
    anchor
}

/// Anchor the wall clock once; repeated calls are idempotent.
pub fn clock_epoch_unix_ns() -> u64 {
    let current = CLOCK_EPOCH_UNIX_NS.load(Ordering::Relaxed);
    if current != 0 {
        return current;
    }
    init_clock_anchor()
}

/// Current `CLOCK_MONOTONIC` nanoseconds.
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec`; CLOCK_MONOTONIC is always
    // available on Linux.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

/// Set the process media epoch (source generation runs).
pub fn set_epoch(epoch: u64) {
    EPOCH.store(epoch, Ordering::Relaxed);
}

pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Relaxed)
}

/// One stage span.  `present` is 0 when the stage did not run for this frame.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StageSpan {
    pub enter_ns: u64,
    pub exit_ns: u64,
    pub bytes: u64,
    pub wait_ns: u64,
    pub gpu_start_event: u64,
    pub gpu_end_event: u64,
    pub present: u8,
}

impl StageSpan {
    pub fn mark(&mut self, enter_ns: u64, exit_ns: u64) {
        self.enter_ns = enter_ns;
        self.exit_ns = exit_ns;
        self.present = 1;
    }
}

/// One fixed-size trace record produced by the media thread.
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
    pub out_bytes: u64,
    pub out_stream_index: i32,
    pub stages: [StageSpan; STAGE_COUNT],
}

impl FrameTrace {
    pub fn new(media: u8, source: u8, generation: u64) -> Self {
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
            mono_ns: monotonic_ns(),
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

    /// Serialize to one compact NDJSON object.  Runs only on the writer thread.
    fn write_json<W: Write>(
        &self,
        out: &mut W,
        mut gpu: impl FnMut(u64, u64) -> Option<(u64, u64)>,
    ) -> io::Result<()> {
        write!(
            out,
            "{{\"schema_version\":{},\"trace_id\":{},\"epoch\":{},\"frame_seq\":{},\"source\":\"{}\",\"media\":\"{}\",\"pts_us\":{},\"dts_us\":{},\"keyframe\":{},\"mono_ns\":{},\"generation\":{},\"stages\":[",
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
            if stage.gpu_start_event != 0 && stage.gpu_end_event != 0 {
                if let Some((enter, exit)) = gpu(stage.gpu_start_event, stage.gpu_end_event) {
                    write!(out, ",\"gpu_enter_ns\":{},\"gpu_exit_ns\":{}", enter, exit)?;
                }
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

/// Runtime configuration for the telemetry service (validated by `Config`).
#[derive(Clone, Debug)]
pub struct TelemetryConfig {
    pub dir: PathBuf,
    pub rotate_seconds: u64,
    pub file_max_bytes: u64,
    pub compress: bool,
    pub summary_seconds: u64,
    pub buffer_seconds: u64,
    pub sse_max_clients: usize,
}

impl TelemetryConfig {
    /// Bounded media->writer queue capacity (~160 events/s by default).
    pub fn queue_capacity(&self) -> usize {
        const EXPECTED_RATE: u64 = 160;
        (EXPECTED_RATE.saturating_mul(self.buffer_seconds.max(1)) as usize).clamp(64, 1_000_000)
    }
}

/// Shared counters used by the metrics renderer and tests.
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

/// The cheap media-thread handle.  Cloning is a channel-sender clone.
#[derive(Clone)]
pub struct TelemetryHandle {
    tx: Sender<FrameTrace>,
    counters: Arc<TelemetryCounters>,
}

impl TelemetryHandle {
    /// A no-op handle for unit tests that never inspect traces.
    pub fn disabled() -> Self {
        let (tx, rx) = bounded(1);
        drop(rx);
        Self {
            tx,
            counters: Arc::new(TelemetryCounters::default()),
        }
    }

    /// A handle whose traces a test can receive and inspect.  Only compiled
    /// for the software test build so it never widens the release API.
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

    /// Send one trace.  The bounded channel applies backpressure: on overflow
    /// the producer blocks (and records the block) rather than losing disk data.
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
                // A disconnected writer is a shutdown condition, not data loss
                // we can recover from; drop the trace rather than hang forever.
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

/// Owns the writer and compressor threads.  Dropping without `shutdown` leaves
/// the threads running; callers must shut down explicitly.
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
        GPU_TIMING_READY.store(crate::ffi::av::gpu::available(), Ordering::Relaxed);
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

    /// Stop the writer, close the current file (never compressing it), signal
    /// the compressor, and join both under `bound`.  The original plain file is
    /// left intact if the compressor is interrupted.
    pub fn shutdown(&mut self, bound: Duration) {
        self.shutdown.store(true, Ordering::SeqCst);
        // The writer sees the flag within its recv timeout.
        if let Some(handle) = self.writer.take() {
            join_bounded(handle, bound, "telemetry writer");
        }
        // Closing the compressor input lets it drain and exit.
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

    /// Close and rename the current file; returns the rotated path when it
    /// should be compressed.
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

/// A literal UTC ISO-8601 start stamp, e.g. `2026-12-11T18:00:00Z`.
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

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian, UTC).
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

/// First non-existent `<prefix><stamp><suffix>` or `...-<n><suffix>`.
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

/// Continuous, size-capped appender for `telemetry-summary.log`.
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
        // A flush reaches the page cache for stackctl; fsync waits for rotation
        // or shutdown so five-second summaries never force a disk barrier.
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
    range_end_ns: u64,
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
            range_end_ns: start_ns,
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
    }

    fn to_json(&self, window_ns: u64, metrics: &Metrics) -> String {
        let stage_json: Vec<String> = self
            .stages
            .iter()
            .enumerate()
            .map(|(index, stats)| format!("\"{}\":{}", STAGE_NAMES[index], stats.to_json()))
            .collect();
        let srt = snapshot_json(SRT_SNAPSHOT_FIELDS, &metrics.srt_snapshot_values());
        let tcp = snapshot_json(RTMP_TCP_FIELDS, &metrics.rtmp_tcp_values());
        format!(
            "{{\"schema_version\":{},\"type\":\"summary\",\"window_ns\":{},\"frames\":{},\"video\":{},\"audio\":{},\"dropped\":{},\"out_bytes\":{},\"stages\":{{{}}},\"srt\":{{{}}},\"rtmp_tcp\":{{{}}}}}\n",
            SCHEMA_VERSION,
            window_ns,
            self.frames,
            self.video,
            self.audio,
            self.dropped,
            self.bytes_out,
            stage_json.join(","),
            srt,
            tcp
        )
    }
}

fn snapshot_json(fields: &[(&str, &str, &str)], values: &[u64]) -> String {
    fields
        .iter()
        .zip(values)
        .map(|((name, _, _), value)| format!("\"{name}\":{value}"))
        .collect::<Vec<_>>()
        .join(",")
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
    let mut current = match CurrentFile::open(&config.dir, 0) {
        Ok(file) => file,
        Err(error) => {
            log::error!(target: "telemetry", "open telemetry file: {error}");
            return;
        }
    };
    let summary_interval = Duration::from_secs(config.summary_seconds.max(1));
    let rotate_interval = Duration::from_secs(config.rotate_seconds.max(1));
    let mut summary = Summary::new(monotonic_ns());
    let mut last_summary = Instant::now();
    let mut pending_audio: Vec<String> = Vec::new();
    let mut summary_log = match SummaryLog::open(&config.dir) {
        Ok(log) => Some(log),
        Err(error) => {
            log::error!(target: "telemetry", "open summary log: {error}");
            None
        }
    };

    loop {
        let stopping = shutdown.load(Ordering::Relaxed);
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(trace) => {
                counters.disk_queue_depth.store(rx.len() as u64, Ordering::Relaxed);
                let mut line = Vec::with_capacity(512);
                if trace
                    .write_json(&mut line, |start, end| crate::ffi::av::gpu::try_elapsed(start, end))
                    .is_ok()
                {
                    if current.write_line(&line).is_err() {
                        log::error!(target: "telemetry", "write telemetry file failed");
                    } else {
                        counters.events_written.fetch_add(1, Ordering::Relaxed);
                        summary.absorb(&trace);
                        note_trace_metrics(&metrics, &counters, &trace);
                        publish_trace(&bus, &trace, &mut pending_audio);
                    }
                    crate::ffi::av::gpu::destroy_stage_events(&trace);
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        if now.duration_since(last_summary) >= summary_interval {
            let window_ns = now.duration_since(last_summary).as_nanos() as u64;
            let line = summary.to_json(window_ns, &metrics);
            if current.write_line(line.as_bytes()).is_err() {
                log::error!(target: "telemetry", "write telemetry summary failed");
            }
            if let Some(log) = summary_log.as_mut() {
                if let Err(error) = log.write_line(&line) {
                    log::error!(target: "telemetry", "write telemetry summary log failed: {error}");
                }
            }
            bus.publish(summary_sse(line.trim_end()).into_bytes());
            if window_ns > 0 {
                let bitrate = (summary.bytes_out as u128)
                    .saturating_mul(8)
                    .saturating_mul(1_000_000_000)
                    / window_ns as u128;
                metrics.set_telemetry_egress_bitrate_bps(
                    bitrate.min(u64::MAX as u128) as u64,
                );
            }
            last_summary = now;
            summary = Summary::new(monotonic_ns());
        }

        let rotate = now.duration_since(current.segment_start_mono) >= rotate_interval
            || current.bytes >= config.file_max_bytes;
        if rotate {
            match current.rotate(&config.dir) {
                Ok(Some(path)) => {
                    if config.compress {
                        if compressor_tx.send(path).is_err() {
                            log::warn!(target: "telemetry", "compressor channel closed");
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => log::error!(target: "telemetry", "rotate telemetry file: {error}"),
            }
        }

        if stopping {
            // Drain anything already queued, then close without compressing the
            // current file (spec: shutdown never compresses it).
            while let Ok(trace) = rx.try_recv() {
                let mut line = Vec::with_capacity(512);
                if trace
                    .write_json(&mut line, |start, end| crate::ffi::av::gpu::try_elapsed(start, end))
                    .is_ok()
                {
                    let _ = current.write_line(&line);
                }
                crate::ffi::av::gpu::destroy_stage_events(&trace);
            }
            let _ = current.file.flush();
            break;
        }
    }
    if let Some(log) = summary_log.as_mut() {
        log.sync();
    }
    counters.disk_queue_depth.store(0, Ordering::Relaxed);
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
        if trace
            .write_json(&mut line, |start, end| crate::ffi::av::gpu::try_elapsed(start, end))
            .is_ok()
        {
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
    if trace
        .write_json(&mut video, |start, end| crate::ffi::av::gpu::try_elapsed(start, end))
        .is_err()
    {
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

/// Gzip a rotated file through a `.tmp`, fsync, atomic rename, then remove the
/// plain source.  On any failure the plain original is left intact.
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

/// Decompress a `.ndjson.gz` file in memory (tests and manifest tooling).
pub fn gunzip_to_vec(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let file = File::open(path)?;
    let mut decoder = flate2::read::GzDecoder::new(file);
    let mut bytes = Vec::new();
    decoder.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A serialized trace line for tests without touching the filesystem.
pub fn trace_json_for_test(trace: &FrameTrace) -> String {
    let mut line = Vec::new();
    trace
        .write_json(&mut line, |_, _| None)
        .expect("in-memory JSON write");
    String::from_utf8(line).expect("utf8")
}

/// Kept for callers that need a mutex-free writer slot (e.g. tests).
pub type SharedWriter = Mutex<Option<BufWriter<File>>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strimserver-telemetry-{name}-{}-{}",
            std::process::id(),
            monotonic_ns()
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn trace_json_has_the_readable_schema() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 7);
        trace.frame_seq = 3;
        trace.pts_us = 100;
        trace.dts_us = 90;
        trace.keyframe = 1;
        trace.out_bytes = 1234;
        trace.out_stream_index = 0;
        trace.stage_mut(STAGE_SRT).mark(10, 20);
        trace.stage_mut(STAGE_SRT).bytes = 42;
        trace.stage_mut(STAGE_SRT).wait_ns = 5;
        trace.stage_mut(STAGE_DEMUX).mark(20, 30);
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"schema_version\":1"));
        assert!(json.contains("\"trace_id\":"));
        assert!(json.contains("\"source\":\"live\""));
        assert!(json.contains("\"media\":\"video\""));
        assert!(json.contains("\"name\":\"srt\""));
        assert!(json.contains("\"wait_ns\":5"));
        assert!(json.contains("\"out\":{\"bytes\":1234,\"stream_index\":0}"));
        assert!(json.ends_with("\"drop\":null}\n"));
    }

    #[test]
    fn dropped_trace_emits_a_partial_chain() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_OFFLINE, 1);
        trace.stage_mut(STAGE_DEMUX).mark(1, 2);
        trace.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"drop\":{\"stage\":\"decode\",\"reason\":\"decode-error\"}"));
        assert!(!json.contains("\"name\":\"filter\""));
    }

    #[test]
    fn rotation_and_gzip_round_trip_keep_original_until_success() {
        let dir = tempdir("gzip");
        let plain = dir.join("telemetry-00001-000000Z.ndjson");
        let payload = b"{\"schema_version\":1}\n".repeat(100);
        fs::write(&plain, &payload).expect("write plain");
        let gz = compress_file(&plain).expect("compress");
        assert!(!plain.exists());
        assert!(gz.extension().and_then(|ext| ext.to_str()) == Some("gz"));
        assert_eq!(gunzip_to_vec(&gz).expect("gunzip"), payload);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rotated_names_are_unique_and_prefixed() {
        let dir = tempdir("names");
        let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let first = rotated_name(&dir, at, 0);
        assert!(first
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("telemetry-") && name.ends_with("Z.ndjson")));
        fs::write(&first, b"x").expect("touch");
        let second = rotated_name(&dir, at, 1);
        assert_ne!(first, second);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn full_queue_blocks_and_records_the_overflow() {
        use std::sync::atomic::Ordering;
        let (tx, rx) = bounded(1);
        let counters = Arc::new(TelemetryCounters::default());
        let handle = TelemetryHandle {
            tx,
            counters: counters.clone(),
        };
        handle.record(FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1));
        let producer = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                handle.record(FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 2));
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            counters.disk_overflow_blocks.load(Ordering::Relaxed),
            1
        );
        let _ = rx.recv();
        producer.join().expect("producer joins after space frees");
    }

    #[test]
    fn summary_serializes_stage_stats_and_snapshots() {
        let mut summary = Summary::new(0);
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_MUX).mark(1, 2);
        trace.out_bytes = 10;
        summary.absorb(&trace);
        let metrics = Metrics::new("test", "test");
        metrics.set_srt_snapshot(&[7, 8, 9]);
        metrics.set_rtmp_tcp(&[11, 12]);
        let json = summary.to_json(5_000_000_000, &metrics);
        assert!(json.contains("\"type\":\"summary\""));
        assert!(json.contains(
            "\"mux\":{\"count\":1,\"min_ns\":1,\"mean_ns\":1,\"max_ns\":1"
        ));
        assert!(json.contains("\"frames\":1"));
        assert!(json.contains("\"srt\":{\"ms_rtt\":7,\"mbps_bandwidth\":8"));
        assert!(json.contains("\"rtmp_tcp\":{\"rtt_us\":11,\"rttvar_us\":12"));
    }

    #[test]
    fn summary_percentiles_are_nearest_rank_over_stage_spans() {
        let mut summary = Summary::new(0);
        for duration in [10u64, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
            trace.stage_mut(STAGE_MUX).mark(0, duration);
            summary.absorb(&trace);
        }
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(
            "\"mux\":{\"count\":10,\"min_ns\":10,\"mean_ns\":55,\"max_ns\":100,\"p50_ns\":50,\"p95_ns\":100,\"p99_ns\":100}"
        ));
    }

    #[test]
    fn summary_log_appends_each_line() {
        let dir = tempdir("summary-append");
        let mut log = SummaryLog::open_with_cap(&dir, 1_024).expect("open summary log");
        log.write_line("first\n").expect("first line");
        log.write_line("second\n").expect("second line");
        log.sync();
        let text = fs::read_to_string(dir.join("telemetry-summary.log")).expect("read log");
        assert_eq!(text, "first\nsecond\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn summary_log_rotates_at_the_size_cap() {
        let dir = tempdir("summary-rotate");
        let mut log = SummaryLog::open_with_cap(&dir, 10).expect("open summary log");
        log.write_line("first\n").expect("first line");
        log.write_line("second\n").expect("second line");
        log.sync();
        let current = fs::read_to_string(dir.join("telemetry-summary.log")).expect("current");
        assert_eq!(current, "second\n");
        let rotated: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("telemetry-summary-")
                            && name.ends_with(".log")
                            && name != "telemetry-summary.log"
                    })
            })
            .collect();
        assert_eq!(rotated.len(), 1, "one rotated summary file");
        assert_eq!(fs::read_to_string(&rotated[0]).expect("rotated"), "first\n");
        let _ = fs::remove_dir_all(dir);
    }
}
