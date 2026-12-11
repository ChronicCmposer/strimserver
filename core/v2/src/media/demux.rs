//! MPEG-TS demux orchestration: stream selection, the codec gate, and
//! validate-and-discard packet counting (§5.2–§5.3, §4.2).
//!
//! The concrete `AVFormatContext` lives in a safe `InputDemuxer` wrapper (the
//! libav FFI owner). This module never touches a raw pointer: it receives
//! already-owned [`Packet`] values from a [`DemuxSource`], applies the HEVC
//! gate learned from `AVCodecParameters`, and drops every accepted packet
//! in-thread. There is no per-stage queue and no `Pipeline` routing; the
//! single media thread reads the demuxer directly.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use core::ffi::c_int;

use crate::ffi::av::{
    AV_CODEC_ID_AAC, AV_CODEC_ID_H264, AV_CODEC_ID_HEVC, AVMEDIA_TYPE_AUDIO,
    AVMEDIA_TYPE_VIDEO,
};
use crate::media::av::Packet;
use crate::media::patpmt::{ProbeError, ProgramInfo};

/// Size of the custom AVIO read buffer (§5.2).
pub const AVIO_BUFFER_BYTES: usize = 64 * 1024;

/// Which selected stream a packet belongs to. Packets from other elementary
/// streams are classified as [`PacketKind::Other`] and dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    Video,
    Audio,
    Other,
}

/// Monotonic timing captured at the demux seam.
///
/// `srt_wait_ns` is the total time spent inside the SRT AVIO read callback for
/// this packet; `read_enter_ns`/`read_exit_ns` bound the whole `av_read_frame`
/// call, so `demux_work_ns` is `read_exit_ns - read_enter_ns - srt_wait_ns`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PacketTiming {
    pub srt_enter_ns: u64,
    pub srt_exit_ns: u64,
    pub srt_wait_ns: u64,
    pub srt_bytes: u64,
    pub read_enter_ns: u64,
    pub read_exit_ns: u64,
}

impl PacketTiming {
    pub fn demux_work_ns(&self) -> u64 {
        self.read_exit_ns
            .saturating_sub(self.read_enter_ns)
            .saturating_sub(self.srt_wait_ns)
    }
}

/// A demuxed packet tagged with its selected stream kind.
///
/// The tagging happens in the FFI demux wrapper, which is the only layer that
/// sees `AVPacket::stream_index`; task code never reads struct fields.
pub struct DemuxedPacket {
    pub kind: PacketKind,
    pub packet: Packet,
    pub timing: PacketTiming,
}

impl DemuxedPacket {
    pub fn new(kind: PacketKind, packet: Packet) -> Self {
        Self {
            kind,
            packet,
            timing: PacketTiming::default(),
        }
    }

    pub fn with_timing(kind: PacketKind, packet: Packet, timing: PacketTiming) -> Self {
        Self {
            kind,
            packet,
            timing,
        }
    }
}

/// The libav-backed source the router drives.
///
/// Returning `Ok(None)` means end of stream. A non-EOF libav read failure is
/// surfaced as [`DemuxError::ReadFailed`] so the session can fail closed.
pub trait DemuxSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;
}

/// What happened to one packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Validated then discarded (or an unselected stream).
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
            DemuxError::ReadFailed { .. } => None,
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

/// Validates and counts demuxed packets; every packet is dropped in-thread.
pub struct DemuxRouter {
    stats: DemuxStats,
}

impl Default for DemuxRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl DemuxRouter {
    pub fn new() -> Self {
        Self {
            stats: DemuxStats::default(),
        }
    }

    pub fn stats(&self) -> DemuxStats {
        self.stats
    }

    /// Validate and count one packet. This never enqueues and never blocks.
    pub fn dispatch(&mut self, item: DemuxedPacket) -> Result<DispatchOutcome, DemuxError> {
        self.stats.packets = self.stats.packets.saturating_add(1);
        self.stats.discarded_packets = self.stats.discarded_packets.saturating_add(1);
        match item.kind {
            PacketKind::Video => {
                self.stats.video_packets = self.stats.video_packets.saturating_add(1);
            }
            PacketKind::Audio => {
                self.stats.audio_packets = self.stats.audio_packets.saturating_add(1);
            }
            PacketKind::Other => {
                self.stats.unselected_packets = self.stats.unselected_packets.saturating_add(1);
            }
        }
        Ok(DispatchOutcome::Dropped)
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
