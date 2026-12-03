//! AAC encoding policy for the egress audio stage (§5.7, §5.8).
//!
//! The stage encodes filtered audio with `libfdk_aac` at 48 kHz / S16 /
//! stereo.  Missing audio is not an error: [`AudioEncodeState`] decides
//! whether the next frame comes from real input or the [`SilenceGenerator`]
//! and advances the shared 48 kHz sample clock either way.
//!
//! This module owns the encoder's *configuration* and *state machine*.  The
//! libav send/receive calls live behind the safe codec wrapper layer (all
//! `unsafe` stays in `ffi/**` and `media/av.rs` per CONTRACT §1); this module
//! never touches a raw pointer.

use std::fmt;

use crate::config::bitrate::parse_bitrate;
use crate::ffi::av::{AVRational, AV_CH_LAYOUT_STEREO, AV_SAMPLE_FMT_S16};
use crate::media::rebase::AUDIO_SAMPLE_RATE;
use crate::media::silence::{
    AudioPresence, SilenceFrame, SilenceGenerator, AAC_FRAME_SAMPLES, STEREO_CHANNELS,
};

/// The FDK AAC encoder name used by the single-stage profile.
pub const AUDIO_ENCODER_NAME: &str = "libfdk_aac";
/// Default `EGRESS_AUDIO_BITRATE` in bits per second (the env default is `160k`).
pub const DEFAULT_AUDIO_BITRATE: u64 = 160_000;
/// Output sample rate (Hz).
pub const OUTPUT_SAMPLE_RATE: u32 = AUDIO_SAMPLE_RATE as u32;
/// Output channel count.
pub const OUTPUT_CHANNELS: u32 = STEREO_CHANNELS as u32;

/// A configuration error with a description safe to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEncodeError {
    message: String,
}

impl AudioEncodeError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for AudioEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AudioEncodeError {}

/// Validated AAC encoder parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioEncoderConfig {
    sample_rate: u32,
    channels: u32,
    bit_rate: u64,
    frame_size: usize,
}

impl Default for AudioEncoderConfig {
    fn default() -> Self {
        Self {
            sample_rate: OUTPUT_SAMPLE_RATE,
            channels: OUTPUT_CHANNELS,
            bit_rate: DEFAULT_AUDIO_BITRATE,
            frame_size: AAC_FRAME_SAMPLES,
        }
    }
}

impl AudioEncoderConfig {
    /// Build the fixed single-stage profile with an explicit bitrate.
    pub fn with_bit_rate(bit_rate: u64) -> Result<Self, AudioEncodeError> {
        Self::new(OUTPUT_SAMPLE_RATE, OUTPUT_CHANNELS, bit_rate, AAC_FRAME_SAMPLES)
    }

    /// Parse `EGRESS_AUDIO_BITRATE` (`160k`, `192k`, ...).
    pub fn from_bitrate_str(input: &str) -> Result<Self, AudioEncodeError> {
        let bit_rate = parse_bitrate(input)
            .map_err(|err| AudioEncodeError::new(format!("invalid audio bitrate: {err}")))?;
        Self::with_bit_rate(bit_rate)
    }

    /// Construct and validate a full configuration.
    pub fn new(
        sample_rate: u32,
        channels: u32,
        bit_rate: u64,
        frame_size: usize,
    ) -> Result<Self, AudioEncodeError> {
        if sample_rate == 0 {
            return Err(AudioEncodeError::new(
                "audio sample rate must be greater than zero",
            ));
        }
        if channels != OUTPUT_CHANNELS {
            return Err(AudioEncodeError::new(format!(
                "audio channel count must be {OUTPUT_CHANNELS} (stereo), got {channels}"
            )));
        }
        if bit_rate == 0 {
            return Err(AudioEncodeError::new(
                "audio bitrate must be greater than zero",
            ));
        }
        if frame_size == 0 {
            return Err(AudioEncodeError::new(
                "audio frame size must be greater than zero",
            ));
        }
        Ok(Self {
            sample_rate,
            channels,
            bit_rate,
            frame_size,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u32 {
        self.channels
    }

    pub fn bit_rate(&self) -> u64 {
        self.bit_rate
    }

    pub fn frame_size(&self) -> usize {
        self.frame_size
    }

    /// Encoder name for `avcodec_find_encoder_by_name`.
    pub fn encoder_name(&self) -> &'static str {
        AUDIO_ENCODER_NAME
    }

    /// Encoder time base is `1/48000` (§5.7).
    pub fn time_base(&self) -> AVRational {
        AVRational {
            num: 1,
            den: self.sample_rate as i32,
        }
    }

    /// FDK AAC consumes signed 16-bit samples.
    pub fn sample_format(&self) -> i32 {
        AV_SAMPLE_FMT_S16
    }

    /// Stereo channel layout mask.
    pub fn channel_layout(&self) -> u64 {
        AV_CH_LAYOUT_STEREO
    }

    /// Rescale a filtered-audio PTS from the sink time base to `1/48000`.
    pub fn rescale_frame_pts(&self, pts: i64, sink_time_base: AVRational) -> Option<i64> {
        rescale(pts, sink_time_base, self.time_base())
    }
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

/// Where the next audio frame comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFrameSource {
    /// A real filtered audio frame supplied by the pipeline.
    Real,
    /// A synthesized silent frame from the owned generator.
    Silence,
}

/// The audio stage's silence-switching state machine.
#[derive(Debug)]
pub struct AudioEncodeState {
    config: AudioEncoderConfig,
    silence: SilenceGenerator,
    frames_encoded: u64,
    eos_seen: bool,
}

impl AudioEncodeState {
    pub fn new(config: AudioEncoderConfig) -> Result<Self, AudioEncodeError> {
        let silence = SilenceGenerator::with_frame_samples(config.frame_size())
            .map_err(|err| AudioEncodeError::new(err.to_string()))?;
        Ok(Self {
            config,
            silence,
            frames_encoded: 0,
            eos_seen: false,
        })
    }

    pub fn config(&self) -> &AudioEncoderConfig {
        &self.config
    }

    pub fn frames_encoded(&self) -> u64 {
        self.frames_encoded
    }

    /// Start (or restart) an output epoch at sample position 0.
    pub fn begin_epoch(&mut self) {
        self.silence.reset(0);
        self.silence.set_presence(AudioPresence::Absent);
        self.frames_encoded = 0;
        self.eos_seen = false;
    }

    /// The active source now has real audio; switch at the next frame.
    pub fn on_audio_present(&mut self) {
        self.silence.set_presence(AudioPresence::Present);
    }

    /// The active source lost its audio; synthesize until it returns.
    pub fn on_audio_absent(&mut self) {
        self.silence.set_presence(AudioPresence::Absent);
    }

    pub fn is_synthesizing(&self) -> bool {
        self.silence.is_active()
    }

    pub fn next_source(&self) -> AudioFrameSource {
        if self.silence.is_active() {
            AudioFrameSource::Silence
        } else {
            AudioFrameSource::Real
        }
    }

    /// Produce a silent frame if the stage is currently synthesizing.
    pub fn next_silence(&mut self) -> Option<SilenceFrame> {
        self.silence.next_frame()
    }

    /// Produce a silent frame and rebase it onto the monotonic output clock.
    pub fn next_silence_rebased(
        &mut self,
        rebaser: &mut crate::media::rebase::OutputRebaser,
    ) -> Option<(SilenceFrame, i64)> {
        if !self.silence.is_active() {
            return None;
        }
        Some(self.silence.rebase(rebaser))
    }

    /// Record that the caller encoded a real frame and advance the clock.
    pub fn note_real_frame(&mut self, nb_samples: usize) {
        self.silence.advance(nb_samples);
        self.frames_encoded = self.frames_encoded.saturating_add(1);
    }

    /// Record that the caller encoded a synthesized frame.
    pub fn note_silence_frame(&mut self) {
        self.frames_encoded = self.frames_encoded.saturating_add(1);
    }

    /// Position of the next frame on the 48 kHz audio clock.
    pub fn next_sample_position(&self) -> i64 {
        self.silence.next_sample_position()
    }

    /// Idempotent EOS latch: the first call returns `true`, later calls `false`.
    pub fn on_eos(&mut self) -> bool {
        if self.eos_seen {
            return false;
        }
        self.eos_seen = true;
        true
    }

    pub fn eos_seen(&self) -> bool {
        self.eos_seen
    }
}
