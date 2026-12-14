use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use core::ffi::c_int;

use crate::ffi::av::{
    AV_CODEC_ID_AAC, AV_CODEC_ID_H264, AV_CODEC_ID_HEVC, AVMEDIA_TYPE_AUDIO,
    AVMEDIA_TYPE_VIDEO,
};
use crate::media::av::{Packet, SourceId};
use crate::media::patpmt::{ProbeError, ProgramInfo};

pub const AVIO_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    Video,
    Audio,
    Other,
}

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

pub struct DemuxedPacket {
    pub kind: PacketKind,
    pub packet: Packet,
    pub timing: PacketTiming,
    pub source: Option<SourceId>,
}

impl DemuxedPacket {
    pub fn new(kind: PacketKind, packet: Packet) -> Self {
        Self {
            kind,
            packet,
            timing: PacketTiming::default(),
            source: None,
        }
    }

    pub fn with_timing(kind: PacketKind, packet: Packet, timing: PacketTiming) -> Self {
        Self {
            kind,
            packet,
            timing,
            source: None,
        }
    }

    pub fn with_source(mut self, source: SourceId) -> Self {
        self.source = Some(source);
        self
    }

    pub fn set_source(&mut self, source: SourceId) {
        self.source = Some(source);
    }

    pub fn source(&self) -> Option<SourceId> {
        self.source
    }
}

pub trait DemuxSource {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    Dropped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DemuxStats {
    pub packets: u64,
    pub video_packets: u64,
    pub audio_packets: u64,
    pub unselected_packets: u64,
    pub discarded_packets: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DemuxError {
    Probe(ProbeError),
    NoVideoStream,
    NoAudioStream,
    MultipleVideoStreams,
    MultipleAudioStreams,
    InvalidStreamIndex { index: usize },
    UnsupportedVideoCodec { codec_id: c_int },
    UnsupportedAudioCodec { codec_id: c_int },
    ReadFailed { code: c_int },
}

impl DemuxError {
    pub fn metric_reason(&self) -> Option<&'static str> {
        match self {
            DemuxError::Probe(_) => Some("probe"),
            DemuxError::UnsupportedVideoCodec { .. }
            | DemuxError::UnsupportedAudioCodec { .. } => Some("codec"),
            DemuxError::NoVideoStream
            | DemuxError::NoAudioStream
            | DemuxError::MultipleVideoStreams
            | DemuxError::MultipleAudioStreams
            | DemuxError::InvalidStreamIndex { .. } => Some("probe"),
            DemuxError::ReadFailed { .. } => None,
        }
    }

    pub fn message(&self) -> String {
        match self {
            DemuxError::Probe(error) => error.message(),
            DemuxError::NoVideoStream => "no video stream after find_stream_info".to_string(),
            DemuxError::NoAudioStream => "no audio stream after find_stream_info".to_string(),
            DemuxError::MultipleVideoStreams => {
                "multiple video streams; exactly one is required".to_string()
            }
            DemuxError::MultipleAudioStreams => {
                "multiple audio streams; exactly one is required".to_string()
            }
            DemuxError::InvalidStreamIndex { index } => {
                format!("stream index {index} does not fit in c_int")
            }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamDescriptor {
    pub index: usize,
    pub pid: Option<u16>,
    pub codec_type: c_int,
    pub codec_id: c_int,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedStreams {
    pub video_index: usize,
    pub audio_index: Option<usize>,
}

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

pub fn is_hevc(codec_id: c_int) -> bool {
    codec_id == AV_CODEC_ID_HEVC
}

pub fn is_aac(codec_id: c_int) -> bool {
    codec_id == AV_CODEC_ID_AAC
}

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
        _ => false,
    }
}

pub fn codec_name(codec_id: c_int) -> String {
    match codec_id {
        AV_CODEC_ID_HEVC => "hevc".to_string(),
        AV_CODEC_ID_H264 => "h264".to_string(),
        2 => "mpeg2video".to_string(),
        225 => "av1".to_string(),
        other => format!("codec_id {other}"),
    }
}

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
    fn select_streams_rejects_non_hevc_video() {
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
