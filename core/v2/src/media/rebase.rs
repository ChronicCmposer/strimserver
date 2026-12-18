pub const OUTPUT_TIME_BASE: i64 = 90_000;
pub const AUDIO_SAMPLE_RATE: i64 = 48_000;
pub const VIDEO_FRAME_DURATION_90K: i64 = OUTPUT_TIME_BASE / 60;

#[derive(Clone, Copy, Debug)]
pub struct OutputRebaser {
    video_base: i64,
    audio_base: i64,
    next_video_out: i64,
    next_audio_out: i64,
    video_pending: bool,
    audio_pending: bool,
}

impl Default for OutputRebaser {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputRebaser {
    pub fn new() -> Self {
        Self {
            video_base: 0,
            audio_base: 0,
            next_video_out: 0,
            next_audio_out: 0,
            video_pending: true,
            audio_pending: true,
        }
    }

    pub fn on_source_switch(&mut self) {
        self.video_pending = true;
        self.audio_pending = true;
    }

    pub fn on_discontinuity(&mut self) {
        self.video_pending = true;
        self.audio_pending = true;
    }

    pub fn rebase_video(&mut self, input_pts_90k: i64) -> i64 {
        if self.video_pending {
            self.video_base = self.next_video_out.saturating_sub(input_pts_90k);
            self.video_pending = false;
        }
        let output = input_pts_90k
            .saturating_add(self.video_base)
            .max(self.next_video_out);
        self.next_video_out = output.saturating_add(VIDEO_FRAME_DURATION_90K);
        output
    }

    pub fn rebase_audio(&mut self, input_start_samples: i64, nb_samples: i64) -> i64 {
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

    pub fn video_base(&self) -> i64 {
        self.video_base
    }

    pub fn audio_base(&self) -> i64 {
        self.audio_base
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

#[cfg(test)]
#[path = "rebase_test.rs"]
mod tests;
