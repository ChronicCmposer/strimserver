#[cfg(target_os = "macos")]
use std::ffi::c_char;
use std::marker::PhantomData;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::{ColorRange, PixelFormat, StreamerConfig, VideoConfig, VideoCodec};
use crate::reconnect::ReconnectState;
use crate::runtime::{
    AUDIO_QUEUE_CAPACITY, AudioEncoder, AudioFrame, BootstrapOutcome, Publisher, PushOutcome,
    RuntimeError, CredentialProvider, RuntimePipeline, RuntimeState, VIDEO_QUEUE_CAPACITY,
    VideoEncoder, VideoFrame,
};

const ENGINE_COMMAND_CAPACITY: usize = VIDEO_QUEUE_CAPACITY + AUDIO_QUEUE_CAPACITY;
const WORKER_IDLE_TIMEOUT_MS: u64 = 5;
const WORKER_STOP_TIMEOUT_MS: u64 = 200;

pub trait RuntimePlatform: 'static {
    type Video: VideoEncoder + Send + 'static;
    type Audio: AudioEncoder + Send + 'static;
    type Publisher: Publisher + Send + 'static;
    type Credentials: CredentialProvider + Send + 'static;
    fn create_pipeline(
        config: StreamerConfig,
        session_id: u64,
    ) -> Result<
        RuntimePipeline<Self::Video, Self::Audio, Self::Publisher, Self::Credentials>,
        String,
    >;
}

enum EngineCommand {
    Video(VideoFrame),
    Audio(AudioFrame),
    Shutdown,
}

#[derive(Default)]
struct EngineShared {
    error: Mutex<Option<String>>,
    running: AtomicBool,
    shutting_down: Arc<AtomicBool>,
    runtime_video_dropped: AtomicU64,
    runtime_audio_dropped: AtomicU64,
    channel_dropped: AtomicU64,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy)]
struct EngineInfo {
    width: u32,
    height: u32,
    format_code: i32,
    range_code: i32,
    colorspace_code: i32,
    sample_rate: u32,
    channels: u16,
}

#[repr(C)]
pub struct StrimserverEngine<F: RuntimePlatform> {
    pipeline: Arc<Mutex<Option<RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>>>>,
    rx: Mutex<Option<Receiver<EngineCommand>>>,
    tx: Mutex<Option<SyncSender<EngineCommand>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<EngineShared>,
    info: EngineInfo,
    marker: PhantomData<F>,
}

unsafe impl<F: RuntimePlatform> Send for StrimserverEngine<F> {}
unsafe impl<F: RuntimePlatform> Sync for StrimserverEngine<F> {}

impl<F: RuntimePlatform> StrimserverEngine<F> {
    pub fn create() -> Result<Self, String> {
        let config = load_config()?;
        Self::create_with_config(config)
    }

    pub fn create_with_config(config: StreamerConfig) -> Result<Self, String> {
        if config.video.codec != VideoCodec::Hevc {
            return Err("video.codec must be hevc for VideoToolbox HEVC encoding".to_owned());
        }
        let info = EngineInfo {
            width: config.video.width,
            height: config.video.height,
            format_code: format_code(config.video.pixel_format),
            range_code: range_code(config.video.color_range),
            colorspace_code: colorspace_code(&config.video),
            sample_rate: config.audio.sample_rate,
            channels: config.audio.channels,
        };
        let session_id = unix_ns();
        let shared = Arc::new(EngineShared::default());
        let mut pipeline = F::create_pipeline(config, session_id)?;
        pipeline.set_cancel_token(Arc::clone(&shared.shutting_down));
        let pipeline = Arc::new(Mutex::new(Some(pipeline)));
        Ok(Self {
            pipeline,
            rx: Mutex::new(None),
            tx: Mutex::new(None),
            worker: Mutex::new(None),
            shared,
            info,
            marker: PhantomData,
        })
    }

    pub fn start(&self) -> Result<(), String> {
        self.start_internal(false)
    }

    pub fn start_with_retry(&self) -> Result<(), String> {
        self.start_internal(true)
    }

    fn start_internal(&self, allow_bootstrap: bool) -> Result<(), String> {
        if self.shared.running.load(Ordering::SeqCst) {
            return Err(RuntimeError::AlreadyRunning.to_string());
        }
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    *guard = Some(handle);
                    return Err("previous runtime shutdown is still in progress".to_owned());
                }
            }
        }
        let pipeline = {
            let mut guard = self.pipeline.lock().map_err(|_| "engine pipeline lock failed".to_owned())?;
            guard.take().ok_or_else(|| "engine pipeline is unavailable".to_owned())?
        };
        let mut pipeline = pipeline;
        if !allow_bootstrap {
            if let Err(error) = pipeline.start() {
                let message = error.to_string();
                set_shared_error(&self.shared, message.clone());
                if let Ok(mut guard) = self.pipeline.lock() {
                    *guard = Some(pipeline);
                }
                return Err(message);
            }
        }
        let (tx, rx) = sync_channel(ENGINE_COMMAND_CAPACITY);
        {
            let mut tx_guard = self.tx.lock().map_err(|_| "engine command sender lock failed".to_owned())?;
            *tx_guard = Some(tx);
            let mut rx_guard = self.rx.lock().map_err(|_| "engine command receiver lock failed".to_owned())?;
            *rx_guard = Some(rx);
        }
        let rx = {
            let mut guard = self.rx.lock().map_err(|_| "engine command receiver lock failed".to_owned())?;
            guard.take().ok_or_else(|| "engine command receiver missing".to_owned())?
        };
        if let Ok(mut error) = self.shared.error.lock() {
            *error = None;
        }
        self.shared.channel_dropped.store(0, Ordering::SeqCst);
        self.shared.runtime_video_dropped.store(0, Ordering::SeqCst);
        self.shared.runtime_audio_dropped.store(0, Ordering::SeqCst);
        self.shared.shutting_down.store(false, Ordering::SeqCst);
        self.shared.running.store(true, Ordering::SeqCst);
        let shared = Arc::clone(&self.shared);
        let pipeline_slot = Arc::clone(&self.pipeline);
        let handle = match thread::Builder::new()
            .name("strimserver-obs-worker".to_owned())
            .spawn(move || run_worker::<F>(pipeline, rx, shared, pipeline_slot))
        {
            Ok(handle) => handle,
            Err(error) => {
                self.shared.running.store(false, Ordering::SeqCst);
                if let Ok(mut guard) = self.tx.lock() {
                    *guard = None;
                }
                return Err(format!("failed to spawn runtime worker: {error}"));
            }
        };
        let mut worker = self.worker.lock().map_err(|_| "engine worker lock failed".to_owned())?;
        *worker = Some(handle);
        Ok(())
    }

    pub fn stop(&self) {
        if self.shared.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.running.store(false, Ordering::SeqCst);
        if let Ok(tx_guard) = self.tx.lock() {
            if let Some(tx) = tx_guard.as_ref() {
                let _ = tx.try_send(EngineCommand::Shutdown);
            }
        }
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                let deadline = Instant::now() + Duration::from_millis(WORKER_STOP_TIMEOUT_MS);
                while !handle.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    *guard = Some(handle);
                }
            }
        }
        if let Ok(mut guard) = self.tx.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.pipeline.lock() {
            if let Some(pipeline) = guard.as_mut() {
                pipeline.stop();
            }
        }
    }

    fn enqueue(&self, command: EngineCommand) -> bool {
        if !self.shared.running.load(Ordering::SeqCst) {
            self.shared.channel_dropped.fetch_add(1, Ordering::SeqCst);
            return false;
        }
        let Ok(guard) = self.tx.lock() else {
            self.shared.channel_dropped.fetch_add(1, Ordering::SeqCst);
            return false;
        };
        let Some(tx) = guard.as_ref() else {
            self.shared.channel_dropped.fetch_add(1, Ordering::SeqCst);
            return false;
        };
        match tx.try_send(command) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.shared.channel_dropped.fetch_add(1, Ordering::SeqCst);
                false
            }
        }
    }

    pub fn push_video(&self, frame: VideoFrame) -> PushOutcome {
        if self.enqueue(EngineCommand::Video(frame)) {
            PushOutcome::Accepted
        } else {
            PushOutcome::Dropped
        }
    }

    pub fn push_audio(&self, frame: AudioFrame) -> PushOutcome {
        if self.enqueue(EngineCommand::Audio(frame)) {
            PushOutcome::Accepted
        } else {
            PushOutcome::Dropped
        }
    }

    pub fn dropped_frames(&self) -> u64 {
        let runtime = self
            .shared
            .runtime_video_dropped
            .load(Ordering::SeqCst)
            .saturating_add(self.shared.runtime_audio_dropped.load(Ordering::SeqCst));
        runtime
            .saturating_add(self.shared.channel_dropped.load(Ordering::SeqCst))
            .min(i32::MAX as u64)
    }

    pub fn last_error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|error| error.clone())
    }
}

fn run_worker<F: RuntimePlatform>(
    mut pipeline: RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>,
    rx: Receiver<EngineCommand>,
    shared: Arc<EngineShared>,
    pipeline_slot: Arc<Mutex<Option<RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>>>>,
) {
    let mut reconnect = ReconnectState::from_config(&pipeline.config().reconnect);
    let mut next_attempt = Instant::now();
    let bootstrap = |pipeline: &mut RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>,
                         reconnect: &mut ReconnectState,
                         next_attempt: &mut Instant| -> bool {
        if pipeline.state() == RuntimeState::Running {
            return true;
        }
        if Instant::now() < *next_attempt {
            return true;
        }
        let outcome = pipeline.bootstrap_attempt(reconnect);
        if shared.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        match outcome {
            BootstrapOutcome::Connected { .. } => {
                if let Ok(mut error) = shared.error.lock() {
                    *error = None;
                }
                update_stats::<F>(&shared, pipeline);
                true
            }
            BootstrapOutcome::Retry { delay, error } => {
                set_shared_error(&shared, error.to_string());
                *next_attempt = Instant::now() + delay;
                true
            }
            BootstrapOutcome::Exhausted(error) => {
                set_shared_error(&shared, error.to_string());
                false
            }
        }
    };
    loop {
        if shared.shutting_down.load(Ordering::SeqCst) {
            break;
        }
        if !bootstrap(&mut pipeline, &mut reconnect, &mut next_attempt) {
            break;
        }
        let wait = if pipeline.state() == RuntimeState::Running {
            Duration::from_millis(WORKER_IDLE_TIMEOUT_MS)
        } else {
            let remaining = next_attempt.saturating_duration_since(Instant::now());
            remaining
                .min(Duration::from_millis(WORKER_IDLE_TIMEOUT_MS))
                .max(Duration::from_millis(1))
        };
        match rx.recv_timeout(wait) {
            Ok(EngineCommand::Video(frame)) => {
                let _ = pipeline.push_video(frame);
                if let Err(error) = pump_pipeline::<F>(&mut pipeline, &shared) {
                    if matches!(error, RuntimeError::Publisher(_)) {
                        if let Some(delay) = pipeline.mark_disconnected(&mut reconnect) {
                            set_shared_error(&shared, error.to_string());
                            next_attempt = Instant::now() + delay;
                            update_stats::<F>(&shared, &pipeline);
                            continue;
                        }
                    }
                    set_shared_error(&shared, error.to_string());
                    break;
                }
            }
            Ok(EngineCommand::Audio(frame)) => {
                let _ = pipeline.push_audio(frame);
                if let Err(error) = pump_pipeline::<F>(&mut pipeline, &shared) {
                    if matches!(error, RuntimeError::Publisher(_)) {
                        if let Some(delay) = pipeline.mark_disconnected(&mut reconnect) {
                            set_shared_error(&shared, error.to_string());
                            next_attempt = Instant::now() + delay;
                            update_stats::<F>(&shared, &pipeline);
                            continue;
                        }
                    }
                    set_shared_error(&shared, error.to_string());
                    break;
                }
            }
            Ok(EngineCommand::Shutdown) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if pipeline.state() == RuntimeState::Faulted {
            if let Some(error) = pipeline.last_error() {
                set_shared_error(&shared, error.to_owned());
            }
            break;
        }
        update_stats::<F>(&shared, &pipeline);
    }
    pipeline.stop();
    update_stats::<F>(&shared, &pipeline);
    if let Ok(mut guard) = pipeline_slot.lock() {
        *guard = Some(pipeline);
    }
    shared.running.store(false, Ordering::SeqCst);
}

fn pump_pipeline<F: RuntimePlatform>(
    pipeline: &mut RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>,
    shared: &EngineShared,
) -> Result<(), RuntimeError> {
    let result = pipeline.pump();
    if let Err(error) = result {
        set_shared_error(shared, error.to_string());
        return Err(error);
    }
    update_stats::<F>(shared, pipeline);
    Ok(())
}

fn update_stats<F: RuntimePlatform>(
    shared: &EngineShared,
    pipeline: &RuntimePipeline<F::Video, F::Audio, F::Publisher, F::Credentials>,
) {
    let stats = pipeline.stats();
    shared
        .runtime_video_dropped
        .store(stats.video_dropped, Ordering::SeqCst);
    shared
        .runtime_audio_dropped
        .store(stats.audio_dropped, Ordering::SeqCst);
}

fn set_shared_error(shared: &EngineShared, message: String) {
    if let Ok(mut error) = shared.error.lock() {
        if error.is_none() {
            *error = Some(message);
        }
    }
}

fn load_config() -> Result<StreamerConfig, String> {
    let path = config_path().ok_or_else(|| {
        "cannot determine streamer.json path: set XDG_CONFIG_HOME or HOME".to_owned()
    })?;
    if !path.exists() {
        return Err(format!("streamer.json is missing: {}", path.display()));
    }
    StreamerConfig::from_file(&path).map_err(|error| error.to_string())
}

fn config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("strimserver").join("streamer.json"));
        }
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".config").join("strimserver").join("streamer.json"))
}

fn unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn format_code(format: PixelFormat) -> i32 {
    match format {
        PixelFormat::P010Le => 1,
        PixelFormat::Nv12 => 2,
    }
}

fn range_code(range: ColorRange) -> i32 {
    match range {
        ColorRange::Tv => 1,
        ColorRange::Full => 2,
    }
}

fn colorspace_code(video: &VideoConfig) -> i32 {
    match video.colorspace.to_ascii_lowercase().as_str() {
        "bt601" => 1,
        "bt709" => 2,
        "bt2020" | "bt2100" => {
            let trc = video.color_trc.to_ascii_lowercase();
            if trc.contains("hlg") {
                5
            } else {
                4
            }
        }
        _ => 2,
    }
}

#[cfg(target_os = "macos")]
fn write_error(error_buffer: *mut c_char, error_length: usize, message: &str) {
    write_c_string(error_buffer, error_length, message);
}

#[cfg(target_os = "macos")]
fn write_c_string(buffer: *mut c_char, length: usize, message: &str) {
    if buffer.is_null() || length == 0 {
        return;
    }
    let bytes = message.as_bytes();
    let copy_length = bytes.len().min(length.saturating_sub(1));
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buffer, copy_length);
        *buffer.add(copy_length) = 0;
    }
}

#[cfg(target_os = "macos")]
type AppleEngine = StrimserverEngine<crate::apple::ApplePlatform>;

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_create(
    error_buffer: *mut c_char,
    error_length: usize,
) -> *mut AppleEngine {
    match AppleEngine::create() {
        Ok(engine) => Box::into_raw(Box::new(engine)),
        Err(message) => {
            write_error(error_buffer, error_length, &message);
            ptr::null_mut()
        }
    }
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_start(
    engine: *mut AppleEngine,
    error_buffer: *mut c_char,
    error_length: usize,
) -> bool {
    if engine.is_null() {
        write_error(error_buffer, error_length, "engine pointer is null");
        return false;
    }
    let engine = unsafe { &*engine };
    match engine.start_with_retry() {
        Ok(()) => true,
        Err(message) => {
            write_error(error_buffer, error_length, &message);
            false
        }
    }
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_stop(engine: *mut AppleEngine) {
    if engine.is_null() {
        return;
    }
    let engine = unsafe { &*engine };
    engine.stop();
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_destroy(engine: *mut AppleEngine) {
    if engine.is_null() {
        return;
    }
    let engine = unsafe { Box::from_raw(engine) };
    engine.stop();
    if let Ok(mut guard) = engine.pipeline.lock() {
        if let Some(pipeline) = guard.take() {
            let mut pipeline = pipeline;
            pipeline.shutdown_components();
        }
    }
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_video_format(
    engine: *mut AppleEngine,
    format_code_out: *mut i32,
    width_out: *mut u32,
    height_out: *mut u32,
    range_code_out: *mut i32,
    colorspace_code_out: *mut i32,
) -> bool {
    if engine.is_null() {
        return false;
    }
    let engine = unsafe { &*engine };
    if !format_code_out.is_null() {
        unsafe { *format_code_out = engine.info.format_code };
    }
    if !width_out.is_null() {
        unsafe { *width_out = engine.info.width };
    }
    if !height_out.is_null() {
        unsafe { *height_out = engine.info.height };
    }
    if !range_code_out.is_null() {
        unsafe { *range_code_out = engine.info.range_code };
    }
    if !colorspace_code_out.is_null() {
        unsafe { *colorspace_code_out = engine.info.colorspace_code };
    }
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_audio_format(
    engine: *mut AppleEngine,
    sample_rate_out: *mut u32,
    channels_out: *mut u32,
) -> bool {
    if engine.is_null() {
        return false;
    }
    let engine = unsafe { &*engine };
    if !sample_rate_out.is_null() {
        unsafe { *sample_rate_out = engine.info.sample_rate };
    }
    if !channels_out.is_null() {
        unsafe { *channels_out = u32::from(engine.info.channels) };
    }
    true
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_push_video(
    engine: *mut AppleEngine,
    plane0: *const u8,
    linesize0: u32,
    plane1: *const u8,
    linesize1: u32,
    timestamp_ns: u64,
) -> i32 {
    if engine.is_null() || plane0.is_null() || plane1.is_null() {
        return 0;
    }
    let engine = unsafe { &*engine };
    let info = engine.info;
    let Some(height0) = plane_height(info.height, 0) else {
        return 0;
    };
    let Some(height1) = plane_height(info.height, 1) else {
        return 0;
    };
    let Some(length0) = (linesize0 as usize).checked_mul(height0 as usize) else {
        return 0;
    };
    let Some(length1) = (linesize1 as usize).checked_mul(height1 as usize) else {
        return 0;
    };
    if linesize0 == 0 || linesize1 == 0 {
        return 0;
    }
    let plane0_data = unsafe { std::slice::from_raw_parts(plane0, length0) }.to_vec();
    let plane1_data = unsafe { std::slice::from_raw_parts(plane1, length1) }.to_vec();
    let frame = VideoFrame {
        width: info.width,
        height: info.height,
        format: format_from_code(info.format_code),
        color_range: range_from_code(info.range_code),
        timestamp_ns,
        unix_ns: unix_ns(),
        linesize: vec![linesize0, linesize1],
        planes: vec![plane0_data, plane1_data],
    };
    match engine.push_video(frame) {
        PushOutcome::Accepted => 1,
        PushOutcome::Dropped => 0,
    }
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_push_audio(
    engine: *mut AppleEngine,
    samples: *const f32,
    sample_count: usize,
    frames: u32,
    timestamp_ns: u64,
) -> i32 {
    if engine.is_null() || samples.is_null() {
        return 0;
    }
    let engine = unsafe { &*engine };
    let channels = usize::from(engine.info.channels);
    let expected = (frames as usize).checked_mul(channels);
    if expected != Some(sample_count) {
        return 0;
    }
    let interleaved = unsafe { std::slice::from_raw_parts(samples, sample_count) }.to_vec();
    let frame = AudioFrame {
        sample_rate: engine.info.sample_rate,
        channels: engine.info.channels,
        frames,
        timestamp_ns,
        interleaved,
    };
    match engine.push_audio(frame) {
        PushOutcome::Accepted => 1,
        PushOutcome::Dropped => 0,
    }
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_dropped_frames(engine: *mut AppleEngine) -> i32 {
    if engine.is_null() {
        return 0;
    }
    let engine = unsafe { &*engine };
    engine.dropped_frames().min(i32::MAX as u64) as i32
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn strimserver_engine_error(
    engine: *mut AppleEngine,
    error_buffer: *mut c_char,
    error_length: usize,
) -> bool {
    if engine.is_null() {
        return false;
    }
    let engine = unsafe { &*engine };
    match engine.last_error() {
        Some(message) => {
            write_error(error_buffer, error_length, &message);
            true
        }
        None => false,
    }
}

#[cfg(target_os = "macos")]
fn plane_height(height: u32, plane: usize) -> Option<u32> {
    match plane {
        0 => Some(height),
        1 => Some(height.div_ceil(2)),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn format_from_code(code: i32) -> PixelFormat {
    if code == 2 {
        PixelFormat::Nv12
    } else {
        PixelFormat::P010Le
    }
}

#[cfg(target_os = "macos")]
fn range_from_code(code: i32) -> ColorRange {
    if code == 2 {
        ColorRange::Full
    } else {
        ColorRange::Tv
    }
}
