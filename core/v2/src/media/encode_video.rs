use std::fmt;

use crate::config::bitrate::parse_bitrate;
use crate::ffi::av::{
    AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_CUDA, AV_PROFILE_H264_HIGH,
};

pub const VIDEO_ENCODER_NAME: &str = "h264_nvenc";
pub const DEFAULT_VIDEO_BITRATE: u64 = 2_500_000;
pub const VIDEO_FRAME_RATE: u32 = 60;
pub const ENCODER_TIME_BASE: AVRational = AVRational { num: 1, den: 60 };
pub const ENCODER_FRAME_RATE: AVRational = AVRational { num: 60, den: 1 };
pub const GOP_RANGE: (u32, u32) = (1, 600);
pub const B_FRAMES_RANGE: (u32, u32) = (0, 4);
pub const AQ_STRENGTH_RANGE: (u32, u32) = (1, 15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoEncodeError {
    message: String,
}

impl VideoEncodeError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for VideoEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VideoEncodeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvencPreset {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P7,
    Fast,
    Medium,
    Slow,
    Hq,
    Ll,
    Llhq,
    Llhp,
    Lossless,
    Losslesshp,
}

impl NvencPreset {
    pub const ALL: [NvencPreset; 16] = [
        NvencPreset::P1,
        NvencPreset::P2,
        NvencPreset::P3,
        NvencPreset::P4,
        NvencPreset::P5,
        NvencPreset::P6,
        NvencPreset::P7,
        NvencPreset::Fast,
        NvencPreset::Medium,
        NvencPreset::Slow,
        NvencPreset::Hq,
        NvencPreset::Ll,
        NvencPreset::Llhq,
        NvencPreset::Llhp,
        NvencPreset::Lossless,
        NvencPreset::Losslesshp,
    ];

    pub fn parse(input: &str) -> Result<Self, VideoEncodeError> {
        let text = input.trim().to_ascii_lowercase();
        let found = Self::ALL
            .into_iter()
            .find(|preset| preset.as_str() == text)
            .ok_or_else(|| {
                VideoEncodeError::new(format!(
                    "invalid EGRESS_NVENC_PRESET {input:?}: expected one of p1..p7, fast, \
                     medium, slow, hq, ll, llhq, llhp, lossless, losslesshp"
                ))
            })?;
        Ok(found)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            NvencPreset::P1 => "p1",
            NvencPreset::P2 => "p2",
            NvencPreset::P3 => "p3",
            NvencPreset::P4 => "p4",
            NvencPreset::P5 => "p5",
            NvencPreset::P6 => "p6",
            NvencPreset::P7 => "p7",
            NvencPreset::Fast => "fast",
            NvencPreset::Medium => "medium",
            NvencPreset::Slow => "slow",
            NvencPreset::Hq => "hq",
            NvencPreset::Ll => "ll",
            NvencPreset::Llhq => "llhq",
            NvencPreset::Llhp => "llhp",
            NvencPreset::Lossless => "lossless",
            NvencPreset::Losslesshp => "losslesshp",
        }
    }
}

impl Default for NvencPreset {
    fn default() -> Self {
        NvencPreset::P7
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvencTune {
    Hq,
    Ll,
    Ull,
    Lossless,
}

impl NvencTune {
    pub const ALL: [NvencTune; 4] = [
        NvencTune::Hq,
        NvencTune::Ll,
        NvencTune::Ull,
        NvencTune::Lossless,
    ];

    pub fn parse(input: &str) -> Result<Self, VideoEncodeError> {
        let text = input.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|tune| tune.as_str() == text)
            .ok_or_else(|| {
                VideoEncodeError::new(format!(
                    "invalid EGRESS_NVENC_TUNE {input:?}: expected hq, ll, ull, or lossless"
                ))
            })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            NvencTune::Hq => "hq",
            NvencTune::Ll => "ll",
            NvencTune::Ull => "ull",
            NvencTune::Lossless => "lossless",
        }
    }
}

impl Default for NvencTune {
    fn default() -> Self {
        NvencTune::Hq
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvencMultipass {
    Disabled,
    Qres,
    Fullres,
}

impl NvencMultipass {
    pub const ALL: [NvencMultipass; 3] = [
        NvencMultipass::Disabled,
        NvencMultipass::Qres,
        NvencMultipass::Fullres,
    ];

    pub fn parse(input: &str) -> Result<Self, VideoEncodeError> {
        let text = input.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == text)
            .ok_or_else(|| {
                VideoEncodeError::new(format!(
                    "invalid EGRESS_NVENC_MULTIPASS {input:?}: expected disabled, qres, or fullres"
                ))
            })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            NvencMultipass::Disabled => "disabled",
            NvencMultipass::Qres => "qres",
            NvencMultipass::Fullres => "fullres",
        }
    }
}

impl Default for NvencMultipass {
    fn default() -> Self {
        NvencMultipass::Qres
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoEncoderEnv<'a> {
    pub bit_rate: &'a str,
    pub max_rate: &'a str,
    pub min_rate: &'a str,
    pub buffer_size: &'a str,
    pub preset: &'a str,
    pub tune: &'a str,
    pub gop: u32,
    pub b_frames: u32,
    pub multipass: &'a str,
    pub spatial_aq: bool,
    pub aq_strength: u32,
    pub temporal_aq: bool,
}

impl Default for VideoEncoderEnv<'_> {
    fn default() -> Self {
        Self {
            bit_rate: "2500k",
            max_rate: "2500k",
            min_rate: "2500k",
            buffer_size: "2500k",
            preset: "p7",
            tune: "hq",
            gop: 120,
            b_frames: 4,
            multipass: "qres",
            spatial_aq: true,
            aq_strength: 8,
            temporal_aq: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoEncoderConfig {
    bit_rate: u64,
    max_rate: u64,
    min_rate: u64,
    buffer_size: u64,
    preset: NvencPreset,
    tune: NvencTune,
    gop: u32,
    b_frames: u32,
    multipass: NvencMultipass,
    spatial_aq: bool,
    aq_strength: u32,
    temporal_aq: bool,
}

impl Default for VideoEncoderConfig {
    fn default() -> Self {
        Self::from_env(&VideoEncoderEnv::default())
            .expect("the built-in NVENC defaults are valid")
    }
}

impl VideoEncoderConfig {
    pub fn from_env(env: &VideoEncoderEnv<'_>) -> Result<Self, VideoEncodeError> {
        let bit_rate = parse_bitrate(env.bit_rate)
            .map_err(|err| VideoEncodeError::new(format!("invalid EGRESS_VIDEO_BITRATE: {err}")))?;
        let max_rate = parse_bitrate(env.max_rate)
            .map_err(|err| VideoEncodeError::new(format!("invalid EGRESS_VIDEO_MAXRATE: {err}")))?;
        let min_rate = parse_bitrate(env.min_rate)
            .map_err(|err| VideoEncodeError::new(format!("invalid EGRESS_VIDEO_MINRATE: {err}")))?;
        let buffer_size = parse_bitrate(env.buffer_size)
            .map_err(|err| VideoEncodeError::new(format!("invalid EGRESS_VIDEO_BUFSIZE: {err}")))?;

        Self::new(
            bit_rate,
            max_rate,
            min_rate,
            buffer_size,
            NvencPreset::parse(env.preset)?,
            NvencTune::parse(env.tune)?,
            env.gop,
            env.b_frames,
            NvencMultipass::parse(env.multipass)?,
            env.spatial_aq,
            env.aq_strength,
            env.temporal_aq,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bit_rate: u64,
        max_rate: u64,
        min_rate: u64,
        buffer_size: u64,
        preset: NvencPreset,
        tune: NvencTune,
        gop: u32,
        b_frames: u32,
        multipass: NvencMultipass,
        spatial_aq: bool,
        aq_strength: u32,
        temporal_aq: bool,
    ) -> Result<Self, VideoEncodeError> {
        for (name, value) in [
            ("EGRESS_VIDEO_BITRATE", bit_rate),
            ("EGRESS_VIDEO_MAXRATE", max_rate),
            ("EGRESS_VIDEO_MINRATE", min_rate),
            ("EGRESS_VIDEO_BUFSIZE", buffer_size),
        ] {
            if value == 0 {
                return Err(VideoEncodeError::new(format!(
                    "{name} must be greater than zero"
                )));
            }
        }
        validate_range("EGRESS_NVENC_GOP", gop, GOP_RANGE)?;
        validate_range("EGRESS_NVENC_BFRAMES", b_frames, B_FRAMES_RANGE)?;
        validate_range("EGRESS_NVENC_AQ_STRENGTH", aq_strength, AQ_STRENGTH_RANGE)?;

        Ok(Self {
            bit_rate,
            max_rate,
            min_rate,
            buffer_size,
            preset,
            tune,
            gop,
            b_frames,
            multipass,
            spatial_aq,
            aq_strength,
            temporal_aq,
        })
    }

    pub fn bit_rate(&self) -> u64 {
        self.bit_rate
    }

    pub fn max_rate(&self) -> u64 {
        self.max_rate
    }

    pub fn min_rate(&self) -> u64 {
        self.min_rate
    }

    pub fn buffer_size(&self) -> u64 {
        self.buffer_size
    }

    pub fn preset(&self) -> NvencPreset {
        self.preset
    }

    pub fn tune(&self) -> NvencTune {
        self.tune
    }

    pub fn gop(&self) -> u32 {
        self.gop
    }

    pub fn b_frames(&self) -> u32 {
        self.b_frames
    }

    pub fn multipass(&self) -> NvencMultipass {
        self.multipass
    }

    pub fn spatial_aq(&self) -> bool {
        self.spatial_aq
    }

    pub fn aq_strength(&self) -> u32 {
        self.aq_strength
    }

    pub fn temporal_aq(&self) -> bool {
        self.temporal_aq
    }

    pub fn encoder_name(&self) -> &'static str {
        VIDEO_ENCODER_NAME
    }

    pub fn time_base(&self) -> AVRational {
        ENCODER_TIME_BASE
    }

    pub fn frame_rate(&self) -> AVRational {
        ENCODER_FRAME_RATE
    }

    pub fn pixel_format(&self) -> i32 {
        AV_PIX_FMT_CUDA
    }

    pub fn profile(&self) -> i32 {
        AV_PROFILE_H264_HIGH
    }

    pub fn nvenc_options(&self) -> Vec<(&'static str, String)> {
        vec![
            ("preset", self.preset.as_str().to_string()),
            ("tune", self.tune.as_str().to_string()),
            ("rc", "cbr".to_string()),
            ("multipass", self.multipass.as_str().to_string()),
            ("spatial-aq", bool_option(self.spatial_aq)),
            ("aq-strength", self.aq_strength.to_string()),
            ("temporal-aq", bool_option(self.temporal_aq)),
        ]
    }

    pub fn rescale_pts(&self, pts: i64, sink_time_base: AVRational) -> Option<i64> {
        rescale(pts, sink_time_base, self.time_base())
    }
}

fn validate_range(
    field: &'static str,
    value: u32,
    (min, max): (u32, u32),
) -> Result<(), VideoEncodeError> {
    if (min..=max).contains(&value) {
        return Ok(());
    }
    Err(VideoEncodeError::new(format!(
        "{field} must be in {min}..={max}, got {value}"
    )))
}

fn bool_option(value: bool) -> String {
    if value { "1" } else { "0" }.to_string()
}

pub fn rescale(ts: i64, src: AVRational, dst: AVRational) -> Option<i64> {
    if src.num <= 0 || src.den <= 0 || dst.num <= 0 || dst.den <= 0 {
        return None;
    }
    let numerator = (ts as i128) * (src.num as i128) * (dst.den as i128);
    let denominator = (src.den as i128) * (dst.num as i128);
    Some((numerator / denominator).clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdrRequest {
    pending: bool,
}

impl IdrRequest {
    pub fn new() -> Self {
        Self { pending: false }
    }

    pub fn request(&mut self) {
        self.pending = true;
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn take(&mut self) -> bool {
        let pending = self.pending;
        self.pending = false;
        pending
    }

    pub fn picture_type(&self) -> i32 {
        AV_PICTURE_TYPE_I
    }
}
