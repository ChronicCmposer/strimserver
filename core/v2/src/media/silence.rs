use crate::ffi::av::AV_SAMPLE_FMT_S16;
use crate::media::av::{AvError, Frame};

pub const AAC_FRAME_SAMPLES: usize = 1_024;
pub const STEREO_CHANNELS: usize = 2;
pub const MAX_SILENCE_FRAMES_PER_OBSERVATION: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioPresence {
    Present,
    Absent,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SilenceGenerator;

impl SilenceGenerator {
    pub const fn new() -> Self {
        Self
    }

    pub fn next_frame(&self) -> Result<Frame, AvError> {
        let mut frame = Frame::new_audio(
            48_000,
            AV_SAMPLE_FMT_S16,
            AAC_FRAME_SAMPLES as i32,
            STEREO_CHANNELS as i32,
            0,
        )?;
        frame.fill_silence();
        Ok(frame)
    }
}
