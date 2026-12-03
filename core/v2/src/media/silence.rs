//! Silent-audio synthesis for sources with no audio track (§5.8).
//!
//! `encode-audio` owns one [`SilenceGenerator`]. While the active source has
//! no audio (or its track ends) the generator produces 16-bit stereo frames
//! that advance the 48 kHz sample clock by exactly `nb_samples`; when real
//! audio returns the caller feeds the real frame through
//! [`SilenceGenerator::advance`] and switches back at the next frame
//! boundary.  The generator holds no libav state: it only builds PCM and
//! chooses timestamps, so it is safe to exercise without a GPU or codec.
//!
//! The sample clock is the audio clock (§5.15).  [`SilenceGenerator::rebase`]
//! maps it through the pipeline's [`OutputRebaser`] so a silence→audio→silence
//! sequence keeps monotonic output timestamps.

use std::fmt;

use crate::media::rebase::{OutputRebaser, AUDIO_SAMPLE_RATE};

/// Samples per AAC frame at 48 kHz (design §5.7/§5.8).
pub const AAC_FRAME_SAMPLES: usize = 1_024;
/// Interleaved stereo channel count for the output profile.
pub const STEREO_CHANNELS: usize = 2;

/// Whether the active source currently supplies real audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPresence {
    Present,
    Absent,
}

/// One generated block of silent stereo PCM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SilenceFrame {
    samples: Vec<i16>,
    nb_samples: usize,
    pts_samples: i64,
}

impl SilenceFrame {
    /// Interleaved stereo samples, all zero.
    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    /// Number of samples per channel.
    pub fn nb_samples(&self) -> usize {
        self.nb_samples
    }

    /// Start position on the 48 kHz audio clock.
    pub fn pts_samples(&self) -> i64 {
        self.pts_samples
    }
}

/// Configuration error for a non-positive frame size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilenceConfigError {
    message: String,
}

impl fmt::Display for SilenceConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SilenceConfigError {}

/// Generates silent AAC-grained PCM and tracks the audio sample position.
#[derive(Clone, Debug)]
pub struct SilenceGenerator {
    frame_samples: usize,
    next_sample: i64,
    presence: AudioPresence,
}

impl Default for SilenceGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl SilenceGenerator {
    /// A generator producing 1024-sample AAC frames from sample 0.
    pub fn new() -> Self {
        Self {
            frame_samples: AAC_FRAME_SAMPLES,
            next_sample: 0,
            presence: AudioPresence::Absent,
        }
    }

    /// A generator with a caller-chosen frame size (must be positive).
    pub fn with_frame_samples(frame_samples: usize) -> Result<Self, SilenceConfigError> {
        if frame_samples == 0 {
            return Err(SilenceConfigError {
                message: "silence frame size must be greater than zero".to_string(),
            });
        }
        Ok(Self {
            frame_samples,
            next_sample: 0,
            presence: AudioPresence::Absent,
        })
    }

    /// Samples per generated frame.
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    /// Position of the next frame on the 48 kHz sample clock.
    pub fn next_sample_position(&self) -> i64 {
        self.next_sample
    }

    /// Whether the generator is currently filling in for missing audio.
    pub fn is_active(&self) -> bool {
        self.presence == AudioPresence::Absent
    }

    pub fn presence(&self) -> AudioPresence {
        self.presence
    }

    /// Switch between real audio and synthesized silence.  The clock itself is
    /// not moved; only the *next produced frame* changes.
    pub fn set_presence(&mut self, presence: AudioPresence) {
        self.presence = presence;
    }

    /// Restart the sample clock at `at_sample`, e.g. on an output-epoch reset.
    pub fn reset(&mut self, at_sample: i64) {
        self.next_sample = at_sample.max(0);
    }

    /// Advance the clock for real audio that the caller has already encoded.
    pub fn advance(&mut self, nb_samples: usize) {
        self.next_sample = self.next_sample.saturating_add(nb_samples as i64);
    }

    /// Produce the next silent frame only while audio is absent.
    ///
    /// Returns `None` when real audio is present; the caller must then pass
    /// the real frame's length to [`Self::advance`].
    pub fn next_frame(&mut self) -> Option<SilenceFrame> {
        if self.presence == AudioPresence::Present {
            return None;
        }
        Some(self.silence_frame())
    }

    /// Produce one silent frame and advance the clock, regardless of presence.
    pub fn silence_frame(&mut self) -> SilenceFrame {
        let pts_samples = self.next_sample;
        let nb_samples = self.frame_samples;
        let sample_count = nb_samples.saturating_mul(STEREO_CHANNELS);
        let samples = vec![0_i16; sample_count];
        self.next_sample = self.next_sample.saturating_add(nb_samples as i64);
        SilenceFrame {
            samples,
            nb_samples,
            pts_samples,
        }
    }

    /// Produce one silent frame and rebase its start onto the monotonic output
    /// clock (90 kHz ticks).  The frame's own sample clock still advances at
    /// 48 kHz, so a later real-audio frame continues from the same position.
    pub fn rebase(&mut self, rebaser: &mut OutputRebaser) -> (SilenceFrame, i64) {
        let frame = self.silence_frame();
        let output_pts = rebaser.rebase_audio(frame.pts_samples(), frame.nb_samples() as i64);
        (frame, output_pts)
    }
}

/// Convenience: samples per second that the silence clock runs at.
pub const fn sample_rate() -> i64 {
    AUDIO_SAMPLE_RATE
}
