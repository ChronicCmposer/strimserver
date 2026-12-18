use core::ffi::c_int;
use std::time::Duration;

use crate::ffi::av::{
    AVSEEK_FLAG_BACKWARD, AV_CODEC_ID_AAC, AV_CODEC_ID_HEVC, AVMEDIA_TYPE_AUDIO,
    AVMEDIA_TYPE_VIDEO, AVRational,
};
use crate::media::av::{AvError, InputDemuxer, VideoSourceParams};
use crate::media::demux::{DemuxError, StreamDescriptor};

pub const DEFAULT_DEMUX_TIMEOUT: Duration = Duration::from_millis(12_000);

pub const LIVE_FFLAGS: &str = "+nobuffer+discardcorrupt+genpts";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub index: c_int,
    pub codec_type: c_int,
    pub codec_id: c_int,
    pub width: c_int,
    pub height: c_int,
    pub format: c_int,
    pub time_base: AVRational,
    pub sample_rate: c_int,
    pub channels: c_int,
    pub color_space: c_int,
    pub color_range: c_int,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSelection {
    pub video: c_int,
    pub audio: c_int,
}

pub fn select_streams(streams: &[StreamDescriptor]) -> Result<StreamSelection, DemuxError> {
    let mut video = streams
        .iter()
        .filter(|stream| stream.codec_type == AVMEDIA_TYPE_VIDEO);
    let video_stream = video.next().ok_or(DemuxError::NoVideoStream)?;
    if video.next().is_some() {
        return Err(DemuxError::MultipleVideoStreams);
    }

    let mut audio = streams
        .iter()
        .filter(|stream| stream.codec_type == AVMEDIA_TYPE_AUDIO);
    let audio_stream = audio.next().ok_or(DemuxError::NoAudioStream)?;
    if audio.next().is_some() {
        return Err(DemuxError::MultipleAudioStreams);
    }

    if video_stream.codec_id != AV_CODEC_ID_HEVC {
        return Err(DemuxError::UnsupportedVideoCodec {
            codec_id: video_stream.codec_id,
        });
    }
    if audio_stream.codec_id != AV_CODEC_ID_AAC {
        return Err(DemuxError::UnsupportedAudioCodec {
            codec_id: audio_stream.codec_id,
        });
    }

    let video = c_int::try_from(video_stream.index).map_err(|_| {
        DemuxError::InvalidStreamIndex {
            index: video_stream.index,
        }
    })?;
    let audio = c_int::try_from(audio_stream.index).map_err(|_| {
        DemuxError::InvalidStreamIndex {
            index: audio_stream.index,
        }
    })?;

    Ok(StreamSelection { video, audio })
}

pub fn channel_layout(described: Option<&str>, channels: c_int) -> Option<String> {
    described.map(str::to_owned).or_else(|| match channels {
        1 => Some("mono".to_owned()),
        2 => Some("stereo".to_owned()),
        _ => None,
    })
}

pub fn seek_to_start(demux: &mut InputDemuxer) -> Result<(), AvError> {
    demux.seek(-1, 0, AVSEEK_FLAG_BACKWARD)
}

pub fn video_source_args(info: &StreamInfo, pixel_format: c_int) -> String {
    format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:colorspace={}:range={}",
        info.width,
        info.height,
        pixel_format,
        info.time_base.num,
        info.time_base.den,
        info.color_space,
        info.color_range
    )
}

pub fn video_source_params(info: &StreamInfo, pixel_format: c_int) -> VideoSourceParams {
    VideoSourceParams {
        width: info.width,
        height: info.height,
        format: pixel_format,
        time_base: info.time_base,
        color_space: info.color_space,
        color_range: info.color_range,
    }
}

pub fn audio_source_args(info: &StreamInfo, sample_format: &str, channel_layout: &str) -> String {
    format!(
        "time_base={}/{}:sample_rate={}:sample_fmt={}:channel_layout={}",
        info.time_base.num,
        info.time_base.den,
        info.sample_rate,
        sample_format,
        channel_layout
    )
}

#[cfg(test)]
#[path = "stream_test.rs"]
mod tests;
