pub const OUTPUT_TIME_BASE: i64 = 90_000;
pub const AUDIO_SAMPLE_RATE: i64 = 48_000;
pub const VIDEO_FRAME_DURATION_90K: i64 = OUTPUT_TIME_BASE / 60;
const AUDIO_SOURCE_GAP_TOLERANCE_US: i64 = 2_000;

#[derive(Clone, Copy, Debug)]
pub struct OutputTimeline {
    video_base: i64,
    audio_base: i64,
    next_video_out: i64,
    next_audio_out: i64,
    video_pending: bool,
    audio_pending: bool,
    audio_source_next_us: Option<i64>,
}

impl OutputTimeline {
    pub fn new() -> Self {
        Self {
            video_base: 0,
            audio_base: 0,
            next_video_out: 0,
            next_audio_out: 0,
            video_pending: true,
            audio_pending: true,
            audio_source_next_us: None,
        }
    }

    pub fn reset_for_source_segment(&mut self) {
        self.video_pending = true;
        self.audio_pending = true;
        self.audio_source_next_us = None;
    }

    pub fn video_output_from_source_pts(&mut self, source_pts_90k: i64) -> i64 {
        if self.video_pending {
            self.video_base = self.next_video_out.saturating_sub(source_pts_90k);
            self.video_pending = false;
        }
        let output = source_pts_90k
            .saturating_add(self.video_base)
            .max(self.next_video_out);
        self.next_video_out = output.saturating_add(VIDEO_FRAME_DURATION_90K);
        output
    }

    pub fn audio_output_from_samples(
        &mut self,
        input_start_samples: i64,
        nb_samples: i64,
    ) -> i64 {
        let start_out = samples_to_output(input_start_samples);
        let duration = samples_to_output(nb_samples.max(0));

        if self.audio_pending {
            let anchor = self.next_video_out.max(self.next_audio_out);
            self.audio_base = anchor.saturating_sub(start_out);
            self.audio_pending = false;
        }

        let output = start_out
            .saturating_add(self.audio_base)
            .max(self.next_audio_out);
        self.next_audio_out = output.saturating_add(duration);
        output
    }

    pub fn audio_source_gap_output_90k(&mut self, source_pts_us: i64, samples: i64) -> i64 {
        let duration_us = samples
            .max(0)
            .saturating_mul(1_000_000)
            / AUDIO_SAMPLE_RATE;
        let gap_us = self
            .audio_source_next_us
            .map(|expected| source_pts_us.saturating_sub(expected))
            .unwrap_or(0);
        self.audio_source_next_us = Some(source_pts_us.saturating_add(duration_us));
        if gap_us <= AUDIO_SOURCE_GAP_TOLERANCE_US {
            return 0;
        }
        scale_us(gap_us, OUTPUT_TIME_BASE, 1_000_000)
    }

    pub fn audio_samples_for_output(output_90k: i64) -> i64 {
        let samples = (output_90k.max(0) as i128) * (AUDIO_SAMPLE_RATE as i128);
        (samples / (OUTPUT_TIME_BASE as i128)).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    pub fn next_video_out(&self) -> i64 {
        self.next_video_out
    }

    pub fn next_audio_out(&self) -> i64 {
        self.next_audio_out
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioPacketClock {
    next_out: i64,
}

impl AudioPacketClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stamp(&mut self, frame_pts: i64, duration: i64) -> i64 {
        let pts = self.next_out.max(frame_pts);
        self.next_out = pts.saturating_add(duration.max(1));
        pts
    }

    pub fn next_out(&self) -> i64 {
        self.next_out
    }
}

fn samples_to_output(samples: i64) -> i64 {
    let scaled = (samples.max(0) as i128) * 15 / 8;
    scaled.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn scale_us(us: i64, numerator: i64, denominator: i64) -> i64 {
    let scaled = (us as i128) * (numerator as i128) / (denominator as i128);
    scaled.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

#[cfg(test)]
#[path = "output_timeline_test.rs"]
mod tests;
