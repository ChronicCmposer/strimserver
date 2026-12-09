//! libavfilter graph construction and reset policy for the egress pipeline
//! (§5.5, §5.12, §5.13).
//!
//! The fixed output chain is:
//!
//! ```text
//! scale_cuda=W:H:force_original_aspect_ratio=decrease:format=nv12,...,
//!   pad_cuda=w=W:h=H:x=(ow-iw)/2:y=(oh-ih)/2:color=black,fps=60,
//!   setpts=N/(60*TB)
//! aresample=out_sample_rate=48000:out_sample_fmt=s16:out_chlayout=stereo,
//!   asetnsamples=n=1024:p=1
//! ```
//!
//! `W`/`H` are the fixed 16:9 output canvas derived from
//! `SCALED_VIDEO_HEIGHT_PIXELS`: the source is scaled preserving its aspect
//! ratio and letterboxed with black, so the encoder/muxer contract never
//! changes when a live publisher has a different geometry (D74).  The
//! software build substitutes `scale`/`pad` and never silently falls back in
//! production.  This module owns the chain text and timestamp rescaling; the
//! `AVFilterGraph` itself is owned by the safe wrapper layer.

use std::fmt;

use crate::ffi::av::AVRational;

/// Output frame rate fixed by the profile.
pub const VIDEO_FRAME_RATE: u32 = 60;
/// Input video time base (`AVStream.time_base`, 90 kHz).
pub const VIDEO_SOURCE_TIME_BASE: AVRational = AVRational { num: 1, den: 90_000 };
/// Audio filter source time base at 48 kHz.
pub const AUDIO_SOURCE_TIME_BASE: AVRational = AVRational { num: 1, den: 48_000 };
/// The exact audio conversion chain.
///
/// `asetnsamples=n=1024:p=1` reframes the variable-size output of `aresample`
/// into the fixed 1024-sample frames libfdk_aac is opened with (`p=1` pads the
/// final frame instead of emitting a short non-last frame) D83.
pub const AUDIO_FILTER_CHAIN: &str =
    "aresample=out_sample_rate=48000:out_sample_fmt=s16:out_chlayout=stereo,\
asetnsamples=n=1024:p=1";

/// A filter configuration error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterConfigError {
    message: String,
}

impl FilterConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for FilterConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FilterConfigError {}

/// The fixed output canvas for `scaled_height`: 16:9 with an even width
/// (e.g. 936 -> 1664x936).
pub fn canvas_size(scaled_height: u32) -> Result<(i32, i32), FilterConfigError> {
    if scaled_height == 0 {
        return Err(FilterConfigError::new(
            "SCALED_VIDEO_HEIGHT_PIXELS must be greater than zero",
        ));
    }
    if scaled_height > i32::MAX as u32 {
        return Err(FilterConfigError::new(format!(
            "SCALED_VIDEO_HEIGHT_PIXELS must fit in i32, got {scaled_height}"
        )));
    }
    let rounded_width = (u64::from(scaled_height) * 16 + 4) / 9;
    let even_width = if rounded_width % 2 == 0 {
        rounded_width
    } else {
        rounded_width + 1
    };
    Ok((even_width.max(2) as i32, scaled_height as i32))
}

/// Build the production or software video chain for `scaled_height`.
///
/// `software` is the dev/test substitution; production callers pass `false`
/// and a GPU failure is fatal/restartable rather than a fallback.
pub fn video_filter_chain(
    scaled_height: u32,
    software: bool,
) -> Result<String, FilterConfigError> {
    let (width, height) = canvas_size(scaled_height)?;
    let chain = if software {
        format!(
            "scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=bicubic,\
pad=w={width}:h={height}:x=(ow-iw)/2:y=(oh-ih)/2:color=black,format=nv12,\
fps={VIDEO_FRAME_RATE},setpts=N/({VIDEO_FRAME_RATE}*TB)"
        )
    } else {
        format!(
            "scale_cuda={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2:\
format=nv12:interp_algo=bicubic:passthrough=0,\
pad_cuda=w={width}:h={height}:x=(ow-iw)/2:y=(oh-ih)/2:color=black,\
fps={VIDEO_FRAME_RATE},setpts=N/({VIDEO_FRAME_RATE}*TB)"
        )
    };
    Ok(chain)
}

/// The exact audio chain (no overrides in the single-stage profile).
pub fn audio_filter_chain() -> &'static str {
    AUDIO_FILTER_CHAIN
}

/// Rescale an integer timestamp with a rational time base, rounding toward
/// zero.  Returns `None` when either time base is degenerate.
pub fn rescale(ts: i64, src: AVRational, dst: AVRational) -> Option<i64> {
    if src.num <= 0 || src.den <= 0 || dst.num <= 0 || dst.den <= 0 {
        return None;
    }
    let numerator = (ts as i128) * (src.num as i128) * (dst.den as i128);
    let denominator = (src.den as i128) * (dst.num as i128);
    Some((numerator / denominator).clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}
