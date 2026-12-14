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
mod tests {
    use super::*;

    fn assert_monotonic(values: &[i64]) {
        for pair in values.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "timestamp went backward: {} then {}",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn video_pts_stay_monotonic_across_switch_and_discontinuity() {
        let mut rebaser = OutputRebaser::new();

        let mut emitted = vec![
            rebaser.rebase_video(0),
            rebaser.rebase_video(3_000),
        ];
        assert_eq!(emitted, vec![0, 3_000]);

        rebaser.on_source_switch();
        emitted.push(rebaser.rebase_video(0));
        emitted.push(rebaser.rebase_video(1_500));
        assert_eq!(&emitted[2..], &[4_500, 6_000]);

        rebaser.on_discontinuity();
        let after_jump = rebaser.rebase_video(999_999);
        assert_eq!(after_jump, 7_500);
        emitted.push(after_jump);

        assert_monotonic(&emitted);
        assert_eq!(rebaser.next_video_out(), 9_000);
    }

    #[test]
    fn video_backward_jitter_never_decreases_output() {
        let mut rebaser = OutputRebaser::new();
        let outputs = [
            rebaser.rebase_video(0),
            rebaser.rebase_video(1_500),
            rebaser.rebase_video(1_000),
            rebaser.rebase_video(3_000),
        ];
        assert_monotonic(&outputs);
    }

    #[test]
    fn audio_dts_stay_monotonic_across_silence_audio_silence() {
        let mut rebaser = OutputRebaser::new();
        rebaser.rebase_video(0);

        let mut outputs = Vec::new();
        let mut samples = 0;
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 1_024));
            samples += 1_024;
        }
        for _ in 0..2 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }

        assert_monotonic(&outputs);
        assert_eq!(outputs[1] - outputs[0], 900);
        assert_eq!(outputs[4] - outputs[3], 1_920);
    }

    #[test]
    fn audio_alignment_preserves_video_offset() {
        let mut rebaser = OutputRebaser::new();
        rebaser.rebase_video(0);
        assert_eq!(rebaser.rebase_audio(0, 1_024), 1_500);
        assert_eq!(rebaser.next_audio_out(), 1_500 + 1_920);
    }

    #[test]
    fn audio_packet_clock_never_follows_an_encoder_restart_backward() {
        let mut clock = AudioPacketClock::new();
        let mut stamped = Vec::new();
        for frame in 0..4 {
            stamped.push(clock.stamp(frame * 1_024, 1_024));
        }
        stamped.push(clock.stamp(4_096, 1_024));
        stamped.push(clock.stamp(0, 1_024));
        assert_monotonic(&stamped);
    }

    #[test]
    fn audio_discontinuity_reanchors_without_going_back() {
        let mut rebaser = OutputRebaser::new();
        for _ in 0..4 {
            rebaser.rebase_video(0);
        }
        let before = rebaser.rebase_audio(0, 1_024);
        rebaser.on_discontinuity();
        let after = rebaser.rebase_audio(0, 1_024);
        assert!(after >= before);
        assert_monotonic(&[before, after]);
    }
}
