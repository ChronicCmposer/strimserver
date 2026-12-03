//! Monotonic output timestamp rebasing (§5.13).
//!
//! The filter graph's `setpts=N/(60*TB)` renumbers video from zero on every
//! graph rebuild, and the demuxer can see a PTS discontinuity inside one
//! source.  Both would make FLV timestamps jump backwards if emitted raw.
//! [`OutputRebaser`] runs after the filter and maps each epoch's input PTS
//! onto a single monotonic output clock at 90 kHz:
//!
//! * **Source switch** (live↔offline): the graph is rebuilt, so the first new
//!   filtered frame is renumbered to `next_video_out` (last emitted + one
//!   frame).  The output epoch continues; it never restarts at zero.
//! * **Discontinuity / publisher replacement**: the owning threads flush
//!   decoder, filter and encoder; the rebaser then anchors a fresh base at
//!   `next_video_out`.  Again the emitted clock never goes backward.
//! * **Audio** is clocked by sample count at 48 kHz (`1/48000`), converted to
//!   the 90 kHz output time base, and the first audio frame of an epoch is
//!   aligned to the current video output time so A/V offset is preserved.
//!   Silence frames advance the same clock; callers feed their sample counts
//!   through [`OutputRebaser::rebase_audio`].
//!
//! The rebaser holds no libav state; context flushing stays with the owning
//! threads (§5.13).  It only chooses timestamps.

/// Output time base (FLV/90 kHz).
pub const OUTPUT_TIME_BASE: i64 = 90_000;
/// Audio sample clock.
pub const AUDIO_SAMPLE_RATE: i64 = 48_000;
/// One 60 fps frame in 90 kHz ticks.
pub const VIDEO_FRAME_DURATION_90K: i64 = OUTPUT_TIME_BASE / 60;

/// Maps per-epoch video 90 kHz PTS and audio 48 kHz sample counts onto one
/// monotonic 90 kHz output clock.
#[derive(Clone, Copy, Debug)]
pub struct OutputRebaser {
    /// 90 kHz offset added to the current video epoch.
    video_base: i64,
    /// 90 kHz offset added to the current audio epoch.
    audio_base: i64,
    /// Next video PTS to emit (last emitted + one frame).
    next_video_out: i64,
    /// Next audio sample position to emit, in 90 kHz ticks.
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
    /// Start a new rebaser whose first input frame of each stream maps to 0.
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

    /// Source switch (live↔offline): rebuild the graph, keep the output epoch.
    ///
    /// The next video and audio inputs start a fresh filtered range, so both
    /// streams re-anchor to the current output clock rather than restarting.
    pub fn on_source_switch(&mut self) {
        self.video_pending = true;
        self.audio_pending = true;
    }

    /// PTS discontinuity or publisher replacement: fresh bases at the current
    /// output clock.  Decoder/filter/encoder flushing happens in the owning
    /// threads before the next rebase call.
    pub fn on_discontinuity(&mut self) {
        self.video_pending = true;
        self.audio_pending = true;
    }

    /// Rebase one filtered video PTS (90 kHz) and advance the video clock.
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

    /// Rebase one audio frame (48 kHz sample clock) and advance the audio
    /// clock.  `input_start_samples` is the frame's start position in the
    /// current epoch; `nb_samples` is its length.  Returns the frame PTS in
    /// 90 kHz ticks; the caller rescales to the FLV stream time base at mux
    /// time.
    pub fn rebase_audio(&mut self, input_start_samples: i64, nb_samples: i64) -> i64 {
        let start_out = samples_to_output(input_start_samples);
        let duration = samples_to_output(nb_samples.max(0));

        if self.audio_pending {
            // Preserve A/V offset: anchor the first frame of the epoch to the
            // current video output time, but never move backward.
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

/// Stamps encoded audio packets onto the output clock.
///
/// An audio encoder can restart its own packet DTS near zero after a flush
/// (`reset_epoch`, offline clip loop, source switch), but the RTMP/FLV muxer is
/// reused and keeps its per-stream `cur_dts`.  Audio has no reordering, so the
/// encoded packet is written with `DTS == PTS` taken from this clock instead of
/// the encoder's own timestamps.
///
/// Each call uses the current rebased audio *frame* time as a floor and then
/// advances by the packet duration.  A frame-clock jump (a new encoder epoch)
/// therefore moves the packet clock forward; the returned values are
/// non-decreasing by construction and can never follow the encoder back toward
/// zero.  Timestamps and durations are in whatever single time base the caller
/// uses consistently (the production path uses the audio encoder's 1/48000).
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioPacketClock {
    next_out: i64,
}

impl AudioPacketClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the next packet PTS/DTS and advance past `duration`.
    pub fn stamp(&mut self, frame_pts: i64, duration: i64) -> i64 {
        let pts = self.next_out.max(frame_pts);
        self.next_out = pts.saturating_add(duration.max(1));
        pts
    }

    pub fn next_out(&self) -> i64 {
        self.next_out
    }
}

/// Convert a 48 kHz sample count to 90 kHz ticks (ratio 15/8).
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

        // Source switch: filter renumbers from 0, output continues.
        rebaser.on_source_switch();
        emitted.push(rebaser.rebase_video(0));
        emitted.push(rebaser.rebase_video(1_500));
        assert_eq!(&emitted[2..], &[4_500, 6_000]);

        // Discontinuity: a wild input PTS is re-anchored, not emitted raw.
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
            rebaser.rebase_video(1_000), // small backward jitter
            rebaser.rebase_video(3_000),
        ];
        assert_monotonic(&outputs);
    }

    #[test]
    fn audio_dts_stay_monotonic_across_silence_audio_silence() {
        let mut rebaser = OutputRebaser::new();
        // A video frame establishes the alignment anchor.
        rebaser.rebase_video(0);

        let mut outputs = Vec::new();
        let mut samples = 0;
        // Silence: three 480-sample frames.
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }
        // Real audio: three 1024-sample frames continuing the sample clock.
        for _ in 0..3 {
            outputs.push(rebaser.rebase_audio(samples, 1_024));
            samples += 1_024;
        }
        // Silence again: two 480-sample frames.
        for _ in 0..2 {
            outputs.push(rebaser.rebase_audio(samples, 480));
            samples += 480;
        }

        assert_monotonic(&outputs);
        // Every frame advanced the clock by its own duration in 90 kHz ticks.
        assert_eq!(outputs[1] - outputs[0], 900); // 480 samples -> 900 ticks
        assert_eq!(outputs[4] - outputs[3], 1_920); // 1024 samples -> 1920 ticks
    }

    #[test]
    fn audio_alignment_preserves_video_offset() {
        let mut rebaser = OutputRebaser::new();
        rebaser.rebase_video(0); // next_video_out = 1500
        // First audio frame of the epoch anchors at the current video time.
        assert_eq!(rebaser.rebase_audio(0, 1_024), 1_500);
        assert_eq!(rebaser.next_audio_out(), 1_500 + 1_920);
    }

    #[test]
    fn audio_packet_clock_never_follows_an_encoder_restart_backward() {
        let mut clock = AudioPacketClock::new();
        // First epoch: frames and packet durations advance together.
        let mut stamped = Vec::new();
        for frame in 0..4 {
            stamped.push(clock.stamp(frame * 1_024, 1_024));
        }
        // Encoder epoch reset: the next frame clock leaps forward, but even a
        // stale zero frame clock must not pull the packet timeline back.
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
        // Sample clock restarts at zero but emitted time continues.
        let after = rebaser.rebase_audio(0, 1_024);
        assert!(after >= before);
        assert_monotonic(&[before, after]);
    }
}
