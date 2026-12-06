//! MPEG-TS demux orchestration: stream selection, the codec gate, packet
//! routing, and the `Discard`/`Pipeline` ingest modes (§5.2–§5.3, §4.2).
//!
//! The concrete `AVFormatContext` lives in a safe `InputDemuxer` wrapper (the
//! libav FFI owner). This module never touches a raw pointer: it receives
//! already-owned [`Packet`] values from a [`DemuxSource`], applies the HEVC
//! gate learned from `AVCodecParameters`, and either drops them (egress
//! stopped) or pushes them onto the bounded demux queues (egress running).
//!
//! Bounded channels use `std::sync::mpsc::sync_channel(16)`: a full queue
//! blocks the demuxer in `Pipeline` mode, which slows SRT reads and lets
//! libsrt drop in its own latency buffer (§5.3/§5.14). In `Discard` mode the
//! validated packet is dropped in-thread and never blocks.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

use core::ffi::c_int;

use crate::ffi::av::{
    AV_CODEC_ID_AAC, AV_CODEC_ID_H264, AV_CODEC_ID_HEVC, AVMEDIA_TYPE_AUDIO,
    AVMEDIA_TYPE_VIDEO,
};
use crate::media::av::Packet;
use crate::media::patpmt::{ProbeError, ProgramInfo};

/// Per-stream demux queue capacity (`thread_queue_size 16`, §4.4).
pub const DEMUX_QUEUE_CAPACITY: usize = 16;
/// Size of the custom AVIO read buffer (§5.2).
pub const AVIO_BUFFER_BYTES: usize = 64 * 1024;

/// How a live ingest session handles validated packets (§4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestMode {
    /// Egress is stopped: validate and drop, never enqueue, never block.
    Discard,
    /// Egress is running: push to the bounded demux queues (backpressure).
    Pipeline,
}

impl IngestMode {
    pub fn as_str(self) -> &'static str {
        match self {
            IngestMode::Discard => "discard",
            IngestMode::Pipeline => "pipeline",
        }
    }

    /// True when packets should be forwarded to consumers.
    pub fn emits(self) -> bool {
        self == IngestMode::Pipeline
    }
}

impl Default for IngestMode {
    fn default() -> Self {
        // Startup is always egress-stopped until the operator starts egress.
        IngestMode::Discard
    }
}

/// Which selected stream a packet belongs to. Packets from other elementary
/// streams are classified as [`PacketKind::Other`] and dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    Video,
    Audio,
    Other,
}

/// A demuxed packet tagged with its selected stream kind.
///
/// The tagging happens in the FFI demux wrapper, which is the only layer that
/// sees `AVPacket::stream_index`; task code never reads struct fields.
pub struct DemuxedPacket {
    pub kind: PacketKind,
    pub packet: Packet,
}

impl DemuxedPacket {
    pub fn new(kind: PacketKind, packet: Packet) -> Self {
        Self { kind, packet }
    }
}

/// The libav-backed source the router drives.
///
/// Returning `Ok(None)` means end of stream. A non-EOF libav read failure is
/// surfaced as [`DemuxError::ReadFailed`] so the session can fail closed.
pub trait DemuxSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;
}

/// Owning send half of the two demux queues.
pub struct DemuxChannels {
    pub video: SyncSender<Packet>,
    pub audio: SyncSender<Packet>,
}

/// Receiving half handed to `live-decode` and the audio parser.
pub struct DemuxReceivers {
    pub video: Receiver<Packet>,
    pub audio: Receiver<Packet>,
}

/// Create the bounded demux channels (§4.4: capacity 16 per stream).
pub fn bounded_channels() -> (DemuxChannels, DemuxReceivers) {
    let (video_tx, video_rx) = sync_channel(DEMUX_QUEUE_CAPACITY);
    let (audio_tx, audio_rx) = sync_channel(DEMUX_QUEUE_CAPACITY);
    (
        DemuxChannels {
            video: video_tx,
            audio: audio_tx,
        },
        DemuxReceivers {
            video: video_rx,
            audio: audio_rx,
        },
    )
}

/// What happened to one packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Enqueued for a consumer (Pipeline mode).
    Enqueued,
    /// Validated then discarded (Discard mode, or an unselected stream).
    Dropped,
}

/// Counters the demux loop publishes to the metrics layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DemuxStats {
    pub packets: u64,
    pub video_packets: u64,
    pub audio_packets: u64,
    pub unselected_packets: u64,
    pub discarded_packets: u64,
}

/// Why the demux loop ended or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DemuxError {
    /// The PAT/PMT pre-parse failed closed.
    Probe(ProbeError),
    /// `find_stream_info` produced no video stream.
    NoVideoStream,
    /// The selected video stream's `codec_id` is not HEVC (`reason="codec"`).
    UnsupportedVideoCodec { codec_id: c_int },
    /// The selected audio stream is not AAC (`reason="codec"`). The output
    /// encoder is always `aac`, so AC-3/LATM/MPEG audio must be rejected before
    /// the decoder is opened.
    UnsupportedAudioCodec { codec_id: c_int },
    /// A libav read failed with this negative `AVERROR_*`/errno code.
    ReadFailed { code: c_int },
    /// A consumer queue was closed (receiver dropped).
    ConsumerGone,
}

impl DemuxError {
    /// Metric reason for `strimserver_srt_rejected_total`, or `None` when this
    /// is a session-end/transport failure rather than an ingest rejection.
    pub fn metric_reason(&self) -> Option<&'static str> {
        match self {
            DemuxError::Probe(_) => Some("probe"),
            DemuxError::UnsupportedVideoCodec { .. }
            | DemuxError::UnsupportedAudioCodec { .. } => Some("codec"),
            DemuxError::NoVideoStream => Some("codec"),
            DemuxError::ReadFailed { .. } | DemuxError::ConsumerGone => None,
        }
    }

    /// Human-readable `not-ready` reason for logs.
    pub fn message(&self) -> String {
        match self {
            DemuxError::Probe(error) => error.message(),
            DemuxError::NoVideoStream => "no video stream after find_stream_info".to_string(),
            DemuxError::UnsupportedVideoCodec { codec_id } => format!(
                "unsupported video codec {} (expected HEVC)",
                codec_name(*codec_id)
            ),
            DemuxError::UnsupportedAudioCodec { codec_id } => format!(
                "unsupported audio codec {} (expected AAC)",
                codec_name(*codec_id)
            ),
            DemuxError::ReadFailed { code } => format!("av_read_frame failed: {code}"),
            DemuxError::ConsumerGone => "demux consumer queue closed".to_string(),
        }
    }
}

impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DemuxError {}

impl From<ProbeError> for DemuxError {
    fn from(value: ProbeError) -> Self {
        DemuxError::Probe(value)
    }
}

/// One stream advertised by `AVFormatContext` after `find_stream_info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamDescriptor {
    pub index: usize,
    /// Elementary stream PID from the PMT (`None` when the source is not MPEG-TS).
    pub pid: Option<u16>,
    /// `AVMediaType` value.
    pub codec_type: c_int,
    /// `AVCodecID` value.
    pub codec_id: c_int,
}

/// The streams the pipeline maps (`-map 0:v:0`, `-map 0:a:0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedStreams {
    pub video_index: usize,
    pub audio_index: Option<usize>,
}

/// Select the first video and first audio streams and enforce the codec gate.
///
/// A missing audio track is allowed; a missing video track or a non-HEVC video
/// codec is a fail-closed rejection. Multiple audio tracks: first only (R32).
pub fn select_streams(streams: &[StreamDescriptor]) -> Result<SelectedStreams, DemuxError> {
    let video = streams
        .iter()
        .find(|stream| stream.codec_type == AVMEDIA_TYPE_VIDEO)
        .ok_or(DemuxError::NoVideoStream)?;

    if !is_hevc(video.codec_id) {
        return Err(DemuxError::UnsupportedVideoCodec {
            codec_id: video.codec_id,
        });
    }

    let audio = streams
        .iter()
        .find(|stream| stream.codec_type == AVMEDIA_TYPE_AUDIO);
    if let Some(audio) = audio {
        if !is_aac(audio.codec_id) {
            return Err(DemuxError::UnsupportedAudioCodec {
                codec_id: audio.codec_id,
            });
        }
    }
    let audio_index = audio.map(|stream| stream.index);

    Ok(SelectedStreams {
        video_index: video.index,
        audio_index,
    })
}

/// True when `codec_id` is `AV_CODEC_ID_HEVC`.
pub fn is_hevc(codec_id: c_int) -> bool {
    codec_id == AV_CODEC_ID_HEVC
}

/// True when `codec_id` is `AV_CODEC_ID_AAC` (ADTS or raw; MAJ-08).
pub fn is_aac(codec_id: c_int) -> bool {
    codec_id == AV_CODEC_ID_AAC
}

/// Confirm that the PMT-derived program and the demuxed selection agree.
///
/// The PMT scanner learns elementary PIDs before libavformat runs; libavformat
/// reports stream `index` values after. `streams` is the PID↔index map: each
/// descriptor carries both, so this compares the selected streams' actual PIDs
/// against the PMT rather than trusting the HEVC flag alone. A mismatch (or a
/// missing audio track on either side) is a disagreement.
pub fn program_matches_selection(
    program: &ProgramInfo,
    streams: &[StreamDescriptor],
    selected: &SelectedStreams,
) -> bool {
    if !program.video_is_hevc() {
        return false;
    }

    let video_pid = streams
        .iter()
        .find(|stream| {
            stream.index == selected.video_index && stream.codec_type == AVMEDIA_TYPE_VIDEO
        })
        .and_then(|stream| stream.pid);
    if video_pid != Some(program.video_pid) {
        return false;
    }

    match (selected.audio_index, program.audio.as_ref()) {
        (None, None) => true,
        (Some(index), Some(audio)) => {
            let audio_pid = streams
                .iter()
                .find(|stream| {
                    stream.index == index && stream.codec_type == AVMEDIA_TYPE_AUDIO
                })
                .and_then(|stream| stream.pid);
            audio_pid == Some(audio.pid)
        }
        // One side advertises audio and the other does not: the PMT and the
        // demuxed selection disagree.
        _ => false,
    }
}

/// Static codec names for error text. Avoids a libav call from task code and
/// keeps the error formatting allocation-only.
pub fn codec_name(codec_id: c_int) -> String {
    match codec_id {
        AV_CODEC_ID_HEVC => "hevc".to_string(),
        AV_CODEC_ID_H264 => "h264".to_string(),
        2 => "mpeg2video".to_string(),
        225 => "av1".to_string(),
        other => format!("codec_id {other}"),
    }
}

/// Routes demuxed packets to the bounded consumer queues.
pub struct DemuxRouter {
    mode: IngestMode,
    channels: DemuxChannels,
    stats: DemuxStats,
}

impl DemuxRouter {
    pub fn new(mode: IngestMode, channels: DemuxChannels) -> Self {
        Self {
            mode,
            channels,
            stats: DemuxStats::default(),
        }
    }

    /// Flip between `Discard` and `Pipeline` without reconnecting the socket
    /// (§4.2): egress start/stop calls this on the live session.
    pub fn set_mode(&mut self, mode: IngestMode) {
        self.mode = mode;
    }

    pub fn mode(&self) -> IngestMode {
        self.mode
    }

    pub fn stats(&self) -> DemuxStats {
        self.stats
    }

    /// Route one packet according to the current mode.
    ///
    /// In `Pipeline` mode this blocks when the consumer queue is full, applying
    /// intentional backpressure. In `Discard` mode it never blocks.
    pub fn dispatch(&mut self, item: DemuxedPacket) -> Result<DispatchOutcome, DemuxError> {
        self.stats.packets = self.stats.packets.saturating_add(1);

        if !self.mode.emits() {
            self.stats.discarded_packets = self.stats.discarded_packets.saturating_add(1);
            return Ok(DispatchOutcome::Dropped);
        }

        match item.kind {
            PacketKind::Video => {
                self.channels
                    .video
                    .send(item.packet)
                    .map_err(|_| DemuxError::ConsumerGone)?;
                self.stats.video_packets = self.stats.video_packets.saturating_add(1);
                Ok(DispatchOutcome::Enqueued)
            }
            PacketKind::Audio => {
                self.channels
                    .audio
                    .send(item.packet)
                    .map_err(|_| DemuxError::ConsumerGone)?;
                self.stats.audio_packets = self.stats.audio_packets.saturating_add(1);
                Ok(DispatchOutcome::Enqueued)
            }
            PacketKind::Other => {
                self.stats.unselected_packets = self.stats.unselected_packets.saturating_add(1);
                Ok(DispatchOutcome::Dropped)
            }
        }
    }

    /// Drive `source` until cancellation or end of stream.
    ///
    /// The cancellation flag is checked before every read; the SRT read itself
    /// is bounded by `SRTO_RCVTIMEO` and the AVIO interrupt callback.
    pub fn run<S: DemuxSource>(
        &mut self,
        source: &mut S,
        cancelled: &AtomicBool,
    ) -> Result<(), DemuxError> {
        while !cancelled.load(Ordering::Acquire) {
            match source.next_packet()? {
                Some(item) => {
                    self.dispatch(item)?;
                }
                None => return Ok(()),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::av::{AV_CODEC_ID_AAC, AV_CODEC_ID_AC3, AV_CODEC_ID_HEVC, AV_CODEC_ID_MP2};

    const VIDEO: StreamDescriptor = StreamDescriptor {
        index: 0,
        pid: None,
        codec_type: AVMEDIA_TYPE_VIDEO,
        codec_id: AV_CODEC_ID_HEVC,
    };

    fn audio(codec_id: c_int) -> StreamDescriptor {
        StreamDescriptor {
            index: 1,
            pid: None,
            codec_type: AVMEDIA_TYPE_AUDIO,
            codec_id,
        }
    }

    /// Production selector (not `parse_pat_pmt`): AAC is accepted, AC-3/MPEG
    /// audio is rejected before `Decoder::new("aac")` (D-01/MAJ-08).
    #[test]
    fn select_streams_accepts_aac_and_rejects_non_aac_with_reason_codec() {
        let selected = select_streams(&[VIDEO, audio(AV_CODEC_ID_AAC)])
            .expect("ADTS/raw AAC must be accepted");
        assert_eq!(selected.audio_index, Some(1));

        for codec in [AV_CODEC_ID_AC3, AV_CODEC_ID_MP2, 0x11] {
            let error = select_streams(&[VIDEO, audio(codec)])
                .expect_err("non-AAC audio must be rejected");
            assert_eq!(
                error,
                DemuxError::UnsupportedAudioCodec { codec_id: codec }
            );
            assert_eq!(error.metric_reason(), Some("codec"));
        }
    }

    #[test]
    fn missing_audio_is_allowed_but_non_hevc_video_is_not() {
        let selected = select_streams(&[VIDEO]).expect("video-only source is allowed");
        assert_eq!(selected.audio_index, None);

        let not_hevc = StreamDescriptor {
            codec_id: AV_CODEC_ID_AAC,
            ..VIDEO
        };
        assert_eq!(
            select_streams(&[not_hevc]),
            Err(DemuxError::UnsupportedVideoCodec {
                codec_id: AV_CODEC_ID_AAC
            })
        );
    }
}
