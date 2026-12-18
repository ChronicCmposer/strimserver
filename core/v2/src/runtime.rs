use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, RecvError, RecvTimeoutError, Sender, TryRecvError};

use strimserver_v2::config::Config;
use strimserver_v2::ffi::av::{
    AVERROR_EAGAIN, AVERROR_EOF, AVRational, AV_CODEC_FLAG_GLOBAL_HEADER,
    AV_EF_IGNORE_ERR, AV_PICTURE_TYPE_I, AV_PIX_FMT_CUDA, AV_PIX_FMT_NV12, AV_PIX_FMT_P010LE,
    AV_PIX_FMT_P210LE, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUV422P10LE,
    AV_SAMPLE_FMT_S16,
};
use strimserver_v2::ffi::av::demuxer::sample_format_name;
use strimserver_v2::ffi::srt::SrtListener;
use strimserver_v2::media::av::{
    AvError, Decoder, EncodedPacket, Encoder, FilterGraph, Frame, HwDevice, HwFramesContext,
    InputDemuxer, Packet, RtmpMuxer, SourceId, StreamKind, VideoSourceParams,
};
use strimserver_v2::media::decode::{
    decode_packet_timed, packet_media_time_us, AudioLivenessTracker, DecodeAction,
    DecodeErrorTracker, DecodeTiming, DecoderConfig, Liveness, SOFTWARE_DECODER_NAME,
};
use strimserver_v2::media::demux::{DemuxedPacket, PacketKind, PacketTiming};
use strimserver_v2::media::dts_gen::resolve_reorder_delay;
use strimserver_v2::media::encode_video::{
    NvencMultipass, NvencPreset, NvencTune, VideoEncoderConfig,
};
use strimserver_v2::media::filter::{audio_filter_chain, rescale, video_filter_chain};
use strimserver_v2::media::gpu_timing_queue::GpuTimingQueue;
use strimserver_v2::media::ingest_srt::ListenerConfig;
use strimserver_v2::media::session_source::{
    run_srt_listener_with_paths, HandoffGuard, LiveSession, LiveSessionSource, SessionSource,
};
use strimserver_v2::media::mux_rtmp::{
    IngestUrl, MuxConfig, RtmpSession, WriteDeadline,
};
use strimserver_v2::media::pacing::PaceResult;
use strimserver_v2::media::rebase::{AudioPacketClock, OutputRebaser, OUTPUT_TIME_BASE};
use strimserver_v2::media::silence::{
    AudioPresence, SilenceGenerator, AAC_FRAME_SAMPLES, MAX_SILENCE_FRAMES_PER_OBSERVATION,
};
use strimserver_v2::telemetry::{
    self as trace, FrameTrace, PendingTrace,
    MEDIA_AUDIO, MEDIA_VIDEO, SOURCE_LIVE, SOURCE_OFFLINE,
    STAGE_DECODE, STAGE_DEMUX, STAGE_ENCODE, STAGE_FILTER, STAGE_MUX, STAGE_RTMP, STAGE_SRT,
    DROP_BOUNDARY, DROP_DECODE_ERROR, DROP_FILTER_ERROR,
};
use strimserver_v2::media::timer_clock::{
    AnchorPolicy, MediaTimerClock, TimerProgramSnapshot, TIMER_TICKS_PER_SECOND,
};
use strimserver_v2::media::source::{
    audio_source_args, channel_layout, open_offline_demux, select_streams, video_source_args,
    video_source_params, ActiveRead, ActiveSource, Pacer, SourceFactory,
    DEFAULT_DEMUX_TIMEOUT,
};
use strimserver_v2::media::video_ledger::{
    DropReason, LedgerDecision, VideoPacketLedger,
};
use strimserver_v2::supervisor::lifecycle::{
    BoundedJoin, DrainCoordinator, DrainHooks, DrainOutcome, DrainReport, JoinStage,
    Supervisor, SupervisorAction,
};
use strimserver_v2::supervisor::task::{
    ActualEgress, ActualState, DesiredCommand, FatalError, RestartClass, RestartableError,
    ShutdownToken, StopCause, TaskCtx, TaskError, TaskEvent, TaskEventKind, TaskSpec,
};
use strimserver_v2::supervisor::SupervisorEvent;

const VIDEO_FPS: i32 = 60;
const MAX_TAIL_PACKETS: usize = 64;
const MAX_PENDING_ENCODE_TRACES: usize = 32;
const AUDIO_TAIL_FRAME_SAMPLES: i64 = 1_024;
const MAX_AUDIO_STALL_RECOVERIES: u32 = 2;
const MEDIA_TASK_NAME: &str = "media";
const SUPERVISOR_SLICE: Duration = Duration::from_millis(25);
const SRT_HANDOFF_TIMEOUT: Duration = Duration::from_secs(2);
const VIDEO_ENCODER_TIME_BASE: AVRational = AVRational { num: 1, den: VIDEO_FPS };
const AUDIO_ENCODER_TIME_BASE: AVRational = AVRational {
    num: 1,
    den: 48_000,
};
const OUTPUT_90K: AVRational = AVRational {
    num: 1,
    den: OUTPUT_TIME_BASE as i32,
};

const SOFTWARE_BUILD: bool = cfg!(feature = "software");

#[derive(Clone, Copy)]
struct BuildProfile {
    software: bool,
}

impl BuildProfile {
    const SOFTWARE: Self = Self { software: true };
    const PRODUCTION: Self = Self { software: false };

    const fn current() -> Self {
        if SOFTWARE_BUILD {
            Self::SOFTWARE
        } else {
            Self::PRODUCTION
        }
    }

    fn is_software(self) -> bool {
        self.software
    }

    fn video_encoder_name(self) -> &'static str {
        if self.software {
            "mpeg4"
        } else {
            "h264_nvenc"
        }
    }

    fn video_decoder_name(self) -> &'static str {
        if self.software {
            SOFTWARE_DECODER_NAME
        } else {
            "hevc_cuvid"
        }
    }

    fn decoder_config(self) -> DecoderConfig {
        if self.software {
            DecoderConfig::software()
        } else {
            DecoderConfig::production()
        }
    }

    fn video_chain(self, scaled_height: u32) -> Result<String, String> {
        video_filter_chain(scaled_height, self.software)
            .map_err(|error| format!("video filter chain: {error}"))
    }

    fn source_pixel_format(self, native: i32) -> i32 {
        if self.software {
            native
        } else {
            AV_PIX_FMT_CUDA
        }
    }

    fn encoder_pixel_format(self) -> i32 {
        if self.software {
            AV_PIX_FMT_YUV420P
        } else {
            AV_PIX_FMT_CUDA
        }
    }

    fn open_hw(self) -> Result<Option<HwDevice>, String> {
        if self.software {
            return Ok(None);
        }
        HwDevice::cuda(None)
            .map(Some)
            .map_err(|error| operation_error("GPU init", error))
    }

    fn configure_video_encoder(
        self,
        encoder: &mut Encoder,
        config: &VideoEncoderConfig,
    ) -> Result<(), String> {
        if self.software {
            return encoder
                .set_global_header()
                .map_err(|error| operation_error("video encoder flags", error));
        }
        apply_nvenc_options(encoder, config)
            .map_err(|error| operation_error("NVENC options", error))?;
        apply_video_codec_flags(encoder, config)
            .map_err(|error| operation_error("video encoder flags", error))
    }
}

#[cfg(test)]
pub(crate) fn software_build() -> bool {
    BuildProfile::current().is_software()
}

#[cfg(test)]
pub(crate) fn selected_video_encoder() -> &'static str {
    BuildProfile::current().video_encoder_name()
}

#[cfg(test)]
pub(crate) fn selected_decoder() -> &'static str {
    BuildProfile::current().video_decoder_name()
}

struct RuntimeConfig {
    ingest_url: IngestUrl,
    offline_file: String,
    scaled_height: u32,
    video_encoder: VideoEncoderConfig,
    audio_bitrate: i64,
    mux_config: MuxConfig,
}

impl RuntimeConfig {
    fn from_config(config: &Config) -> Result<Self, String> {
        let video_encoder = VideoEncoderConfig::new(
            config.egress_video_bitrate,
            config.egress_video_maxrate,
            config.egress_video_minrate,
            config.egress_video_bufsize,
            NvencPreset::parse(&config.egress_nvenc_preset)
                .map_err(|error| error.to_string())?,
            NvencTune::parse(&config.egress_nvenc_tune)
                .map_err(|error| error.to_string())?,
            config.egress_nvenc_gop,
            u32::from(config.egress_nvenc_bframes),
            NvencMultipass::parse(&config.egress_nvenc_multipass)
                .map_err(|error| error.to_string())?,
            config.egress_nvenc_spatial_aq,
            u32::from(config.egress_nvenc_aq_strength),
            config.egress_nvenc_temporal_aq,
        )
        .map_err(|error| error.to_string())?;
        let mut mux_config = MuxConfig::default();
        mux_config.write_stall = Duration::from_millis(config.rtmp_write_stall_ms);
        Ok(Self {
            ingest_url: IngestUrl::new(
                config.twitch_ingest_server.clone(),
                config.twitch_stream_key.expose().to_owned(),
                if config.bandwidth_test {
                    strimserver_v2::media::mux_rtmp::BandwidthTest::Enabled
                } else {
                    strimserver_v2::media::mux_rtmp::BandwidthTest::Disabled
                },
            ),
            offline_file: config.offline_file.to_string_lossy().into_owned(),
            scaled_height: config.scaled_video_height_pixels.max(2),
            video_encoder,
            audio_bitrate: config.egress_audio_bitrate as i64,
            mux_config,
        })
    }
}

struct SourcePipeline {
    video_decoder: Decoder,
    audio_decoder: Decoder,
    video_filter: FilterGraph,
    audio_filter: FilterGraph,
    video_chain: String,
    video_source_args: String,
    video_params: VideoSourceParams,
    audio_source_args: String,
    source_frames: Option<HwFramesContext>,
}

impl SourcePipeline {
    fn build(
        profile: BuildProfile,
        hw: Option<&HwDevice>,
        demux: &InputDemuxer,
        scaled_height: u32,
    ) -> Result<Self, String> {
        let video_chain = profile.video_chain(scaled_height)?;
        Self::build_with_chain(profile, hw, demux, video_chain)
    }

    fn build_with_chain(
        profile: BuildProfile,
        hw: Option<&HwDevice>,
        demux: &InputDemuxer,
        video_chain: String,
    ) -> Result<Self, String> {
        let descriptors = demux.stream_descriptors();
        let selection = select_streams(&descriptors).map_err(|error| error.message())?;
        let video_info = demux
            .stream_info(selection.video)
            .ok_or_else(|| "source has no video stream".to_owned())?;
        let audio_info = demux
            .stream_info(selection.audio)
            .ok_or_else(|| "source has no audio stream".to_owned())?;
        let decoder_config = profile.decoder_config();

        let mut video_decoder = match hw {
            Some(hw) => Decoder::with_hw(
                profile.video_decoder_name(),
                hw.try_clone().map_err(|error| operation_error("CUVID init", error))?,
            )
            .map_err(|error| operation_error("CUVID init", error))?,
            None => Decoder::new(profile.video_decoder_name())
                .map_err(|error| operation_error("decoder init", error))?,
        };
        video_decoder
            .set_thread_count(1)
            .map_err(|error| operation_error("decoder init", error))?;
        video_decoder
            .apply_config(&decoder_config)
            .map_err(|error| operation_error("decoder policy", error))?;
        demux
            .configure_decoder(selection.video, &mut video_decoder)
            .map_err(|error| operation_error("decoder parameters", error))?;
        video_decoder
            .open()
            .map_err(|error| operation_error("decoder open", error))?;

        let mut audio_decoder =
            Decoder::new("aac").map_err(|error| operation_error("audio decoder init", error))?;
        audio_decoder
            .apply_config(&decoder_config)
            .map_err(|error| operation_error("audio decoder policy", error))?;
        demux
            .configure_decoder(selection.audio, &mut audio_decoder)
            .map_err(|error| operation_error("audio decoder parameters", error))?;
        audio_decoder
            .open()
            .map_err(|error| operation_error("audio decoder open", error))?;

        let source_pix_fmt = profile.source_pixel_format(video_info.format);
        let video_source_args = video_source_args(&video_info, source_pix_fmt);
        let video_params = video_source_params(&video_info, source_pix_fmt);
        let sample_format = sample_format_name(audio_info.format)
            .ok_or_else(|| "source has an audio stream with no usable sample format".to_owned())?;
        let described_layout = demux.channel_layout_name(selection.audio);
        let layout = channel_layout(described_layout.as_deref(), audio_info.channels)
            .ok_or_else(|| "source has an audio stream with no usable channel layout".to_owned())?;
        let audio_source_args = audio_source_args(&audio_info, &sample_format, &layout);

        let source_frames = match hw {
            Some(hw) => {
                let sw_format = hardware_sw_format(video_info.format).ok_or_else(|| {
                    format!(
                        "decoded pixel format {} has no supported CUDA sw_format",
                        video_info.format
                    )
                })?;
                Some(
                    hw.create_frames(
                        AV_PIX_FMT_CUDA,
                        sw_format,
                        video_info.width,
                        video_info.height,
                    )
                    .map_err(|error| operation_error("buffer frames context", error))?,
                )
            }
            None => None,
        };
        let video_filter = build_video_filter(
            hw,
            source_frames.as_ref(),
            &video_chain,
            &video_source_args,
            video_params,
        )?;
        let audio_filter = FilterGraph::audio(audio_filter_chain(), &audio_source_args)
            .map_err(|error| operation_error("audio filter graph", error))?;

        log::info!(
            target: "media",
            "audio source format={} rate={} channels={}",
            audio_info.format,
            audio_info.sample_rate,
            audio_info.channels
        );

        Ok(Self {
            video_decoder,
            audio_decoder,
            video_filter,
            audio_filter,
            video_chain,
            video_source_args,
            video_params,
            audio_source_args,
            source_frames,
        })
    }

    fn rebuild_filters(&mut self, hw: Option<&HwDevice>) -> Result<(), String> {
        let video_filter = build_video_filter(
            hw,
            self.source_frames.as_ref(),
            &self.video_chain,
            &self.video_source_args,
            self.video_params,
        )?;
        let audio_filter =
            FilterGraph::audio(audio_filter_chain(), &self.audio_source_args)
                .map_err(|error| operation_error("audio filter graph rebuild", error))?;
        self.video_filter = video_filter;
        self.audio_filter = audio_filter;
        Ok(())
    }
}

fn build_video_filter(
    hw: Option<&HwDevice>,
    frames: Option<&HwFramesContext>,
    chain: &str,
    source_args: &str,
    params: VideoSourceParams,
) -> Result<FilterGraph, String> {
    match (hw, frames) {
        (Some(hw), Some(frames)) => FilterGraph::video_with_hw_frames(
            chain, source_args, params, hw, frames,
        ),
        (Some(hw), None) => FilterGraph::video_with_hw(chain, source_args, hw),
        (None, _) => FilterGraph::video(chain, source_args),
    }
    .map_err(|error| operation_error("filter graph", error))
}

pub(crate) fn canvas_size(scaled_height: u32) -> (i32, i32) {
    strimserver_v2::media::filter::canvas_size(scaled_height)
        .expect("configuration validates a positive, even scaled height")
}

fn resolved_video_reorder_delay(encoder: &Encoder, configured_b_frames: i32) -> i32 {
    resolve_reorder_delay(encoder.declared_reorder_depth(), configured_b_frames)
}

struct PipelineResources {
    profile: BuildProfile,
    hw: Option<HwDevice>,
    source: SourcePipeline,
    video_encoder: Encoder,
    audio_encoder: Encoder,
    scaled_height: u32,
    metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    telemetry: strimserver_v2::telemetry::TelemetryHandle,
    pending_encode: BTreeMap<i64, PendingTrace>,
    pending_audio_encode: BTreeMap<i64, FrameTrace>,
    /// Deferred GPU timing queue owned by the media thread.
    gpu_timing_queue: GpuTimingQueue,
}

struct MediaTaskResources {
    pipeline: PipelineResources,
    offline: Option<InputDemuxer>,
}

impl std::ops::Deref for MediaTaskResources {
    type Target = PipelineResources;

    fn deref(&self) -> &Self::Target {
        &self.pipeline
    }
}

impl std::ops::DerefMut for MediaTaskResources {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pipeline
    }
}

impl MediaTaskResources {
    fn initialize(
        config: &RuntimeConfig,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        telemetry: strimserver_v2::telemetry::TelemetryHandle,
    ) -> Result<Self, String> {
        let profile = BuildProfile::current();
        let hw = profile.open_hw()?;

        let offline = open_offline_demux(&config.offline_file)
            .map_err(|error| operation_error("offline file", error))?;

        let source =
            SourcePipeline::build(profile, hw.as_ref(), &offline, config.scaled_height)?;

        let canvas = canvas_size(config.scaled_height);
        let (output_width, output_height) = canvas;
        let sink = (
            source.video_filter.sink_width(),
            source.video_filter.sink_height(),
        );
        if sink != canvas {
            return Err(format!(
                "video filter sink {}x{} does not match fixed canvas {}x{}",
                sink.0, sink.1, canvas.0, canvas.1
            ));
        }

        let mut video_encoder = Encoder::new(profile.video_encoder_name())
            .map_err(|error| operation_error("video encoder init", error))?;
        if let Some(hw) = hw.as_ref() {
            video_encoder
                .attach_hw(hw)
                .map_err(|error| operation_error("video encoder init", error))?;
            video_encoder
                .attach_hw_frames(
                    hw,
                    AV_PIX_FMT_CUDA,
                    AV_PIX_FMT_NV12,
                    output_width,
                    output_height,
                )
                .map_err(|error| operation_error("video frames context", error))?;
        }
        video_encoder
            .set_time_base(VIDEO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_frame_rate(AVRational {
                num: VIDEO_FPS,
                den: 1,
            })
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_pixel_format(profile.encoder_pixel_format())
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_dimensions(output_width, output_height)
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_bit_rate(
                config.video_encoder.bit_rate() as i64,
                Some(config.video_encoder.max_rate() as i64),
                Some(config.video_encoder.min_rate() as i64),
                Some(config.video_encoder.buffer_size() as i32),
            )
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_gop(
                config.video_encoder.gop() as i32,
                config.video_encoder.b_frames() as i32,
            )
            .map_err(|error| operation_error("video encoder init", error))?;
        profile.configure_video_encoder(&mut video_encoder, &config.video_encoder)?;
        video_encoder
            .open()
            .map_err(|error| operation_error("video encoder open", error))?;
        let reorder_delay = resolved_video_reorder_delay(
            &video_encoder,
            config.video_encoder.b_frames() as i32,
        );
        video_encoder
            .enable_video_dts(reorder_delay)
            .map_err(|error| operation_error("video DTS generator", error))?;

        let mut audio_encoder =
            Encoder::new("libfdk_aac").map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_time_base(AUDIO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_bit_rate(config.audio_bitrate, None, None, None)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_global_header()
            .map_err(|error| operation_error("AAC flags", error))?;
        audio_encoder
            .open()
            .map_err(|error| operation_error("AAC open", error))?;

        Ok(Self {
            pipeline: PipelineResources {
                profile,
                hw,
                source,
                video_encoder,
                audio_encoder,
                scaled_height: config.scaled_height,
                metrics,
                telemetry,
                pending_encode: BTreeMap::new(),
                pending_audio_encode: BTreeMap::new(),
                gpu_timing_queue: GpuTimingQueue::new(),
            },
            offline: Some(offline),
        })
    }
}

impl PipelineResources {
    fn rebuild_filters(&mut self) -> Result<(), String> {
        self.source.rebuild_filters(self.hw.as_ref())
    }

    fn reset_epoch(&mut self) -> Result<(), String> {
        self.flush_pending_encode_traces();
        self.force_flush_gpu_timing_queue();
        self.source.video_decoder.flush();
        self.source.audio_decoder.flush();
        self.rebuild_filters()
    }

    fn emit_pending_trace(&mut self, pending: PendingTrace) {
        route_pending_trace(
            pending,
            &self.telemetry,
            Some(&mut self.gpu_timing_queue),
        );
    }

    fn poll_gpu_timing_queue(&mut self) {
        let telemetry = self.telemetry.clone();
        self.gpu_timing_queue
            .poll(trace::monotonic_ns(), &mut |trace| telemetry.record(trace));
    }

    fn force_flush_gpu_timing_queue(&mut self) {
        let telemetry = self.telemetry.clone();
        self.gpu_timing_queue
            .force_flush(&mut |trace| telemetry.record(trace));
    }

    fn stash_pending_encode(&mut self, pts: i64, trace: PendingTrace) {
        if self.pending_encode.len() >= MAX_PENDING_ENCODE_TRACES {
            if let Some((_, oldest)) = self.pending_encode.pop_first() {
                self.emit_pending_trace(oldest);
            }
        }
        self.pending_encode.insert(pts, trace);
    }

    fn flush_pending_encode_traces(&mut self) {
        let telemetry = self.telemetry.clone();
        {
            let queue = &mut self.gpu_timing_queue;
            flush_pending_map(&mut self.pending_encode, |pending| {
                route_pending_trace(pending, &telemetry, Some(queue))
            });
        }
        // Drain queued video traces before pending audio is recorded so epoch
        // boundary ordering is preserved.
        self.force_flush_gpu_timing_queue();
        flush_pending_map(&mut self.pending_audio_encode, |trace| {
            telemetry.record(trace)
        });
    }

    fn install_live_source(&mut self, demux: &InputDemuxer) -> Result<(), String> {
        #[cfg(all(test, feature = "software"))]
        let source =
            SourcePipeline::software_test_from_demux(self.scaled_height, demux)?;
        #[cfg(not(all(test, feature = "software")))]
        let source =
            SourcePipeline::build(self.profile, self.hw.as_ref(), demux, self.scaled_height)?;
        self.source = source;
        Ok(())
    }

    fn restore_offline_source(&mut self, demux: &InputDemuxer) -> Result<(), String> {
        #[cfg(all(test, feature = "software"))]
        let source =
            SourcePipeline::software_test_from_demux(self.scaled_height, demux)?;
        #[cfg(not(all(test, feature = "software")))]
        let source =
            SourcePipeline::build(self.profile, self.hw.as_ref(), demux, self.scaled_height)?;
        self.source = source;
        Ok(())
    }

    fn validate_live_source(&self, demux: &InputDemuxer) -> Result<(), String> {
        strimserver_v2::media::source::select_streams(&demux.stream_descriptors())
            .map(|_| ())
            .map_err(|error| error.message())
    }
}

pub(crate) fn hardware_sw_format(format: i32) -> Option<i32> {
    match format {
        AV_PIX_FMT_YUV420P => Some(AV_PIX_FMT_NV12),
        AV_PIX_FMT_YUV420P10LE => Some(AV_PIX_FMT_P010LE),
        AV_PIX_FMT_YUV422P10LE => Some(AV_PIX_FMT_P210LE),
        AV_PIX_FMT_NV12 => Some(AV_PIX_FMT_NV12),
        AV_PIX_FMT_P010LE => Some(AV_PIX_FMT_P010LE),
        AV_PIX_FMT_P210LE => Some(AV_PIX_FMT_P210LE),
        _ => None,
    }
}

pub(crate) fn apply_nvenc_options(
    encoder: &mut Encoder,
    config: &VideoEncoderConfig,
) -> Result<(), AvError> {
    for (name, value) in config.nvenc_options() {
        encoder.set_option(name, &value)?;
    }
    encoder.set_option("forced-idr", "1")?;
    Ok(())
}

pub(crate) fn apply_video_codec_flags(
    encoder: &mut Encoder,
    config: &VideoEncoderConfig,
) -> Result<(), AvError> {
    encoder.set_codec_flags(
        config.profile(),
        AV_CODEC_FLAG_GLOBAL_HEADER,
        0,
        AV_EF_IGNORE_ERR,
    )
}

fn operation_error(operation: &str, error: strimserver_v2::media::av::AvError) -> String {
    format!(
        "{operation} failed in {}: {}",
        error.operation,
        error.description()
    )
}

static RUNTIME_CONFIG: OnceLock<RuntimeConfig> = OnceLock::new();
static SRT_SESSIONS: OnceLock<Arc<LiveSessionSource>> = OnceLock::new();

struct TaskOutcome {
    generation: u64,
    error: Option<TaskError>,
    produced_ticks: i64,
    cause: Option<StopCause>,
}

#[derive(Debug, Clone, Copy, Default)]
struct MediaRunReport {
    produced_ticks: i64,
    cause: Option<StopCause>,
}

mod media_run;
mod timer;

use timer::{MediaTimerRun, VideoGate};

struct EpochState<'a> {
    rebaser: &'a mut OutputRebaser,
    audio_packet_clock: &'a mut AudioPacketClock,
    audio_samples: &'a mut i64,
    video_sink_tb: &'a mut AVRational,
    force_idr: &'a mut bool,
    video_tracker: &'a mut DecodeErrorTracker,
    audio_tracker: &'a mut DecodeErrorTracker,
    generation: &'a mut u64,
    audio_presence: AudioPresence,
}

struct DrainTargets<'a, S> {
    video_filter: &'a mut FilterGraph,
    audio_filter: &'a mut FilterGraph,
    video_encoder: &'a mut Encoder,
    audio_encoder: &'a mut Encoder,
    mux: &'a mut S,
    telemetry: &'a strimserver_v2::telemetry::TelemetryHandle,
    gpu_timing_queue: Option<&'a mut GpuTimingQueue>,
    pending_encode: Option<&'a mut BTreeMap<i64, PendingTrace>>,
    pending_audio_encode: Option<&'a mut BTreeMap<i64, FrameTrace>>,
    trace_source: u8,
}

struct MediaRun<'a, S> {
    resources: &'a mut PipelineResources,
    mux: &'a mut S,
    video_tracker: &'a mut DecodeErrorTracker,
    audio_tracker: &'a mut DecodeErrorTracker,
    audio_liveness: &'a mut AudioLivenessTracker,
    audio_presence: &'a mut AudioPresence,
    audio_stall_recoveries: &'a mut u32,
    generation: &'a mut u64,
    rebaser: &'a mut OutputRebaser,
    video_sink_tb: &'a mut AVRational,
    force_idr: &'a mut bool,
    audio_packet_clock: &'a mut AudioPacketClock,
    audio_samples: &'a mut i64,
    last_video_output: &'a mut i64,
    pacer: &'a mut dyn Pacer,
    cancelled: &'a AtomicBool,
    timer: &'a mut MediaTimerRun,
    packet_spans: &'a mut Vec<PacketSpan>,
}

pub struct MediaRuntime {
    desired_tx: Sender<DesiredCommand>,
    report: Receiver<DrainReport>,
    handle: Option<JoinHandle<()>>,
    listener_cancel: Arc<AtomicBool>,
    listener_handle: Option<JoinHandle<()>>,
    sessions: Arc<LiveSessionSource>,
}

impl MediaRuntime {
    pub fn start(
        config: &Config,
        desired_rx: Receiver<DesiredCommand>,
        event_tx: Sender<SupervisorEvent>,
        desired_tx: Sender<DesiredCommand>,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        telemetry: strimserver_v2::telemetry::TelemetryHandle,
        path_events: Sender<strimserver_v2::control::state::PathEvent>,
        timer_clock: MediaTimerClock,
        source_factory: Arc<dyn SourceFactory + Send + Sync>,
    ) -> Result<Self, String> {
        let runtime_config = RuntimeConfig::from_config(config)?;
        let resources = Arc::new(Mutex::new(Some(MediaTaskResources::initialize(
            &runtime_config,
            metrics.clone(),
            telemetry,
        )?)));
        install_runtime_config(runtime_config)?;

        let listener_config = ListenerConfig::new(
            config.srt_port,
            config.srt_latency_ms,
            config.srt_publish_passphrase.expose().to_owned(),
        )
        .map_err(|error| format!("SRT config: {error}"))?;
        let listener = SrtListener::bind(&listener_config).map_err(|error| {
            format!("SRT bind 0.0.0.0:{}: {error}", config.srt_port)
        })?;
        let sessions: Arc<LiveSessionSource> = Arc::new(SessionSource::new());
        SRT_SESSIONS
            .set(sessions.clone())
            .map_err(|_| "SRT session source already installed".to_owned())?;
        let listener_cancel = Arc::new(AtomicBool::new(false));
        let listener_shutdown_timeout = config.derived_shutdown_bound();
        let listener_handle = {
            let cancel = listener_cancel.clone();
            let listener_sessions = sessions.clone();
            let listener_metrics = metrics.clone();
            thread::Builder::new()
                .name("srt-listener".to_owned())
                .spawn(move || {
                    run_srt_listener_with_paths(
                        listener,
                        listener_sessions,
                        cancel,
                        DEFAULT_DEMUX_TIMEOUT,
                        listener_shutdown_timeout,
                        None,
                        Some(path_events),
                        Some(listener_metrics),
                    )
                })
                .map_err(|error| format!("spawn SRT listener thread: {error}"))?
        };

        let supervisor = Supervisor::new(vec![TaskSpec {
            name: MEDIA_TASK_NAME,
            class: RestartClass::Restartable,
        }])
        .map_err(|error| error.to_string())?;
        let stage_timeout = config.derived_shutdown_bound();
        let (report_tx, report) = bounded(1);
        let supervisor_resources = resources.clone();
        let handle = thread::Builder::new()
            .name("supervisor".to_owned())
            .spawn(move || {
                supervisor_thread(
                    supervisor,
                    desired_rx,
                    event_tx,
                    stage_timeout,
                    report_tx,
                    supervisor_resources,
                    metrics.clone(),
                    timer_clock,
                    source_factory,
                );
            })
            .map_err(|error| format!("spawn supervisor thread: {error}"))?;

        Ok(Self {
            desired_tx,
            report,
            handle: Some(handle),
            listener_cancel,
            listener_handle: Some(listener_handle),
            sessions,
        })
    }

    pub fn shutdown(&mut self, stage_timeout: Duration) -> DrainReport {
        let _ = self.desired_tx.send(DesiredCommand::Shutdown);
        let outer_bound = stage_timeout.saturating_add(Duration::from_secs(1));
        let clock = BoundedJoin::with_budget(outer_bound);
        let mut report = match self.report.recv_timeout(outer_bound) {
            Ok(report) => report,
            Err(RecvTimeoutError::Timeout) => {
                log::error!(
                    target: "supervisor",
                    "media supervisor did not report its drain within {:?}",
                    outer_bound
                );
                DrainReport {
                    outcome: DrainOutcome::Timeout,
                    ..DrainReport::default()
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                log::error!(
                    target: "supervisor",
                    "media supervisor report channel disconnected before drain"
                );
                DrainReport {
                    outcome: DrainOutcome::Disconnected,
                    ..DrainReport::default()
                }
            }
        };
        if let Some(handle) = self.handle.take() {
            merge_drain_outcome(&mut report, clock.join_thread(handle));
        }
        self.listener_cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.listener_handle.take() {
            merge_drain_outcome(&mut report, clock.join_thread(handle));
        }
        merge_drain_outcome(&mut report, self.sessions.shutdown(clock.remaining()));
        report
    }
}

fn merge_drain_outcome(report: &mut DrainReport, outcome: DrainOutcome) {
    fn rank(outcome: DrainOutcome) -> u8 {
        match outcome {
            DrainOutcome::Joined => 0,
            DrainOutcome::NotRunning => 1,
            DrainOutcome::Timeout => 2,
            DrainOutcome::Detached => 3,
            DrainOutcome::Disconnected => 4,
            DrainOutcome::Panicked => 5,
        }
    }
    if rank(outcome) > rank(report.outcome) {
        report.outcome = outcome;
    }
}

struct SupervisorLoop {
    supervisor: Supervisor,
    event_tx: Sender<SupervisorEvent>,
    stage_timeout: Duration,
    report_tx: Sender<DrainReport>,
    resources: Arc<Mutex<Option<MediaTaskResources>>>,
    metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    timer_clock: MediaTimerClock,
    source_factory: Arc<dyn SourceFactory + Send + Sync>,
    exit_tx: Sender<TaskOutcome>,
    task: Option<JoinHandle<()>>,
    token: Option<ShutdownToken>,
    generation: u64,
    media_time_offset: i64,
    desired: bool,
    restart_at: Option<Instant>,
}

impl SupervisorLoop {
    fn on_desired(&mut self, message: Result<DesiredCommand, RecvError>) {
        match message {
            Ok(DesiredCommand::StartEgress) => {
                if !self.supervisor.is_shutting_down() {
                    let _ = self.supervisor.apply_desired(DesiredCommand::StartEgress);
                    self.desired = true;
                    self.restart_at = None;
                }
            }
            Ok(DesiredCommand::StopEgress) => {
                let _ = self.supervisor.apply_desired(DesiredCommand::StopEgress);
                self.desired = false;
                self.restart_at = None;
            }
            Ok(DesiredCommand::Shutdown) | Err(_) => {
                self.desired = false;
                let _ = self.supervisor.apply_desired(DesiredCommand::Shutdown);
            }
        }
    }

    fn on_exit(&mut self, message: Result<TaskOutcome, RecvError>) {
        let Ok(outcome) = message else { return };
        if outcome.generation != self.generation || self.task.is_none() {
            return;
        }
        self.task = None;
        self.token = None;
        self.media_time_offset = self.media_time_offset.saturating_add(outcome.produced_ticks);
        if matches!(outcome.cause, Some(StopCause::TimerExpired { .. })) {
            self.settle_timer_expired_task(outcome.cause);
        } else if self.desired && !self.supervisor.is_shutting_down() {
            handle_task_exit(
                &mut self.supervisor,
                outcome.error,
                &self.event_tx,
                &mut self.restart_at,
                &mut self.desired,
                &self.metrics,
            );
        } else {
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                outcome.cause,
            );
            publish_task_stopped(&self.event_tx);
        }
    }

    fn settle_timer_expired_task(&mut self, cause: Option<StopCause>) {
        self.desired = false;
        self.restart_at = None;
        settle_timer_expiry(&mut self.supervisor);
        publish_actual_with_cause(
            &self.event_tx,
            &self.supervisor,
            ActualEgress::Stopped,
            cause,
        );
        publish_task_stopped(&self.event_tx);
    }

    fn on_tick(&mut self, exit_rx: &Receiver<TaskOutcome>) -> bool {
        if self.supervisor.is_shutting_down() {
            self.handle_shutdown(exit_rx);
            return true;
        }
        if self.task.as_ref().is_some_and(|handle| handle.is_finished()) {
            self.reap_finished_task(exit_rx);
        }
        self.spawn_or_cancel(exit_rx);
        false
    }

    fn handle_shutdown(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        let mut hooks = MediaShutdownHooks {
            token: &mut self.token,
            task: &mut self.task,
            exit_rx,
            generation: self.generation,
            joined: false,
            detached: false,
        };
        let report = self.supervisor.run_shutdown(
            &mut hooks,
            &DrainCoordinator::with_timeout(self.stage_timeout),
        );
        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Stopped);
        let _ = self.report_tx.send(report);
    }

    fn reap_finished_task(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        let mut current = None;
        loop {
            match exit_rx.try_recv() {
                Ok(outcome) if outcome.generation == self.generation => {
                    current = Some(outcome);
                    break;
                }
                Ok(_) => continue,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        self.task = None;
        self.token = None;
        if let Some(outcome) = &current {
            self.media_time_offset =
                self.media_time_offset.saturating_add(outcome.produced_ticks);
        }
        if matches!(
            current.as_ref().and_then(|outcome| outcome.cause),
            Some(StopCause::TimerExpired { .. })
        ) {
            self.settle_timer_expired_task(current.as_ref().and_then(|outcome| outcome.cause));
        } else if self.desired {
            let error = match current {
                Some(outcome) => outcome.error,
                None => Some(TaskError::Restartable(RestartableError::Join(
                    "media task exited without reporting an outcome".to_owned(),
                ))),
            };
            handle_task_exit(
                &mut self.supervisor,
                error,
                &self.event_tx,
                &mut self.restart_at,
                &mut self.desired,
                &self.metrics,
            );
        } else {
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                current.and_then(|outcome| outcome.cause),
            );
        }
    }

    fn spawn_or_cancel(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        if self.desired && self.task.is_none() {
            let due = self.restart_at.map_or(true, |at| Instant::now() >= at);
            if due {
                self.restart_at = None;
                self.generation = self.generation.wrapping_add(1);
                let new_token = ShutdownToken::new();
                match spawn_media_task(
                    new_token.clone(),
                    self.generation,
                    self.media_time_offset,
                    self.timer_clock.clone(),
                    self.exit_tx.clone(),
                    self.resources.clone(),
                    self.source_factory.clone(),
                ) {
                    Ok(handle) => {
                        self.task = Some(handle);
                        self.token = Some(new_token);
                        let _ = self.supervisor.on_task_started(MEDIA_TASK_NAME);
                        let _ = self.event_tx.send(SupervisorEvent::task(TaskEvent {
                            name: MEDIA_TASK_NAME,
                            kind: TaskEventKind::Started,
                            error: None,
                            at: Instant::now(),
                        }));
                        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Running);
                    }
                    Err(error) => {
                        log::error!(target: "supervisor", "spawn media task: {error}");
                        self.desired = false;
                        self.supervisor.note_spawn_failed();
                        let _ = self.event_tx.send(SupervisorEvent::task(TaskEvent {
                            name: MEDIA_TASK_NAME,
                            kind: TaskEventKind::Failed,
                            error: Some(format!("spawn media task: {error}")),
                            at: Instant::now(),
                        }));
                        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Stopped);
                    }
                }
            }
        } else if !self.desired && self.task.is_some() {
            let (outcome, join_outcome) = cancel_and_join(
                &mut self.token,
                &mut self.task,
                exit_rx,
                self.generation,
                self.stage_timeout,
            );
            if join_outcome != DrainOutcome::Joined
                && join_outcome != DrainOutcome::NotRunning
            {
                log::warn!(
                    target: "supervisor",
                    "media task stop ended with {join_outcome:?}"
                );
            }
            if let Some(outcome) = &outcome {
                self.media_time_offset =
                    self.media_time_offset.saturating_add(outcome.produced_ticks);
            }
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                outcome.and_then(|outcome| outcome.cause),
            );
        }
    }
}

fn supervisor_thread(
    supervisor: Supervisor,
    desired_rx: Receiver<DesiredCommand>,
    event_tx: Sender<SupervisorEvent>,
    stage_timeout: Duration,
    report_tx: Sender<DrainReport>,
    resources: Arc<Mutex<Option<MediaTaskResources>>>,
    metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    timer_clock: MediaTimerClock,
    source_factory: Arc<dyn SourceFactory + Send + Sync>,
) {
    let ticker = crossbeam_channel::tick(SUPERVISOR_SLICE);
    let (exit_tx, exit_rx) = bounded::<TaskOutcome>(4);
    let mut state = SupervisorLoop {
        supervisor,
        event_tx,
        stage_timeout,
        report_tx,
        resources,
        metrics,
        timer_clock,
        source_factory,
        exit_tx,
        task: None,
        token: None,
        generation: 0,
        media_time_offset: 0,
        desired: false,
        restart_at: None,
    };

    publish_actual(&state.event_tx, &state.supervisor, ActualEgress::Stopped);

    loop {
        crossbeam_channel::select! {
            recv(desired_rx) -> message => state.on_desired(message),
            recv(exit_rx) -> message => state.on_exit(message),
            recv(ticker) -> _ => {
                if state.on_tick(&exit_rx) {
                    return;
                }
            },
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn run_with_media_task_resources<F, R>(
    resources: &Arc<Mutex<Option<MediaTaskResources>>>,
    body: F,
) -> Result<R, TaskError>
where
    F: FnOnce(&mut MediaTaskResources) -> Result<R, TaskError>,
{
    let mut guard = resources
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(mut owned) = guard.take() else {
        return Err(TaskError::Fatal(FatalError::Config(
            "previous media task still owns startup resources".to_owned(),
        )));
    };
    drop(guard);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        body(&mut owned)
    }));

    let mut guard = resources
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(owned);
    drop(guard);

    match outcome {
        Ok(result) => result,
        Err(payload) => {
            let message = panic_payload_message(&payload);
            let redacted = strimserver_v2::logging::redact_error(&message);
            log::error!(target: "media", "media task panicked: {redacted}");
            Err(TaskError::Restartable(RestartableError::Join(format!(
                "media task panicked: {redacted}"
            ))))
        }
    }
}

fn spawn_media_task(
    token: ShutdownToken,
    generation: u64,
    media_time_offset: i64,
    timer_clock: MediaTimerClock,
    exit_tx: Sender<TaskOutcome>,
    resources: Arc<Mutex<Option<MediaTaskResources>>>,
    source_factory: Arc<dyn SourceFactory + Send + Sync>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(MEDIA_TASK_NAME.to_owned())
        .spawn(move || {
            let context = TaskCtx::new(MEDIA_TASK_NAME, token);
            let mut report_slot = MediaRunReport::default();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_with_media_task_resources(&resources, |owned| {
                    media_task(
                        context,
                        owned,
                        media_time_offset,
                        &timer_clock,
                        &*source_factory,
                        &mut report_slot,
                    )
                })
            }));
            let (error, report) = match outcome {
                Ok(Ok(())) => (None, report_slot),
                Ok(Err(error)) => (Some(error), report_slot),
                Err(payload) => {
                    let message = panic_payload_message(&payload);
                    let redacted = strimserver_v2::logging::redact_error(&message);
                    log::error!(target: "media", "media task panicked: {redacted}");
                    (
                        Some(TaskError::Restartable(RestartableError::Join(format!(
                            "media task panicked: {redacted}"
                        )))),
                        MediaRunReport::default(),
                    )
                }
            };
            let _ = exit_tx.send(TaskOutcome {
                generation,
                error,
                produced_ticks: report.produced_ticks,
                cause: report.cause,
            });
        })
}

fn cancel_and_join(
    token: &mut Option<ShutdownToken>,
    task: &mut Option<JoinHandle<()>>,
    exit_rx: &Receiver<TaskOutcome>,
    generation: u64,
    timeout: Duration,
) -> (Option<TaskOutcome>, DrainOutcome) {
    if let Some(token) = token.as_ref() {
        token.request_stop();
    }
    let Some(handle) = task.take() else {
        token.take();
        return (None, DrainOutcome::NotRunning);
    };
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match exit_rx.recv_timeout(remaining) {
            Ok(outcome) if outcome.generation == generation => {
                token.take();
                return (
                    Some(outcome),
                    match handle.join() {
                        Ok(()) => DrainOutcome::Joined,
                        Err(_) => DrainOutcome::Panicked,
                    },
                );
            }
            Ok(_) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                token.take();
                return (
                    None,
                    match handle.join() {
                        Ok(()) => DrainOutcome::Disconnected,
                        Err(_) => DrainOutcome::Panicked,
                    },
                );
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(token) = token.take() {
                    token.cancel();
                }
                log::warn!(target: "supervisor", "media task exceeded its stop bound; detaching");
                drop(handle);
                return (None, DrainOutcome::Detached);
            }
        }
    }
}

fn handle_task_exit(
    supervisor: &mut Supervisor,
    error: Option<TaskError>,
    event_tx: &Sender<SupervisorEvent>,
    restart_at: &mut Option<Instant>,
    desired: &mut bool,
    metrics: &strimserver_v2::control::metrics::Metrics,
) {
    let error = error.unwrap_or_else(|| {
        TaskError::Restartable(RestartableError::Join(
            "media task exited while egress was desired".to_owned(),
        ))
    });
    let rtmp_disconnect = matches!(
        &error,
        TaskError::Restartable(RestartableError::RtmpDisconnect(_))
    );
    let action = supervisor.on_task_exit(MEDIA_TASK_NAME, error, Instant::now());
    let last_error = supervisor
        .runtime(MEDIA_TASK_NAME)
        .and_then(|runtime| runtime.last_error.clone());
    match action {
        Ok(SupervisorAction::Restart { delay, .. }) => {
            if rtmp_disconnect {
                metrics.inc_rtmp_reconnects();
            }
            let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                name: MEDIA_TASK_NAME,
                kind: TaskEventKind::Backoff,
                error: last_error,
                at: Instant::now(),
            }));
            *restart_at = Some(Instant::now() + delay);
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Ok(SupervisorAction::Fatal { .. }) | Ok(SupervisorAction::Exhausted { .. }) => {
            *desired = false;
            let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                name: MEDIA_TASK_NAME,
                kind: TaskEventKind::Failed,
                error: last_error,
                at: Instant::now(),
            }));
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Ok(SupervisorAction::Tolerated { .. }) | Ok(SupervisorAction::None) => {
            *desired = false;
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Err(error) => {
            *desired = false;
            log::error!(target: "supervisor", "fold media exit: {error}");
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
    }
}

fn publish_task_stopped(event_tx: &Sender<SupervisorEvent>) {
    let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
        name: MEDIA_TASK_NAME,
        kind: TaskEventKind::Stopped,
        error: None,
        at: Instant::now(),
    }));
}

fn publish_actual(
    event_tx: &Sender<SupervisorEvent>,
    supervisor: &Supervisor,
    egress: ActualEgress,
) {
    publish_actual_with_cause(event_tx, supervisor, egress, None);
}

fn settle_timer_expiry(supervisor: &mut Supervisor) {
    let _ = supervisor.apply_desired(DesiredCommand::StopEgress);
    supervisor.set_actual_egress(ActualEgress::Stopped);
}

fn publish_actual_with_cause(
    event_tx: &Sender<SupervisorEvent>,
    supervisor: &Supervisor,
    egress: ActualEgress,
    cause: Option<StopCause>,
) {
    let actual = ActualState {
        egress,
        desired: supervisor.egress_desired(),
        supervisor: supervisor.state(),
        cause,
    };
    let _ = event_tx.send(SupervisorEvent::Actual(actual));
}

fn install_runtime_config(config: RuntimeConfig) -> Result<(), String> {
    RUNTIME_CONFIG
        .set(config)
        .map_err(|_| "media runtime already installed".to_owned())
}

fn media_task(
    context: TaskCtx,
    resources: &mut MediaTaskResources,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    factory: &dyn SourceFactory,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError> {
    let config = RUNTIME_CONFIG.get().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "media runtime config not installed".to_owned(),
        ))
    })?;
    run_media(
        resources,
        config,
        &context,
        media_time_offset,
        timer_clock,
        factory,
        report_out,
    )
}

fn begin_media_run(
    pipeline: &mut PipelineResources,
    offline: &mut InputDemuxer,
) -> Result<OutputRebaser, TaskError> {
    pipeline.restore_offline_source(offline).map_err(|error| {
        restartable(RestartableError::DecodeDied(format!(
            "offline pipeline rebuild at run start: {error}"
        )))
    })?;
    strimserver_v2::media::source::seek_to_start(offline).map_err(|error| {
        restartable(RestartableError::OfflineDecode(error.description()))
    })?;
    pipeline.source.video_decoder.flush();
    pipeline.source.audio_decoder.flush();
    pipeline.flush_pending_encode_traces();
    pipeline.force_flush_gpu_timing_queue();
    pipeline.video_encoder.discard_pending();
    pipeline.audio_encoder.discard_pending();
    pipeline
        .rebuild_filters()
        .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
    pipeline.video_encoder.reset_video_dts();
    pipeline.video_encoder.reset_video_ledger();
    Ok(OutputRebaser::new())
}

fn begin_source_epoch(
    pipeline: &mut PipelineResources,
    state: &mut EpochState<'_>,
    audio_liveness: &mut AudioLivenessTracker,
    audio_presence: &mut AudioPresence,
) {
    pipeline.flush_pending_encode_traces();
    pipeline.force_flush_gpu_timing_queue();
    *state.video_sink_tb = pipeline.source.video_filter.sink_time_base();
    state.rebaser.on_discontinuity();
    pipeline.metrics.inc_pipeline_discontinuities();
    *state.audio_samples = 0;
    state.video_tracker.reset();
    state.audio_tracker.reset();
    audio_liveness.reset();
    *audio_presence = AudioPresence::Present;
    *state.generation = state.generation.wrapping_add(1);
    *state.force_idr = true;
}

fn handle_offline_eof<S: RtmpSession>(
    pipeline: &mut PipelineResources,
    offline: &mut InputDemuxer,
    mux: &mut S,
    state: &mut EpochState<'_>,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
    audio_liveness: &mut AudioLivenessTracker,
    audio_presence: &mut AudioPresence,
) -> Result<(), TaskError> {
    finish_epoch(pipeline, mux, state, cut_output_pts, media_time_offset)?;
    strimserver_v2::media::source::seek_to_start(offline).map_err(|error| {
        restartable(RestartableError::OfflineDecode(error.description()))
    })?;
    pipeline
        .reset_epoch()
        .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
    begin_source_epoch(pipeline, state, audio_liveness, audio_presence);
    Ok(())
}

fn run_media(
    resources: &mut MediaTaskResources,
    config: &RuntimeConfig,
    context: &TaskCtx,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    factory: &dyn SourceFactory,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError> {
    run_media_with_session(
        resources,
        config,
        context,
        factory,
        open_session,
        media_time_offset,
        timer_clock,
        report_out,
    )
}

enum HandoffAction {
    Proceed,
    Continue,
    BreakOk,
}

enum NextItemAction {
    Item(DemuxedPacket),
    Continue,
    BreakOk,
}

struct MediaLoop<'a, S> {
    pipeline: &'a mut PipelineResources,
    mux: S,
    active: ActiveSource<'a>,
    context: &'a TaskCtx,
    sessions: &'a LiveSessionSource,
    factory: &'a dyn SourceFactory,
    cancelled: Arc<AtomicBool>,
    video_tracker: DecodeErrorTracker,
    audio_tracker: DecodeErrorTracker,
    audio_liveness: AudioLivenessTracker,
    audio_stall_recoveries: u32,
    audio_presence: AudioPresence,
    rebaser: OutputRebaser,
    video_sink_tb: AVRational,
    force_idr: bool,
    audio_packet_clock: AudioPacketClock,
    audio_samples: i64,
    last_video_output: i64,
    generation: u64,
    timer: MediaTimerRun,
    packet_spans: Vec<PacketSpan>,
    stats_last: Instant,
    stats_interval: Duration,
}

impl<'a, S: RtmpSession> MediaLoop<'a, S> {
    fn run(&mut self) -> Result<(), TaskError> {
        loop {
            self.pipeline.poll_gpu_timing_queue();
            if self.stats_last.elapsed() >= self.stats_interval {
                self.publish_stats();
                self.stats_last = Instant::now();
            }
            if self.context.shutdown.is_cancelled() {
                return Ok(());
            }
            if self.context.shutdown.is_stop_requested() {
                self.timer.request_stop();
            }
            if self.timer.is_done() {
                return Ok(());
            }

            match self.handle_handoff() {
                Ok(HandoffAction::Proceed) => {}
                Ok(HandoffAction::Continue) => continue,
                Ok(HandoffAction::BreakOk) => return Ok(()),
                Err(error) => return Err(error),
            }

            let item = match self.next_item() {
                Ok(NextItemAction::Item(item)) => item,
                Ok(NextItemAction::Continue) => continue,
                Ok(NextItemAction::BreakOk) => return Ok(()),
                Err(error) => return Err(error),
            };

            if let Err(error) = self.dispatch_item(&item) {
                return Err(error);
            }
            self.pipeline.poll_gpu_timing_queue();
            std::thread::yield_now();
            if self.timer.is_done() {
                return Ok(());
            }
        }
    }

    fn publish_stats(&mut self) {
        if let Some(session) = self.active.live().and_then(|live| live.session_mut()) {
            if let Some(stats) = session.demux().srt_stats() {
                self.pipeline.metrics.set_srt_snapshot(&[
                    stats.ms_rtt.round() as u64,
                    (stats.mbps_bandwidth * 1000.0).round() as u64,
                    (stats.mbps_recv_rate * 1000.0).round() as u64,
                    stats.pkt_flight_size.max(0) as u64,
                    stats.byte_avail_rcv_buf.max(0) as u64,
                    stats.byte_rcv_buf.max(0) as u64,
                    stats.ms_rcv_buf.max(0) as u64,
                    stats.ms_rcv_tsbpd_delay.max(0) as u64,
                    stats.pkt_recv_total.max(0) as u64,
                    stats.pkt_rcv_loss_total.max(0) as u64,
                    stats.pkt_retrans_total.max(0) as u64,
                    stats.byte_recv_total,
                    stats.byte_rcv_loss_total,
                ]);
            }
        }
        if let Some(info) = self.mux.tcp_info() {
            self.pipeline.metrics.set_rtmp_tcp(&[
                info.rtt_us,
                info.rttvar_us,
                info.min_rtt_us,
                info.snd_cwnd,
                info.snd_ssthresh,
                info.unacked,
                info.retransmits,
                info.total_retrans,
                info.sndbuf,
                info.notsent_bytes,
                info.rcv_space,
                info.segs_out,
                info.bytes_acked,
                info.delivery_rate,
            ]);
            if info.delivery_rate != 0 {
                self.pipeline
                    .metrics
                    .set_telemetry_egress_bitrate_bps(info.delivery_rate.saturating_mul(8));
            }
        }
    }

    fn handle_handoff(&mut self) -> Result<HandoffAction, TaskError> {
        let handoff = if self.timer.is_finishing() {
            None
        } else if let Some(handoff) = self.sessions.try_take() {
            Some(handoff)
        } else if self.sessions.has_current() {
            self.sessions
                .take_with_sequence(self.cancelled.clone(), SRT_HANDOFF_TIMEOUT)
        } else {
            None
        };
        let Some((mut demux, sequence)) = handoff else {
            return Ok(HandoffAction::Proceed);
        };
        demux.set_cancel(self.cancelled.clone());
        let handoff =
            HandoffGuard::new(self.sessions, LiveSession::new(demux, sequence));
        if self.cancelled.load(Ordering::Acquire) {
            log::info!(
                target: "srt",
                "live handoff completed after cancellation; retaining publisher"
            );
            match self.factory.adopt_live(self.sessions, handoff) {
                Ok(live) => self.active.install_live(live),
                Err(error) => log::warn!(
                    target: "srt",
                    "cancelled live handoff failed validation: {error}; publisher retained in drain"
                ),
            }
            return Ok(HandoffAction::BreakOk);
        }
        if let Err(error) = self.pipeline.validate_live_source(handoff.source().demux()) {
            log::warn!(
                target: "srt",
                "rejecting live publisher: {error}; offline fallback remains active"
            );
            return Ok(HandoffAction::Continue);
        }
        if let Err(error) = self.pipeline.install_live_source(handoff.source().demux()) {
            log::error!(
                target: "srt",
                "live source reconfigure failed: {error}; rebuilding the offline pipeline"
            );
            if let Err(rebuild) =
                self.pipeline
                    .restore_offline_source(self.active.offline().demux_mut())
            {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "offline pipeline rebuild after live reconfigure failure: {rebuild}"
                ))));
            }
            if let Err(reset) = self.pipeline.reset_epoch() {
                return Err(restartable(RestartableError::DecodeDied(reset)));
            }
            begin_source_epoch(
                self.pipeline,
                &mut EpochState {
                    rebaser: &mut self.rebaser,
                    audio_packet_clock: &mut self.audio_packet_clock,
                    audio_samples: &mut self.audio_samples,
                    video_sink_tb: &mut self.video_sink_tb,
                    force_idr: &mut self.force_idr,
                    video_tracker: &mut self.video_tracker,
                    audio_tracker: &mut self.audio_tracker,
                    generation: &mut self.generation,
                    audio_presence: self.audio_presence,
                },
                &mut self.audio_liveness,
                &mut self.audio_presence,
            );
            self.active.offline().pacer().request_reanchor();
            return Ok(HandoffAction::Continue);
        }
        if let Err(error) = self.pipeline.reset_epoch() {
            return Err(restartable(RestartableError::DecodeDied(error)));
        }
        self.video_sink_tb = self.pipeline.source.video_filter.sink_time_base();
        log::info!(target: "srt", "live publisher connected");
        self.sessions.confirm_authority(sequence);
        let live = self
            .factory
            .adopt_live(self.sessions, handoff)
            .map_err(|error| {
                restartable(RestartableError::DecodeDied(format!(
                    "live source adopt: {error}"
                )))
            })?;
        self.active.install_live(live);
        begin_source_epoch(
            self.pipeline,
            &mut EpochState {
                rebaser: &mut self.rebaser,
                audio_packet_clock: &mut self.audio_packet_clock,
                audio_samples: &mut self.audio_samples,
                video_sink_tb: &mut self.video_sink_tb,
                force_idr: &mut self.force_idr,
                video_tracker: &mut self.video_tracker,
                audio_tracker: &mut self.audio_tracker,
                generation: &mut self.generation,
                audio_presence: self.audio_presence,
            },
            &mut self.audio_liveness,
            &mut self.audio_presence,
        );
        Ok(HandoffAction::Proceed)
    }

    fn next_item(&mut self) -> Result<NextItemAction, TaskError> {
        let was_live = self.active.is_live();
        let read = match self.active.next_packet(self.cancelled.as_ref()) {
            Ok(read) => read,
            Err(error) => {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "{error:?}"
                ))));
            }
        };
        let reconnects = self.active.take_dropped_audio_before_keyframe();
        for _ in 0..reconnects {
            self.pipeline.metrics.inc_audio_frames_dropped("reconnect");
        }

        if was_live && !self.active.is_live() {
            if self.timer.is_finishing() {
                return Ok(NextItemAction::BreakOk);
            }
            if let Err(error) =
                self.pipeline
                    .restore_offline_source(self.active.offline().demux_mut())
            {
                return Err(restartable(RestartableError::DecodeDied(format!(
                    "offline pipeline rebuild after live end: {error}"
                ))));
            }
            if let Err(error) = self.pipeline.reset_epoch() {
                return Err(restartable(RestartableError::DecodeDied(error)));
            }
            begin_source_epoch(
                self.pipeline,
                &mut EpochState {
                    rebaser: &mut self.rebaser,
                    audio_packet_clock: &mut self.audio_packet_clock,
                    audio_samples: &mut self.audio_samples,
                    video_sink_tb: &mut self.video_sink_tb,
                    force_idr: &mut self.force_idr,
                    video_tracker: &mut self.video_tracker,
                    audio_tracker: &mut self.audio_tracker,
                    generation: &mut self.generation,
                    audio_presence: self.audio_presence,
                },
                &mut self.audio_liveness,
                &mut self.audio_presence,
            );
            self.video_sink_tb = self.pipeline.source.video_filter.sink_time_base();
        }

        match read {
            ActiveRead::Packet(item) => Ok(NextItemAction::Item(item)),
            ActiveRead::LiveStopped => Ok(NextItemAction::BreakOk),
            ActiveRead::OfflineEof => {
                handle_offline_eof(
                    self.pipeline,
                    self.active.offline().demux_mut(),
                    &mut self.mux,
                    &mut EpochState {
                        rebaser: &mut self.rebaser,
                        audio_packet_clock: &mut self.audio_packet_clock,
                        audio_samples: &mut self.audio_samples,
                        video_sink_tb: &mut self.video_sink_tb,
                        force_idr: &mut self.force_idr,
                        video_tracker: &mut self.video_tracker,
                        audio_tracker: &mut self.audio_tracker,
                        generation: &mut self.generation,
                        audio_presence: self.audio_presence,
                    },
                    self.timer.tail_cut_pts(),
                    self.timer.offset,
                    &mut self.audio_liveness,
                    &mut self.audio_presence,
                )?;
                Ok(NextItemAction::Continue)
            }
        }
    }

    fn dispatch_item(&mut self, item: &DemuxedPacket) -> Result<(), TaskError> {
        if item.source() == Some(SourceId::Live) {
            self.pipeline
                .metrics
                .add_srt_bytes_in(item.packet.size().max(0) as u64);
        }
        let mut run = MediaRun {
            resources: &mut *self.pipeline,
            mux: &mut self.mux,
            video_tracker: &mut self.video_tracker,
            audio_tracker: &mut self.audio_tracker,
            audio_liveness: &mut self.audio_liveness,
            audio_stall_recoveries: &mut self.audio_stall_recoveries,
            generation: &mut self.generation,
            audio_presence: &mut self.audio_presence,
            rebaser: &mut self.rebaser,
            video_sink_tb: &mut self.video_sink_tb,
            force_idr: &mut self.force_idr,
            audio_packet_clock: &mut self.audio_packet_clock,
            audio_samples: &mut self.audio_samples,
            last_video_output: &mut self.last_video_output,
            pacer: self.active.pacer(),
            cancelled: self.cancelled.as_ref(),
            timer: &mut self.timer,
            packet_spans: &mut self.packet_spans,
        };
        run.process_item(item)
    }

    fn finish(
        &mut self,
        result: &Result<(), TaskError>,
        report_out: &mut MediaRunReport,
        media_time_offset: i64,
    ) {
        *report_out = MediaRunReport {
            produced_ticks: self.rebaser.next_video_out(),
            cause: match result {
                Ok(()) => Some(self.timer.cause()),
                Err(_) => None,
            },
        };

        self.active.return_to_drain();

        if let Err(error) = finish_graceful_tail_if_ok(
            result,
            &mut DrainTargets {
                video_filter: &mut self.pipeline.source.video_filter,
                audio_filter: &mut self.pipeline.source.audio_filter,
                video_encoder: &mut self.pipeline.video_encoder,
                audio_encoder: &mut self.pipeline.audio_encoder,
                mux: &mut self.mux,
                telemetry: &self.pipeline.telemetry,
                gpu_timing_queue: Some(&mut self.pipeline.gpu_timing_queue),
                pending_encode: Some(&mut self.pipeline.pending_encode),
                pending_audio_encode: Some(&mut self.pipeline.pending_audio_encode),
                trace_source: SOURCE_OFFLINE,
            },
            &mut EpochState {
                rebaser: &mut self.rebaser,
                audio_packet_clock: &mut self.audio_packet_clock,
                audio_samples: &mut self.audio_samples,
                video_sink_tb: &mut self.video_sink_tb,
                force_idr: &mut self.force_idr,
                video_tracker: &mut self.video_tracker,
                audio_tracker: &mut self.audio_tracker,
                generation: &mut self.generation,
                audio_presence: self.audio_presence,
            },
            self.timer.tail_cut_pts(),
            media_time_offset,
        ) {
            log::warn!(target: "media", "graceful stop tail drain failed: {error}");
        }

        // Teardown safety on both success and error exits: emit any pending
        // encode traces and drain the deferred GPU timing queue exactly once.
        self.pipeline.flush_pending_encode_traces();
        self.pipeline.force_flush_gpu_timing_queue();

        report_out.produced_ticks = self.rebaser.next_video_out();

        if let Err(error) = self.mux.write_trailer() {
            log::warn!(target: "media", "egress trailer failed: {error}");
        }
        let ledger = self.pipeline.video_encoder.video_ledger_counters();
        let pacer = self.active.pacer();
        log::info!(
            target: "media",
            "media pipeline ledger submitted={} accepted={} dropped_empty={} \
             dropped_duplicate={} dropped_stale={} expired={} pacing_sleeps={} \
             pacing_slept_ms={} pacing_behind={}",
            ledger.submitted,
            ledger.accepted,
            ledger.dropped_empty,
            ledger.dropped_duplicate,
            ledger.dropped_stale,
            ledger.expired,
            pacer.sleeps(),
            pacer.total_slept().as_millis(),
            pacer.behind_count()
        );
        self.pipeline.metrics.set_rtmp_connected(false);
        log::info!(target: "media", "media pipeline stopped");
    }
}

fn run_media_with_session<S, F>(
    resources: &mut MediaTaskResources,
    config: &RuntimeConfig,
    context: &TaskCtx,
    factory: &dyn SourceFactory,
    open: F,
    media_time_offset: i64,
    timer_clock: &MediaTimerClock,
    report_out: &mut MediaRunReport,
) -> Result<(), TaskError>
where
    S: RtmpSession,
    F: FnOnce(
        &PipelineResources,
        &RuntimeConfig,
        Arc<WriteDeadline>,
    ) -> Result<S, TaskError>,
{
    let sessions = SRT_SESSIONS.get().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "SRT session source not installed".to_owned(),
        ))
    })?;
    let cancelled = context.shutdown.shared_flag();

    let MediaTaskResources { pipeline, offline: offline_slot } = resources;
    let offline = offline_slot.as_mut().ok_or_else(|| {
        TaskError::Fatal(FatalError::Config(
            "offline demuxer missing at media run start".to_owned(),
        ))
    })?;

    let offline_descriptors = offline.stream_descriptors();
    let offline_has_video = offline_descriptors
        .iter()
        .any(|stream| stream.codec_type == strimserver_v2::ffi::av::AVMEDIA_TYPE_VIDEO);
    log::info!(
        target: "media",
        "wrappers ready: offline_video={} filter_configured={} software={}",
        offline_has_video,
        pipeline.source.video_filter.is_configured(),
        pipeline.profile.is_software()
    );

    let deadline = Arc::new(WriteDeadline::new());
    let mux = open(pipeline, config, deadline)?;
    log::info!(target: "media", "egress started url={}", config.ingest_url);

    let rebaser = begin_media_run(pipeline, offline)?;
    let mut audio_liveness = AudioLivenessTracker::new();
    audio_liveness.reset();
    let offline = factory.open_offline(offline_slot).map_err(|error| {
        TaskError::Fatal(FatalError::Config(format!(
            "offline source selection: {error}"
        )))
    })?;
    let mut active = ActiveSource::new(offline);
    active.pacer().reset();
    let video_sink_tb = pipeline.source.video_filter.sink_time_base();
    let gop_ticks = i64::from(config.video_encoder.gop())
        .saturating_mul(TIMER_TICKS_PER_SECOND / i64::from(VIDEO_FPS));
    let timer = MediaTimerRun::new(timer_clock.clone(), media_time_offset, gop_ticks);
    let mut media = MediaLoop {
        pipeline,
        mux,
        active,
        context,
        sessions,
        factory,
        cancelled,
        video_tracker: DecodeErrorTracker::new(),
        audio_tracker: DecodeErrorTracker::new(),
        audio_liveness,
        audio_stall_recoveries: MAX_AUDIO_STALL_RECOVERIES,
        audio_presence: AudioPresence::Present,
        rebaser,
        video_sink_tb,
        force_idr: true,
        audio_packet_clock: AudioPacketClock::new(),
        audio_samples: 0,
        last_video_output: 0,
        generation: 1,
        timer,
        packet_spans: Vec::new(),
        stats_last: Instant::now() - Duration::from_secs(2),
        stats_interval: Duration::from_secs(1),
    };
    let result = media.run();
    media.finish(&result, report_out, media_time_offset);
    result
}

fn finish_epoch<S: RtmpSession>(
    pipeline: &mut PipelineResources,
    mux: &mut S,
    state: &mut EpochState<'_>,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    let mut targets = DrainTargets {
        video_filter: &mut pipeline.source.video_filter,
        audio_filter: &mut pipeline.source.audio_filter,
        video_encoder: &mut pipeline.video_encoder,
        audio_encoder: &mut pipeline.audio_encoder,
        mux,
        telemetry: &pipeline.telemetry,
        gpu_timing_queue: Some(&mut pipeline.gpu_timing_queue),
        pending_encode: Some(&mut pipeline.pending_encode),
        pending_audio_encode: Some(&mut pipeline.pending_audio_encode),
        trace_source: SOURCE_OFFLINE,
    };
    drain_epoch_pipeline(&mut targets, state, cut_output_pts, media_time_offset)
}

fn drain_filtered_video_epoch<S: RtmpSession>(
    targets: &mut DrainTargets<'_, S>,
    state: &mut EpochState<'_>,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    targets
        .video_filter
        .finish()
        .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
    let mut spans = Vec::new();
    loop {
        match targets.video_filter.pull_frame() {
            Ok(Some(mut filtered)) => {
                let input =
                    rescale(filtered.pts(), *state.video_sink_tb, OUTPUT_90K).unwrap_or(0);
                let output = state.rebaser.rebase_video(input);
                if cut_output_pts
                    .is_some_and(|cut| media_time_offset.saturating_add(output) >= cut)
                {
                    break;
                }
                let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE).unwrap_or(output);
                filtered.set_pts(pts);
                apply_forced_idr(&mut filtered, state.force_idr);
                targets.video_encoder.send_frame(Some(&filtered)).map_err(|error| {
                    restartable(RestartableError::EncodeDied(error.description()))
                })?;
                let outcome = drain_encoded_limited(
                    targets.video_encoder,
                    targets.mux,
                    PacketTimestamps::video(),
                    usize::MAX,
                    DrainBoundary::None,
                    &mut spans,
                )?;
                trace_drained_spans(targets, &spans, *state.generation);
                if outcome.request_idr {
                    *state.force_idr = true;
                }
            }
            Ok(None) => break,
            Err(error) => {
                return Err(restartable(RestartableError::DecodeDied(
                    error.description(),
                )));
            }
        }
    }
    Ok(())
}

fn drain_epoch_pipeline<S: RtmpSession>(
    targets: &mut DrainTargets<'_, S>,
    state: &mut EpochState<'_>,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    drain_filtered_video_epoch(targets, state, cut_output_pts, media_time_offset)?;

    {
        let DrainTargets {
            audio_filter,
            audio_encoder,
            mux,
            telemetry,
            gpu_timing_queue,
            pending_audio_encode,
            trace_source,
            ..
        } = targets;
        audio_filter
            .finish()
            .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
        let generation = *state.generation;
        let mut spans = Vec::new();
        let synthetic_target = cut_output_pts
            .map(|cut| cut.saturating_sub(media_time_offset))
            .unwrap_or_else(|| state.rebaser.next_video_out());
        let mut synthetic_emitted = 0usize;
        loop {
            let (mut filtered, samples, synthetic) = match audio_filter.pull_frame() {
                Ok(Some(filtered)) => {
                    let samples = filtered.nb_samples().max(0) as i64;
                    (filtered, samples, false)
                }
                Ok(None) => {
                    let may_fill = state.audio_presence == AudioPresence::Absent
                        && state.rebaser.next_audio_out() < synthetic_target
                        && synthetic_emitted < MAX_SILENCE_FRAMES_PER_OBSERVATION;
                    if !may_fill {
                        break;
                    }
                    let frame =
                        SilenceGenerator::new().next_frame().map_err(|error| {
                            restartable(RestartableError::EncodeDied(error.description()))
                        })?;
                    (frame, AAC_FRAME_SAMPLES as i64, true)
                }
                Err(error) => {
                    return Err(restartable(RestartableError::DecodeDied(
                        error.description(),
                    )));
                }
            };
            let output = state.rebaser.rebase_audio(*state.audio_samples, samples);
            *state.audio_samples = state.audio_samples.saturating_add(samples);
            if cut_output_pts.is_some_and(|cut| {
                media_time_offset.saturating_add(output) >= cut
            }) {
                break;
            }
            let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                .unwrap_or(output);
            filtered.set_pts(pts);
            let mut audio_trace =
                FrameTrace::new(MEDIA_AUDIO, *trace_source, generation);
            let encode_enter_ns = trace::monotonic_ns();
            audio_encoder.send_frame(Some(&filtered)).map_err(|error| {
                restartable(RestartableError::EncodeDied(error.description()))
            })?;
            let encode_submit_exit_ns = trace::monotonic_ns();
            audio_trace.stage_mut(STAGE_ENCODE).mark(
                encode_enter_ns,
                encode_submit_exit_ns,
            );
            let packet_pts = state.audio_packet_clock.next_out().max(pts);
            let mut submit_only_trace = Some(audio_trace);
            if let Some(pending) = pending_audio_encode.as_deref_mut() {
                if let Some(trace) = submit_only_trace.take() {
                    stash_pending_audio(pending, telemetry, packet_pts, trace);
                }
            }
            let outcome = drain_encoded_limited(
                *audio_encoder,
                *mux,
                PacketTimestamps::audio(state.audio_packet_clock, pts, samples),
                usize::MAX,
                DrainBoundary::None,
                &mut spans,
            )?;
            if let Some(trace) = submit_only_trace.take() {
                if outcome.packets_written == 0 {
                    telemetry.record(trace);
                }
            }
            let mut unused_video_pending = BTreeMap::new();
            let mut fallback_audio_pending = BTreeMap::new();
            let pending_audio = match pending_audio_encode.as_deref_mut() {
                Some(pending) => pending,
                None => &mut fallback_audio_pending,
            };
            attribute_packet_spans_split(
                &spans,
                &mut unused_video_pending,
                Some(pending_audio),
                *trace_source,
                generation,
                |pending| {
                    route_pending_trace(
                        pending,
                        telemetry,
                        gpu_timing_queue.as_deref_mut(),
                    )
                },
            );
            if synthetic {
                synthetic_emitted += 1;
            }
        }
    }

    flush_target_pending(targets);

    Ok(())
}

fn finish_graceful_tail_if_ok<S: RtmpSession>(
    result: &Result<(), TaskError>,
    targets: &mut DrainTargets<'_, S>,
    state: &mut EpochState<'_>,
    cut_output_pts: Option<i64>,
    media_time_offset: i64,
) -> Result<(), TaskError> {
    if result.is_err() {
        return Ok(());
    }

    drain_epoch_pipeline(targets, state, cut_output_pts, media_time_offset)?;

    let video_boundary = if cut_output_pts.is_some() {
        DrainBoundary::StopAtNextKeyframe
    } else {
        DrainBoundary::None
    };
    let mut spans = Vec::new();
    drain_encoder_tail(
        targets.video_encoder,
        targets.mux,
        PacketTimestamps::video(),
        "video",
        video_boundary,
        &mut spans,
    )?;
    trace_drained_spans(targets, &spans, *state.generation);

    let audio_tail_pts = state.audio_packet_clock.next_out();
    let mut spans = Vec::new();
    drain_encoder_tail(
        targets.audio_encoder,
        targets.mux,
        PacketTimestamps::audio(
            state.audio_packet_clock,
            audio_tail_pts,
            AUDIO_TAIL_FRAME_SAMPLES,
        ),
        "audio",
        DrainBoundary::None,
        &mut spans,
    )?;
    trace_drained_spans(targets, &spans, *state.generation);
    flush_target_pending(targets);
    Ok(())
}

fn drain_encoder_tail<S: RtmpSession>(
    encoder: &mut Encoder,
    mux: &mut S,
    clock: PacketTimestamps<'_>,
    stream: &'static str,
    boundary: DrainBoundary,
    spans: &mut Vec<PacketSpan>,
) -> Result<(), TaskError> {
    if !encoder.advertises_encoder_flush() {
        log::info!(
            target: "media",
            "graceful stop: {stream} encoder does not advertise AV_CODEC_CAP_ENCODER_FLUSH; skipping tail drain"
        );
        return Ok(());
    }
    encoder.send_frame(None).map_err(|error| {
        restartable(RestartableError::EncodeDied(error.description()))
    })?;
    drain_encoded_limited(encoder, mux, clock, MAX_TAIL_PACKETS, boundary, spans)?;
    log::info!(target: "media", "graceful stop: {stream} encoder tail drained");
    Ok(())
}

fn flush_pending_map<T, F: FnMut(T)>(pending: &mut BTreeMap<i64, T>, mut emit: F) {
    for (_, trace) in std::mem::take(pending) {
        emit(trace);
    }
}

fn stash_pending_audio(
    pending: &mut BTreeMap<i64, FrameTrace>,
    telemetry: &strimserver_v2::telemetry::TelemetryHandle,
    packet_pts: i64,
    trace: FrameTrace,
) {
    if pending.len() >= MAX_PENDING_ENCODE_TRACES {
        if let Some((_, oldest)) = pending.pop_first() {
            telemetry.record(oldest);
        }
    }
    pending.insert(packet_pts, trace);
}

#[derive(Clone, Copy, Debug, Default)]
struct PacketSpan {
    receive_enter_ns: u64,
    receive_exit_ns: u64,
    write_enter_ns: u64,
    write_exit_ns: u64,
    pts: i64,
    dts: i64,
    size: u64,
    keyframe: bool,
    stream: u8,
}

fn apply_packet_output(trace: &mut FrameTrace, span: &PacketSpan) {
    trace.stage_mut(STAGE_MUX).mark(span.write_enter_ns, span.write_exit_ns);
    trace.stages[STAGE_MUX].bytes = span.size;
    trace.stage_mut(STAGE_RTMP).mark(span.write_enter_ns, span.write_exit_ns);
    trace.stages[STAGE_RTMP].bytes = span.size;
    trace.out_bytes = span.size;
    trace.out_stream_index = if span.stream == MEDIA_AUDIO { 1 } else { 0 };
    trace.media = span.stream;
    trace.keyframe = u8::from(span.keyframe);
    trace.pts_us = span.pts;
    trace.dts_us = span.dts;
}

fn standalone_packet_trace(span: &PacketSpan, source: u8, generation: u64) -> FrameTrace {
    let mut trace = FrameTrace::new(span.stream, source, generation);
    trace
        .stage_mut(STAGE_ENCODE)
        .mark(span.receive_enter_ns, span.receive_exit_ns);
    trace.stages[STAGE_ENCODE].wait_ns = span
        .receive_exit_ns
        .saturating_sub(span.receive_enter_ns);
    trace
}

fn route_pending_trace(
    pending: PendingTrace,
    telemetry: &strimserver_v2::telemetry::TelemetryHandle,
    gpu_timing_queue: Option<&mut GpuTimingQueue>,
) {
    match gpu_timing_queue {
        Some(queue) if pending.has_gpu_events() => {
            queue.push(pending, trace::monotonic_ns(), &mut |trace| {
                telemetry.record(trace)
            });
        }
        _ => telemetry.record(pending.finish()),
    }
}

fn attribute_span(
    span: &PacketSpan,
    matched: Option<PendingTrace>,
    source: u8,
    generation: u64,
) -> PendingTrace {
    let mut pending = match matched {
        Some(mut pending) => {
            let encode_enter = pending.stages[STAGE_ENCODE].enter_ns;
            pending
                .stage_mut(STAGE_ENCODE)
                .mark(encode_enter, span.receive_exit_ns);
            pending.stages[STAGE_ENCODE].wait_ns = span
                .receive_exit_ns
                .saturating_sub(span.receive_enter_ns);
            pending
        }
        None => PendingTrace::new(standalone_packet_trace(span, source, generation)),
    };
    apply_packet_output(&mut pending, span);
    pending
}

fn attribute_packet_spans_split<F: FnMut(PendingTrace)>(
    spans: &[PacketSpan],
    pending_video: &mut BTreeMap<i64, PendingTrace>,
    mut pending_audio: Option<&mut BTreeMap<i64, FrameTrace>>,
    source: u8,
    generation: u64,
    mut emit: F,
) {
    for span in spans {
        if span.stream == MEDIA_AUDIO {
            let matched = pending_audio
                .as_deref_mut()
                .and_then(|audio| audio.remove(&span.pts))
                .map(PendingTrace::new);
            emit(attribute_span(span, matched, source, generation));
        } else {
            let matched = pending_video.remove(&span.pts);
            emit(attribute_span(span, matched, source, generation));
        }
    }
}

fn attribute_audio_spans<F: FnMut(PendingTrace)>(
    spans: &[PacketSpan],
    pending_audio: &mut BTreeMap<i64, FrameTrace>,
    source: u8,
    generation: u64,
    mut emit: F,
) {
    for span in spans {
        let matched = pending_audio.remove(&span.pts).map(PendingTrace::new);
        emit(attribute_span(span, matched, source, generation));
    }
}

fn trace_drained_spans<S>(
    targets: &mut DrainTargets<'_, S>,
    spans: &[PacketSpan],
    generation: u64,
) {
    let telemetry = targets.telemetry.clone();
    let mut gpu_timing_queue = targets.gpu_timing_queue.as_deref_mut();
    let source = targets.trace_source;
    let mut fallback_video = BTreeMap::new();
    let mut fallback_audio = BTreeMap::new();
    let pending_video = match targets.pending_encode.as_deref_mut() {
        Some(pending) => pending,
        None => &mut fallback_video,
    };
    let pending_audio = match targets.pending_audio_encode.as_deref_mut() {
        Some(pending) => pending,
        None => &mut fallback_audio,
    };
    attribute_packet_spans_split(
        spans,
        pending_video,
        Some(pending_audio),
        source,
        generation,
        |pending| {
            route_pending_trace(
                pending,
                &telemetry,
                gpu_timing_queue.as_deref_mut(),
            )
        },
    );
}

fn flush_target_pending<S>(targets: &mut DrainTargets<'_, S>) {
    let telemetry = targets.telemetry.clone();
    let DrainTargets {
        gpu_timing_queue,
        pending_encode,
        pending_audio_encode,
        ..
    } = targets;
    if let Some(pending) = pending_encode.as_deref_mut() {
        flush_pending_map(pending, |pending| {
            route_pending_trace(
                pending,
                &telemetry,
                gpu_timing_queue.as_deref_mut(),
            )
        });
    }
    if let Some(pending) = pending_audio_encode.as_deref_mut() {
        flush_pending_map(pending, |trace| telemetry.record(trace));
    }
}

fn trace_base(
    timing: PacketTiming,
    media: u8,
    source: u8,
    generation: u64,
    packet: &Packet,
) -> FrameTrace {
    let mut trace = FrameTrace::new(media, source, generation);
    trace.pts_us = packet.pts();
    trace.dts_us = packet.dts();
    trace.keyframe = u8::from(packet.is_key());
    if timing.read_exit_ns != 0 {
        let srt = trace.stage_mut(STAGE_SRT);
        srt.mark(timing.srt_enter_ns, timing.srt_exit_ns);
        srt.bytes = timing.srt_bytes;
        srt.wait_ns = timing.srt_wait_ns;
        let demux = trace.stage_mut(STAGE_DEMUX);
        demux.mark(timing.read_enter_ns, timing.read_exit_ns);
        demux.bytes = packet.size() as u64;
    }
    trace
}

fn trace_source_id(source: SourceId) -> u8 {
    match source {
        SourceId::Live => SOURCE_LIVE,
        SourceId::Offline => SOURCE_OFFLINE,
    }
}

pub(crate) fn apply_forced_idr(frame: &mut Frame, force_idr: &mut bool) {
    if *force_idr {
        frame.set_picture_type(AV_PICTURE_TYPE_I);
        frame.set_key(true);
        *force_idr = false;
    }
}

enum FrameEmit {
    Continue,
    StopPacket,
    AtBoundary,
}

#[derive(Clone, Copy)]
struct DecodeSpan {
    enter_ns: u64,
    exit_ns: u64,
}

fn tolerate_audio_decode_error(
    tracker: &mut DecodeErrorTracker,
    media_time_us: i64,
    operation: &str,
    detail: &str,
) -> Result<(), TaskError> {
    match tracker.record_error(media_time_us) {
        DecodeAction::Continue => {
            strimserver_v2::logging::log_tolerated_warn(
                "media",
                format_args!("tolerating recoverable audio {operation} error: {detail}"),
            );
            Ok(())
        }
        DecodeAction::Restart => Err(restartable(RestartableError::DecodeDied(
            format!("audio {operation} error window exceeded: {detail}"),
        ))),
    }
}

enum PacketTimestamps<'a> {
    Video,
    Audio {
        clock: &'a mut AudioPacketClock,
        frame_pts: i64,
        frame_duration: i64,
    },
}

impl<'a> PacketTimestamps<'a> {
    fn video() -> Self {
        Self::Video
    }

    fn audio(clock: &'a mut AudioPacketClock, frame_pts: i64, frame_duration: i64) -> Self {
        Self::Audio {
            clock,
            frame_pts,
            frame_duration,
        }
    }

    fn stream(&self) -> StreamKind {
        match self {
            Self::Video => StreamKind::Video,
            Self::Audio { .. } => StreamKind::Audio,
        }
    }

    fn apply(&mut self, encoded: &mut EncodedPacket) {
        let Self::Audio {
            clock,
            frame_pts,
            frame_duration,
        } = self
        else {
            return;
        };
        let timestamp = clock.stamp(*frame_pts, *frame_duration);
        encoded.set_dts(timestamp);
        encoded.set_pts(timestamp);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct EncodedDrainOutcome {
    request_idr: bool,
    boundary_keyframe: bool,
    packets_written: u64,
    bytes_written: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DrainBoundary {
    #[default]
    None,
    StopAtNextKeyframe,
}

trait EncodedPacketSource {
    fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError>;
    fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision;
    fn fill_video_dts(&mut self, pts: i64) -> Option<i64>;
    fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger>;
}

impl EncodedPacketSource for Encoder {
    fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError> {
        self.receive_packet()
    }

    fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision {
        self.classify_video_packet(pts, size, is_key)
    }

    fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
        Encoder::fill_video_dts(self, pts)
    }

    fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
        self.video_ledger_mut()
    }
}

#[cfg(test)]
fn drain_encoded<S: RtmpSession, P: EncodedPacketSource>(
    source: &mut P,
    mux: &mut S,
    clock: PacketTimestamps<'_>,
) -> Result<EncodedDrainOutcome, TaskError> {
    let mut spans = Vec::new();
    drain_encoded_limited(
        source,
        mux,
        clock,
        usize::MAX,
        DrainBoundary::None,
        &mut spans,
    )
}

fn drain_encoded_limited<S: RtmpSession, P: EncodedPacketSource>(
    source: &mut P,
    mux: &mut S,
    mut clock: PacketTimestamps<'_>,
    max_packets: usize,
    boundary: DrainBoundary,
    spans: &mut Vec<PacketSpan>,
) -> Result<EncodedDrainOutcome, TaskError> {
    let kind = clock.stream();
    let mut outcome = EncodedDrainOutcome::default();
    let mut processed = 0usize;
    spans.clear();
    loop {
        if processed >= max_packets {
            return Ok(outcome);
        }
        let receive_enter_ns = trace::monotonic_ns();
        let packet = match source.receive_encoded() {
            Ok(Some(packet)) => packet,
            Ok(None) => return Ok(outcome),
            Err(error) => {
                return Err(restartable(RestartableError::EncodeDied(
                    error.description(),
                )));
            }
        };
        let receive_exit_ns = trace::monotonic_ns();
        processed += 1;
        let dts = packet.dts();
        let pts = packet.pts();
        let duration = packet.duration();
        let size = packet.size();
        let is_key = packet.is_key();

        if kind == StreamKind::Video
            && boundary == DrainBoundary::StopAtNextKeyframe
            && is_key
        {
            outcome.boundary_keyframe = true;
            return Ok(outcome);
        }

        if kind == StreamKind::Video {
            match source.classify_video(pts, size, is_key) {
                LedgerDecision::Accept => {}
                LedgerDecision::Drop(reason) => {
                    let mut desync = false;
                    if let Some(ledger) = source.video_ledger_mut() {
                        if reason == DropReason::StaleOrUnknown {
                            desync = ledger.note_unknown_nonempty_drop();
                        }
                        if ledger.take_drop_log_permit() {
                            let counters = ledger.counters();
                            let bounds = ledger.outstanding_bounds();
                            log::error!(
                                target: "media",
                                "dropped video packet pts={pts} encoder_dts={dts} size={size} \
                                 key={is_key} reason={} outstanding={} min={:?} max={:?} \
                                 submitted={} accepted={}",
                                reason.label(),
                                ledger.outstanding_len(),
                                bounds.map(|bound| bound.0),
                                bounds.map(|bound| bound.1),
                                counters.submitted,
                                counters.accepted
                            );
                        }
                    }
                    if reason.is_non_empty() {
                        outcome.request_idr = true;
                    }
                    if desync {
                        return Err(restartable(RestartableError::EncodeDied(format!(
                            "encoder timestamp desync: more than 8 non-empty video \
                             packets inside the last 600 accepted packets had no \
                             submitted PTS (latest pts={pts} encoder_dts={dts} \
                             size={size})"
                        ))));
                    }
                    continue;
                }
            }
        }

        let mut encoded = EncodedPacket::new(packet, kind, dts, pts, duration);
        clock.apply(&mut encoded);
        if kind == StreamKind::Video {
            if let Some(generated) = source.fill_video_dts(encoded.pts()) {
                encoded.set_dts(generated);
            }
            if let Some(ledger) = source.video_ledger_mut() {
                if let Err(violation) =
                    ledger.accept_written_dts(encoded.dts(), encoded.pts())
                {
                    return Err(restartable(RestartableError::EncodeDied(format!(
                        "video timestamp invariant failed: dts={} pts={} \
                         previous_dts={:?}",
                        violation.dts, violation.pts, violation.previous_dts
                    ))));
                }
            }
        }
        let write_enter_ns = trace::monotonic_ns();
        mux.write_packet(&mut encoded).map_err(|error| {
            restartable(RestartableError::RtmpDisconnect(error.to_string()))
        })?;
        let write_exit_ns = trace::monotonic_ns();
        outcome.packets_written += 1;
        outcome.bytes_written = outcome.bytes_written.saturating_add(size as u64);
        spans.push(PacketSpan {
            receive_enter_ns,
            receive_exit_ns,
            write_enter_ns,
            write_exit_ns,
            pts: encoded.pts(),
            dts: encoded.dts(),
            size: size.max(0) as u64,
            keyframe: is_key,
            stream: if kind == StreamKind::Audio {
                MEDIA_AUDIO
            } else {
                MEDIA_VIDEO
            },
        });
    }
}

fn open_session(
    resources: &PipelineResources,
    config: &RuntimeConfig,
    deadline: Arc<WriteDeadline>,
) -> Result<RtmpMuxer, TaskError> {
    let mut mux = RtmpMuxer::open_with_flv_and_stall(
        &config.ingest_url.url(),
        deadline.clone(),
        config.mux_config.flv,
        config.mux_config.write_stall,
    )
    .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.add_video_stream(&resources.video_encoder)
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.add_audio_stream(&resources.audio_encoder)
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.set_metrics(resources.metrics.clone());
    mux.write_header()
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    resources.metrics.set_rtmp_connected(true);
    Ok(mux)
}

fn restartable(error: RestartableError) -> TaskError {
    TaskError::Restartable(error)
}

struct MediaShutdownHooks<'a> {
    token: &'a mut Option<ShutdownToken>,
    task: &'a mut Option<JoinHandle<()>>,
    exit_rx: &'a Receiver<TaskOutcome>,
    generation: u64,
    joined: bool,
    detached: bool,
}

impl DrainHooks for MediaShutdownHooks<'_> {
    fn stop_producers(&mut self) {
        if let Some(token) = self.token.as_ref() {
            token.request_stop();
        }
    }
    fn send_eos(&mut self) {}
    fn drain_filter(&mut self) {}
    fn drain_encoders(&mut self) {}
    fn drain_mux(&mut self) {}
    fn publish_desired_stopped(&mut self) {}

    fn join(&mut self, stage: JoinStage, timeout: Duration) -> DrainOutcome {
        if stage != JoinStage::Mux {
            return DrainOutcome::Joined;
        }
        if self.detached {
            return DrainOutcome::Detached;
        }
        if self.joined {
            return DrainOutcome::NotRunning;
        }
        let Some(handle) = self.task.take() else {
            self.joined = true;
            return DrainOutcome::NotRunning;
        };
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.exit_rx.recv_timeout(remaining) {
                Ok(outcome) if outcome.generation != self.generation => continue,
                Ok(_) => {
                    self.joined = true;
                    return match handle.join() {
                        Ok(()) => DrainOutcome::Joined,
                        Err(_) => DrainOutcome::Panicked,
                    };
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.joined = true;
                    return match handle.join() {
                        Ok(()) => DrainOutcome::Disconnected,
                        Err(_) => DrainOutcome::Panicked,
                    };
                }
                Err(RecvTimeoutError::Timeout) => {
                    *self.task = Some(handle);
                    return DrainOutcome::Timeout;
                }
            }
        }
    }

    fn force_unblock(&mut self, _stage: JoinStage) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
        self.task.take();
        self.joined = true;
        self.detached = true;
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinCompletion {
    Joined,
    TimedOut,
    Disconnected,
}

#[cfg(test)]
pub(crate) fn await_completion(receiver: &Receiver<()>, timeout: Duration) -> JoinCompletion {
    match receiver.recv_timeout(timeout) {
        Ok(()) => JoinCompletion::Joined,
        Err(RecvTimeoutError::Timeout) => JoinCompletion::TimedOut,
        Err(RecvTimeoutError::Disconnected) => JoinCompletion::Disconnected,
    }
}

#[cfg(test)]
#[path = "runtime_test.rs"]
mod runtime_test;
