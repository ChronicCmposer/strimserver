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
use strimserver_v2::media::sei::ObsSei;
use strimserver_v2::media::output_timeline::{AudioPacketClock, OutputTimeline, OUTPUT_TIME_BASE};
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


mod drain;
mod media_loop;
mod media_run;
mod pipeline;
mod segment;
mod supervisor;
mod timer;
mod trace_support;

use drain::*;
use media_loop::*;
use pipeline::*;
use segment::*;
#[cfg(test)]
use supervisor::*;
use timer::{MediaTimerRun, VideoGate};
use trace_support::*;

#[cfg(test)]
pub(crate) use pipeline::{
    apply_nvenc_options, apply_video_codec_flags, canvas_size, hardware_sw_format,
};
#[cfg(test)]
pub(crate) use pipeline::{selected_decoder, selected_video_encoder, software_build};
#[cfg(test)]
pub(crate) use drain::{await_completion, JoinCompletion};
#[cfg(test)]
pub(crate) use trace_support::apply_forced_idr;
pub(crate) use supervisor::MediaRuntime;

fn install_runtime_config(config: RuntimeConfig) -> Result<(), String> {
    RUNTIME_CONFIG
        .set(config)
        .map_err(|_| "media runtime already installed".to_owned())
}

#[cfg(test)]
#[path = "runtime_test.rs"]
mod runtime_test;
