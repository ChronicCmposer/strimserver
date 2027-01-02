use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::config::{ColorRange, PixelFormat, StreamerConfig, VideoCodec};
use crate::credentials::{CredentialError, CredentialResponse, SrtDescriptor};
use crate::muxer::{TsMuxer, TsMuxerConfig};
use crate::reconnect::ReconnectState;
use crate::sei::{HevcSeiWriter, ObsSei, parse_uuid};

pub const VIDEO_QUEUE_CAPACITY: usize = 8;
pub const AUDIO_QUEUE_CAPACITY: usize = 32;
const MAX_INFLIGHT_VIDEO_FRAMES: usize = 8;
pub const TIMESTAMP_CLOCK_HZ: u64 = 90_000;
const NANOS_PER_SECOND: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Accepted,
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RuntimeStats {
    pub video_received: u64,
    pub video_encoded: u64,
    pub video_dropped: u64,
    pub audio_received: u64,
    pub audio_encoded: u64,
    pub audio_dropped: u64,
    pub audio_packets: u64,
    pub messages_sent: u64,
    pub bytes_sent: u64,
    pub credential_requests: u64,
}

impl RuntimeStats {
    pub fn dropped_frames(&self) -> u64 {
        self.video_dropped.saturating_add(self.audio_dropped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    InvalidConfig(String),
    Credentials(String),
    Publisher(String),
    VideoEncoder(String),
    AudioEncoder(String),
    Mux(String),
    AlreadyRunning,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(message) => write!(f, "invalid configuration: {message}"),
            Self::Credentials(message) => write!(f, "credential provider failed: {message}"),
            Self::Publisher(message) => write!(f, "publisher failed: {message}"),
            Self::VideoEncoder(message) => write!(f, "video encoder failed: {message}"),
            Self::AudioEncoder(message) => write!(f, "audio encoder failed: {message}"),
            Self::Mux(message) => write!(f, "muxer failed: {message}"),
            Self::AlreadyRunning => f.write_str("runtime is already running"),
        }
    }
}

impl std::error::Error for RuntimeError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color_range: ColorRange,
    pub timestamp_ns: u64,
    pub unix_ns: u64,
    pub linesize: Vec<u32>,
    pub planes: Vec<Vec<u8>>,
}

impl VideoFrame {
    pub fn plane_height(&self, plane_index: usize) -> Option<u32> {
        match (self.format, plane_index) {
            (_, 0) => Some(self.height),
            (PixelFormat::P010Le | PixelFormat::Nv12, 1) => Some(self.height.div_ceil(2)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u32,
    pub timestamp_ns: u64,
    pub interleaved: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedVideo {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub pts_ns: u64,
    pub dts_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedAudio {
    pub data: Vec<u8>,
    pub pts_ns: u64,
}

struct PendingVideo {
    timestamp_ns: u64,
    unix_ns: u64,
    frame_id: u64,
}

pub trait VideoEncoder {
    fn send_frame(&mut self, frame: &VideoFrame, force_idr: bool) -> Result<(), String>;
    fn receive_frame(&mut self) -> Result<Option<EncodedVideo>, String>;
    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn reset(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn close(&mut self) {}
}

pub trait AudioEncoder {
    fn encode(&mut self, frame: &AudioFrame) -> Result<Vec<EncodedAudio>, String>;
    fn reset(&mut self) {}
    fn close(&mut self) {}
}

pub trait Publisher {
    fn connect(&mut self, descriptor: &SrtDescriptor) -> Result<(), String>;
    fn send(&mut self, message: &[u8]) -> Result<(), String>;
    fn close(&mut self);
    fn set_cancel_token(&mut self, _cancel: Arc<AtomicBool>) {}
}

pub trait CredentialProvider {
    fn fetch(&mut self) -> Result<CredentialResponse, CredentialError>;
    fn set_cancel_token(&mut self, _cancel: Arc<AtomicBool>) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootstrapOutcome {
    Connected { needs_keyframe: bool },
    Retry { delay: Duration, error: RuntimeError },
    Exhausted(RuntimeError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    Stopped,
    Running,
    Faulted,
}

pub struct RuntimePipeline<V: VideoEncoder, A: AudioEncoder, P: Publisher, C: CredentialProvider> {
    config: StreamerConfig,
    session_id: u64,
    sei: HevcSeiWriter,
    muxer: TsMuxer,
    video_encoder: V,
    audio_encoder: A,
    publisher: P,
    credentials: C,
    state: RuntimeState,
    last_error: Option<String>,
    stats: RuntimeStats,
    video_queue: VecDeque<VideoFrame>,
    audio_queue: VecDeque<AudioFrame>,
    origin_ns: Option<u64>,
    tables_sent: bool,
    force_keyframe: bool,
    next_frame_id: u64,
    pending_video: VecDeque<PendingVideo>,
}

impl<V, A, P, C> RuntimePipeline<V, A, P, C>
where
    V: VideoEncoder,
    A: AudioEncoder,
    P: Publisher,
    C: CredentialProvider,
{
    pub fn new(
        config: StreamerConfig,
        session_id: u64,
        video_encoder: V,
        audio_encoder: A,
        publisher: P,
        credentials: C,
    ) -> Result<Self, RuntimeError> {
        config
            .validate()
            .map_err(|error| RuntimeError::InvalidConfig(error.to_string()))?;
        if config.video.codec != VideoCodec::Hevc {
            return Err(RuntimeError::InvalidConfig(
                "video.codec must be hevc for VideoToolbox HEVC encoding".to_owned(),
            ));
        }
        let uuid = parse_uuid(&config.sei.uuid).ok_or_else(|| {
            RuntimeError::InvalidConfig("sei.uuid must be a 16-byte UUID".to_owned())
        })?;
        let muxer_config = TsMuxerConfig::from_config(&config.mux, config.video.codec);
        Ok(Self {
            sei: HevcSeiWriter::new(uuid, config.sei.flags),
            muxer: TsMuxer::new(muxer_config),
            config,
            session_id,
            video_encoder,
            audio_encoder,
            publisher,
            credentials,
            state: RuntimeState::Stopped,
            last_error: None,
            stats: RuntimeStats::default(),
            video_queue: VecDeque::with_capacity(VIDEO_QUEUE_CAPACITY),
            audio_queue: VecDeque::with_capacity(AUDIO_QUEUE_CAPACITY),
            origin_ns: None,
            tables_sent: false,
            force_keyframe: false,
            next_frame_id: 0,
            pending_video: VecDeque::with_capacity(MAX_INFLIGHT_VIDEO_FRAMES),
        })
    }

    pub fn state(&self) -> RuntimeState {
        self.state
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn stats(&self) -> &RuntimeStats {
        &self.stats
    }

    pub fn config(&self) -> &StreamerConfig {
        &self.config
    }

    pub fn set_cancel_token(&mut self, cancel: Arc<AtomicBool>) {
        self.publisher.set_cancel_token(Arc::clone(&cancel));
        self.credentials.set_cancel_token(cancel);
    }

    pub fn publisher(&self) -> &P {
        &self.publisher
    }

    pub fn publisher_mut(&mut self) -> &mut P {
        &mut self.publisher
    }

    pub fn video_encoder(&self) -> &V {
        &self.video_encoder
    }

    pub fn audio_encoder(&self) -> &A {
        &self.audio_encoder
    }

    pub fn video_queue_len(&self) -> usize {
        self.video_queue.len()
    }

    pub fn audio_queue_len(&self) -> usize {
        self.audio_queue.len()
    }

    pub fn force_keyframe(&mut self) {
        if self.state == RuntimeState::Running {
            self.force_keyframe = true;
        }
    }

    pub fn start(&mut self) -> Result<(), RuntimeError> {
        if self.state == RuntimeState::Running {
            return Err(RuntimeError::AlreadyRunning);
        }
        self.reset_session()?;
        self.stats.credential_requests = self.stats.credential_requests.saturating_add(1);
        let response = match self.credentials.fetch() {
            Ok(response) => response,
            Err(error) => {
                let error = RuntimeError::Credentials(error.to_string());
                self.last_error = Some(error.to_string());
                self.state = RuntimeState::Stopped;
                return Err(error);
            }
        };
        if let Err(error) = response.validate() {
            let error = RuntimeError::Credentials(error.to_string());
            self.last_error = Some(error.to_string());
            self.state = RuntimeState::Stopped;
            return Err(error);
        }
        if let Err(message) = self.publisher.connect(&response.srt) {
            self.publisher.close();
            let error = RuntimeError::Publisher(message);
            self.last_error = Some(error.to_string());
            self.state = RuntimeState::Stopped;
            return Err(error);
        }
        self.state = RuntimeState::Running;
        Ok(())
    }

    pub fn bootstrap_attempt(&mut self, reconnect: &mut ReconnectState) -> BootstrapOutcome {
        match self.start() {
            Ok(()) => {
                let needs_keyframe = reconnect.on_connected();
                if needs_keyframe {
                    self.force_keyframe = true;
                }
                BootstrapOutcome::Connected { needs_keyframe }
            }
            Err(error) => match reconnect.on_disconnect() {
                Some(delay) => BootstrapOutcome::Retry { delay, error },
                None => BootstrapOutcome::Exhausted(error),
            },
        }
    }

    pub fn mark_disconnected(&mut self, reconnect: &mut ReconnectState) -> Option<Duration> {
        self.stop();
        reconnect.on_disconnect()
    }

    pub fn stop(&mut self) {
        self.publisher.close();
        self.video_queue.clear();
        self.audio_queue.clear();
        self.pending_video.clear();
        self.force_keyframe = false;
        self.origin_ns = None;
        self.tables_sent = false;
        self.audio_encoder.reset();
        self.state = RuntimeState::Stopped;
    }

    pub fn push_video(&mut self, frame: VideoFrame) -> PushOutcome {
        self.stats.video_received = self.stats.video_received.saturating_add(1);
        if self.state != RuntimeState::Running {
            self.stats.video_dropped = self.stats.video_dropped.saturating_add(1);
            return PushOutcome::Dropped;
        }
        if self.video_queue.len() >= VIDEO_QUEUE_CAPACITY {
            self.stats.video_dropped = self.stats.video_dropped.saturating_add(1);
            return PushOutcome::Dropped;
        }
        self.video_queue.push_back(frame);
        PushOutcome::Accepted
    }

    pub fn push_audio(&mut self, frame: AudioFrame) -> PushOutcome {
        self.stats.audio_received = self.stats.audio_received.saturating_add(1);
        if self.state != RuntimeState::Running {
            self.stats.audio_dropped = self.stats.audio_dropped.saturating_add(1);
            return PushOutcome::Dropped;
        }
        if self.audio_queue.len() >= AUDIO_QUEUE_CAPACITY {
            self.stats.audio_dropped = self.stats.audio_dropped.saturating_add(1);
            return PushOutcome::Dropped;
        }
        self.audio_queue.push_back(frame);
        PushOutcome::Accepted
    }

    pub fn pump(&mut self) -> Result<(), RuntimeError> {
        if self.state != RuntimeState::Running {
            return Ok(());
        }
        loop {
            self.drain_video_outputs()?;
            let pending_full = self.pending_video.len() >= MAX_INFLIGHT_VIDEO_FRAMES;
            if self.origin_ns.is_none() {
                if pending_full {
                    break;
                }
                let Some(frame) = self.video_queue.pop_front() else {
                    break;
                };
                self.process_video(frame)?;
                continue;
            }
            let take_audio = match (self.video_queue.front(), self.audio_queue.front()) {
                (Some(video), Some(audio)) => {
                    self.stats.video_encoded > 0 && audio.timestamp_ns <= video.timestamp_ns
                }
                (None, Some(_)) => self.stats.video_encoded > 0,
                (Some(_), None) => false,
                (None, None) => break,
            };
            if take_audio {
                let frame = self.audio_queue.pop_front().expect("audio front exists");
                self.process_audio(frame)?;
            } else if pending_full || self.video_queue.front().is_none() {
                break;
            } else {
                let frame = self.video_queue.pop_front().expect("video front exists");
                self.process_video(frame)?;
            }
        }
        Ok(())
    }

    fn reset_session(&mut self) -> Result<(), RuntimeError> {
        self.last_error = None;
        self.stats = RuntimeStats::default();
        self.video_queue.clear();
        self.audio_queue.clear();
        self.pending_video.clear();
        self.origin_ns = None;
        self.tables_sent = false;
        self.force_keyframe = false;
        self.next_frame_id = 0;
        if let Err(message) = self.video_encoder.reset() {
            let error = RuntimeError::VideoEncoder(message);
            self.last_error = Some(error.to_string());
            self.state = RuntimeState::Stopped;
            return Err(error);
        }
        self.audio_encoder.reset();
        let muxer_config = TsMuxerConfig::from_config(&self.config.mux, self.config.video.codec);
        self.muxer = TsMuxer::new(muxer_config);
        Ok(())
    }

    fn fault<T>(&mut self, error: RuntimeError) -> Result<T, RuntimeError> {
        self.last_error = Some(error.to_string());
        self.publisher.close();
        self.video_queue.clear();
        self.audio_queue.clear();
        self.pending_video.clear();
        self.force_keyframe = false;
        self.state = RuntimeState::Faulted;
        Err(error)
    }

    fn process_video(&mut self, frame: VideoFrame) -> Result<(), RuntimeError> {
        if frame.width != self.config.video.width || frame.height != self.config.video.height {
            return self.fault(RuntimeError::VideoEncoder(format!(
                "frame size {}x{} does not match configured {}x{}",
                frame.width, frame.height, self.config.video.width, self.config.video.height
            )));
        }
        if frame.format != self.config.video.pixel_format {
            return self.fault(RuntimeError::VideoEncoder(format!(
                "frame format {:?} does not match configured {:?}",
                frame.format, self.config.video.pixel_format
            )));
        }
        let expected_planes = 2usize;
        if frame.planes.len() != expected_planes || frame.linesize.len() != expected_planes {
            return self.fault(RuntimeError::VideoEncoder(format!(
                "frame has {} planes, expected {expected_planes}",
                frame.planes.len()
            )));
        }
        for (index, plane) in frame.planes.iter().enumerate() {
            let Some(height) = frame.plane_height(index) else {
                return self.fault(RuntimeError::VideoEncoder("unsupported plane shape".to_owned()));
            };
            let required = usize::try_from(frame.linesize[index])
                .ok()
                .and_then(|stride| stride.checked_mul(height as usize))
                .unwrap_or(usize::MAX);
            if plane.len() < required {
                return self.fault(RuntimeError::VideoEncoder(format!(
                    "plane {index} is {} bytes, expected at least {required}",
                    plane.len()
                )));
            }
        }
        self.origin_ns.get_or_insert(frame.timestamp_ns);
        let force_idr = std::mem::take(&mut self.force_keyframe);
        let pending = PendingVideo {
            timestamp_ns: frame.timestamp_ns,
            unix_ns: frame.unix_ns,
            frame_id: self.next_frame_id,
        };
        if let Err(message) = self.video_encoder.send_frame(&frame, force_idr) {
            return self.fault(RuntimeError::VideoEncoder(message));
        }
        self.pending_video.push_back(pending);
        self.next_frame_id = self.next_frame_id.saturating_add(1);
        self.drain_video_outputs()
    }

    fn drain_video_outputs(&mut self) -> Result<(), RuntimeError> {
        loop {
            let encoded = match self.video_encoder.receive_frame() {
                Ok(Some(encoded)) => encoded,
                Ok(None) => return Ok(()),
                Err(message) => return self.fault(RuntimeError::VideoEncoder(message)),
            };
            let Some(pending) = self.pending_video.pop_front() else {
                return self.fault(RuntimeError::VideoEncoder(
                    "encoder returned an access unit without an input frame".to_owned(),
                ));
            };
            self.emit_video(pending, encoded)?;
        }
    }

    fn emit_video(&mut self, pending: PendingVideo, encoded: EncodedVideo) -> Result<(), RuntimeError> {
        let origin = self.origin_ns.unwrap_or(pending.timestamp_ns);
        if encoded.data.is_empty() {
            return self.fault(RuntimeError::VideoEncoder(
                "encoder returned an empty access unit".to_owned(),
            ));
        }
        let relative_pts = encoded.pts_ns.saturating_sub(origin);
        let relative_dts = encoded.dts_ns.saturating_sub(origin);
        let pts_90k = ns_to_ticks(relative_pts);
        let dts_90k = ns_to_ticks(relative_dts);
        if dts_90k > pts_90k {
            return self.fault(RuntimeError::VideoEncoder(format!(
                "decoding timestamp {dts_90k} exceeds presentation timestamp {pts_90k}"
            )));
        }
        let obs = ObsSei {
            session_id: self.session_id,
            frame_id: pending.frame_id,
            timeline_ns: pending.timestamp_ns,
            unix_ns: pending.unix_ns,
        };
        let sei = self.sei.encode_prefix_sei_annex_b(&obs);
        let mut payload = Vec::with_capacity(sei.len() + encoded.data.len());
        payload.extend_from_slice(&sei);
        payload.extend_from_slice(&encoded.data);
        if !self.tables_sent {
            let mut tables = Vec::new();
            self.muxer.write_tables(&mut tables);
            self.send_message(&tables)?;
            self.tables_sent = true;
        }
        let mut out = Vec::new();
        self.muxer.write_video(&mut out, pts_90k, dts_90k, encoded.keyframe, &payload);
        self.send_message(&out)?;
        self.stats.video_encoded = self.stats.video_encoded.saturating_add(1);
        Ok(())
    }

    fn process_audio(&mut self, frame: AudioFrame) -> Result<(), RuntimeError> {
        let Some(origin) = self.origin_ns else {
            self.stats.audio_dropped = self.stats.audio_dropped.saturating_add(1);
            return Ok(());
        };
        if frame.sample_rate != self.config.audio.sample_rate {
            return self.fault(RuntimeError::AudioEncoder(format!(
                "audio sample rate {} does not match configured {}",
                frame.sample_rate, self.config.audio.sample_rate
            )));
        }
        if frame.channels != self.config.audio.channels {
            return self.fault(RuntimeError::AudioEncoder(format!(
                "audio channels {} does not match configured {}",
                frame.channels, self.config.audio.channels
            )));
        }
        let expected_samples = usize::try_from(frame.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(frame.channels)))
            .unwrap_or(usize::MAX);
        if frame.interleaved.len() != expected_samples {
            return self.fault(RuntimeError::AudioEncoder(format!(
                "audio frame has {} samples, expected {expected_samples}",
                frame.interleaved.len()
            )));
        }
        if frame.timestamp_ns < origin {
            self.stats.audio_dropped = self.stats.audio_dropped.saturating_add(1);
            return Ok(());
        }
        let packets = match self.audio_encoder.encode(&frame) {
            Ok(packets) => packets,
            Err(message) => return self.fault(RuntimeError::AudioEncoder(message)),
        };
        self.stats.audio_encoded = self.stats.audio_encoded.saturating_add(1);
        for packet in packets {
            if packet.data.is_empty() {
                return self.fault(RuntimeError::AudioEncoder(
                    "encoder returned an empty audio packet".to_owned(),
                ));
            }
            if !self.tables_sent {
                let mut tables = Vec::new();
                self.muxer.write_tables(&mut tables);
                self.send_message(&tables)?;
                self.tables_sent = true;
            }
            let pts_90k = ns_to_ticks(packet.pts_ns.saturating_sub(origin));
            let mut out = Vec::new();
            if let Err(error) = self.muxer.write_audio(&mut out, pts_90k, &packet.data) {
                return self.fault(RuntimeError::Mux(error.to_string()));
            }
            self.send_message(&out)?;
            self.stats.audio_packets = self.stats.audio_packets.saturating_add(1);
        }
        Ok(())
    }

    fn send_message(&mut self, message: &[u8]) -> Result<(), RuntimeError> {
        if let Err(message) = self.publisher.send(message) {
            return self.fault(RuntimeError::Publisher(message));
        }
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        self.stats.bytes_sent = self
            .stats
            .bytes_sent
            .saturating_add(u64::try_from(message.len()).unwrap_or(u64::MAX));
        Ok(())
    }

    pub fn shutdown_components(&mut self) {
        self.stop();
        self.video_encoder.close();
        self.audio_encoder.close();
    }
}

impl<V: VideoEncoder, A: AudioEncoder, P: Publisher, C: CredentialProvider> Drop for RuntimePipeline<V, A, P, C> {
    fn drop(&mut self) {
        self.publisher.close();
        self.video_encoder.close();
        self.audio_encoder.close();
    }
}

pub fn ns_to_ticks(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(TIMESTAMP_CLOCK_HZ) / u128::from(NANOS_PER_SECOND)) as u64
}
