//! Faithful Rust port of FFmpeg's `libavcodec/dts_gen.{c,h}` (D90).
//!
//! Upstream commit: <https://github.com/FFmpeg/FFmpeg/commit/e260c25e3a20>
//! (FFmpeg master, 2026-10-01).  Source files:
//!
//! * `libavcodec/dts_gen.c`
//! * `libavcodec/dts_gen.h`
//!
//! The helper derives `pkt->dts` for packets emitted in decode order from the
//! display-order input PTS values.  The caller records every input frame PTS
//! when it is submitted, then calls [`VideoDtsGen::fill_pkt`] once per output
//! packet after setting its PTS.  PTS values are never reordered or modified.
//!
//! Constants and field semantics mirror the C struct; `delay` is the reorder
//! depth and `window` is the fixed-size `[i64; FF_DTS_GEN_DELAY_MAX + 1]`.

/// Ask the encoder to pick the reorder delay itself.  The caller must resolve
/// this value before calling [`VideoDtsGen::new`].
pub const DELAY_AUTO: i32 = -1;
/// Leave `pkt->dts` unset (`AV_NOPTS_VALUE`) instead of generating one.
pub const DELAY_SKIP: i32 = -2;
/// Largest supported reorder delay (the C `FF_DTS_GEN_DELAY_MAX`).
pub const DELAY_MAX: i32 = 16;

/// Resolve the reorder delay for a video encoder from two imperfect sources.
///
/// `configured_b_frames` is the caller's `max_b_frames`.  For the pinned NVENC
/// this is exactly the real reorder depth: `nvenc.c` sets
/// `frameIntervalP = max_b_frames + 1` and its own DTS uses
/// `frameIntervalP - 1`, i.e. `max_b_frames`.
///
/// `declared_has_b_frames` is `avctx->has_b_frames`.  It is a *lower bound*
/// hint, never the depth: pinned NVENC hard-codes it to 2 for any
/// `frameIntervalP > 1`, and libx264 reports 1 or 2 regardless of the B-frame
/// count.  Taking the maximum keeps a preset that internally enables extra
/// B-frames from being understated while never underestimating the configured
/// depth.
///
/// A delay below the real depth makes DTS non-monotonic (see [`VideoDtsGen`]);
/// a delay above it only lowers every DTS, which the FLV mux absorbs as a
/// negative start.  Too large is therefore safe, too small is not.  The result
/// is clamped to `0..=DELAY_MAX`.
pub fn resolve_reorder_delay(declared_has_b_frames: i32, configured_b_frames: i32) -> i32 {
    declared_has_b_frames
        .max(configured_b_frames)
        .clamp(0, DELAY_MAX)
}

const WINDOW_LEN: usize = DELAY_MAX as usize + 1;
/// libav's `AV_NOPTS_VALUE`, `(int64_t)0x8000000000000000`.
const AV_NOPTS_VALUE: i64 = i64::MIN;

/// A rejected reorder delay.  `VideoDtsGen::new` accepts `DELAY_SKIP` and
/// `0..=DELAY_MAX`; `DELAY_AUTO` and anything outside that range fail loudly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidDelay(pub i32);

impl core::fmt::Display for InvalidDelay {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            formatter,
            "reorder delay {} is outside [{DELAY_SKIP}, {DELAY_MAX}] or is DELAY_AUTO",
            self.0
        )
    }
}

impl std::error::Error for InvalidDelay {}

/// Derives output DTS from display-order input PTS values (D90).
///
/// One instance lives for one encoder/media session.  [`reset`](Self::reset)
/// drops the recorded input timeline while keeping the configured delay,
/// matching `ff_dts_gen_reset`; unlike upstream, the production encoder does
/// **not** call it from its flush path because the rebased input timeline spans
/// epochs (D91).  It is called once when a media run creates a fresh output
/// clock (the supervisor-restart boundary), where the input PTS legitimately
/// restart near zero.
#[derive(Clone, Copy, Debug)]
pub struct VideoDtsGen {
    /// Effective reorder delay in frames, or [`DELAY_SKIP`].
    delay: i32,

    /// Input side: the first PTS recorded for this session.
    first_in_pts: i64,
    /// Input side: the previously recorded PTS.
    prev_in_pts: i64,
    /// Input side: first strictly increasing interval between input PTS values.
    step: i64,

    /// Output side: ascending PTS candidates; `window[0]` is the next DTS.
    window: [i64; WINDOW_LEN],
    /// Output side: the previously generated DTS.
    prev_dts: i64,
    /// Output side: whether [`fill_pkt`](Self::fill_pkt) seeded the window.
    started: bool,
    /// Output side: whether the non-increasing warning has been logged.
    warned: bool,
}

impl VideoDtsGen {
    /// Prepare a generator for packets emitted in decode order.
    ///
    /// `delay` is [`DELAY_SKIP`] or a count in `0..=DELAY_MAX`; the caller
    /// resolves [`DELAY_AUTO`] before calling this.  Codecs that cannot reorder
    /// are forced to `delay = 0`, so `dts == pts`.  Returns
    /// [`InvalidDelay`] for any other value.
    pub fn new(delay: i32, reorder_capable: bool) -> Result<Self, InvalidDelay> {
        if delay == DELAY_AUTO || delay < DELAY_SKIP || delay > DELAY_MAX {
            return Err(InvalidDelay(delay));
        }
        let delay = if reorder_capable { delay } else { 0 };
        Ok(Self {
            delay,
            first_in_pts: AV_NOPTS_VALUE,
            prev_in_pts: AV_NOPTS_VALUE,
            step: 0,
            window: [0; WINDOW_LEN],
            prev_dts: AV_NOPTS_VALUE,
            started: false,
            warned: false,
        })
    }

    /// The effective delay (`0..=DELAY_MAX` or [`DELAY_SKIP`]).
    pub fn delay(&self) -> i32 {
        self.delay
    }

    /// Whether the helper has logged its "dts does not increase" warning.
    pub fn warned(&self) -> bool {
        self.warned
    }

    /// Record the PTS of an input frame, in display order.
    ///
    /// The first increasing interval is latched to space the early output DTS
    /// values.  `AV_NOPTS_VALUE` is ignored.
    pub fn record_pts(&mut self, pts: i64) {
        if pts == AV_NOPTS_VALUE {
            return;
        }
        if self.first_in_pts == AV_NOPTS_VALUE {
            self.first_in_pts = pts;
        }
        if self.step == 0 && self.prev_in_pts != AV_NOPTS_VALUE && pts > self.prev_in_pts {
            self.step = pts.saturating_sub(self.prev_in_pts);
        }
        self.prev_in_pts = pts;
    }

    /// The most recently recorded input PTS, or `None` before the first
    /// record.  [`Encoder`](crate::ffi::av::Encoder) uses this to detect a
    /// backward input timeline without changing the generated DTS (D91).
    pub fn last_input_pts(&self) -> Option<i64> {
        (self.prev_in_pts != AV_NOPTS_VALUE).then_some(self.prev_in_pts)
    }

    /// Generate the DTS for one output packet, in output order.
    ///
    /// The caller must have set the packet PTS first.  `fallback_step` is the
    /// encoder time-base tick for one frame (used only when
    /// [`record_pts`](Self::record_pts) never saw two increasing PTS values).
    /// Returns `AV_NOPTS_VALUE` when the delay is [`DELAY_SKIP`] or `pts` is
    /// `AV_NOPTS_VALUE`.
    pub fn fill_pkt(&mut self, pts: i64, fallback_step: i64) -> i64 {
        if self.delay == DELAY_SKIP || pts == AV_NOPTS_VALUE {
            return AV_NOPTS_VALUE;
        }

        if !self.started {
            self.seed_window(pts, fallback_step);
            self.started = true;
        }

        self.window[0] = pts;
        let delay = self.delay as usize;
        let mut index = 0;
        while index < delay && self.window[index] > self.window[index + 1] {
            self.window.swap(index, index + 1);
            index += 1;
        }

        let dts = self.window[0];
        // A delay below the real reorder depth, or two input frames sharing a
        // PTS, makes the sequence non-increasing.  Warn once, as the C does.
        if self.prev_dts != AV_NOPTS_VALUE && dts <= self.prev_dts && !self.warned {
            self.warned = true;
            log::error!(
                target: "media",
                "generated video dts {dts} does not increase over {}; raise reorder_delay \
                 or check that the input pts values are strictly increasing",
                self.prev_dts
            );
        }
        self.prev_dts = dts;
        dts
    }

    /// Drop the buffered timestamps and recorded input timeline, keeping the
    /// configured delay (the `ff_dts_gen_reset` contract).
    pub fn reset(&mut self) {
        self.first_in_pts = AV_NOPTS_VALUE;
        self.prev_in_pts = AV_NOPTS_VALUE;
        self.step = 0;
        self.prev_dts = AV_NOPTS_VALUE;
        self.started = false;
        self.warned = false;
    }

    /// Seed the reorder window below the first input/packet PTS.
    fn seed_window(&mut self, first_packet_pts: i64, fallback_step: i64) {
        let step = if self.step > 0 {
            self.step
        } else if fallback_step > 0 {
            fallback_step
        } else {
            1
        };
        let first_pts = if self.first_in_pts != AV_NOPTS_VALUE {
            self.first_in_pts.min(first_packet_pts)
        } else {
            first_packet_pts
        };
        // C clamps against DELAY_MAX + 1 so `(delay + 1 - i) * step` cannot
        // overflow even for the largest supported delay.
        let step = step.min(i64::MAX / (DELAY_MAX as i64 + 1));
        let delay = self.delay as i64;
        for index in 1..=delay {
            let distance = (delay + 1 - index) * step;
            self.window[index as usize] = first_pts.saturating_sub(distance);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generator(delay: i32) -> VideoDtsGen {
        VideoDtsGen::new(delay, true).expect("valid reorder delay")
    }

    /// D90 MAJOR-1 regression: the pinned NVENC publishes `has_b_frames = 2`
    /// for any B-frames, but with the shipped default `b_frames = 4` the real
    /// reorder depth is 4.  Resolution must never return the declared hint when
    /// it is below the configured depth.
    #[test]
    fn reorder_delay_never_underestimates_the_configured_depth() {
        assert_eq!(resolve_reorder_delay(2, 4), 4);
        assert!(resolve_reorder_delay(2, 4) >= 4);
        assert_eq!(resolve_reorder_delay(0, 4), 4);
        assert_eq!(resolve_reorder_delay(-1, 4), 4);
        assert_eq!(resolve_reorder_delay(3, 1), 3);
    }

    /// The production default really does resolve to the safe direction: a
    /// delay-4 generator over the observed decode-order shape stays monotonic,
    /// whereas the old delay-2 resolution regresses (`3 -> 2 -> 1`).
    #[test]
    fn resolved_default_delay_keeps_the_reordered_timeline_monotonic() {
        let mut safe = generator(resolve_reorder_delay(2, 4));
        for pts in 0..=5 {
            safe.record_pts(pts);
        }
        let safe_dts: Vec<i64> = [0, 5, 4, 3, 2, 1]
            .into_iter()
            .map(|pts| safe.fill_pkt(pts, 1))
            .collect();
        assert!(
            safe_dts.windows(2).all(|pair| pair[0] < pair[1]),
            "resolved delay 4 must be strictly increasing: {safe_dts:?}"
        );
        assert!(!safe.warned());

        let mut unsafe_low = generator(2);
        for pts in 0..=5 {
            unsafe_low.record_pts(pts);
        }
        let unsafe_dts: Vec<i64> = [0, 5, 4, 3, 2, 1]
            .into_iter()
            .map(|pts| unsafe_low.fill_pkt(pts, 1))
            .collect();
        assert_eq!(
            unsafe_dts,
            vec![-2, -1, 0, 3, 2, 1],
            "delay 2 below the real depth 4 regresses, matching the review"
        );
        assert!(unsafe_low.warned());
    }

    /// No reordering evidence from either source resolves to zero; the
    /// configured value is the floor and the declared value the hint.
    #[test]
    fn reorder_delay_is_zero_when_both_sources_are_zero() {
        assert_eq!(resolve_reorder_delay(0, 0), 0);
    }

    /// Both inputs are clamped into the helper's supported range.
    #[test]
    fn reorder_delay_is_clamped_to_the_supported_range() {
        assert_eq!(resolve_reorder_delay(100, 4), DELAY_MAX);
        assert_eq!(resolve_reorder_delay(-10, -10), 0);
    }

    /// No reordering: every generated DTS equals its PTS.
    #[test]
    fn no_reorder_returns_pts_as_dts() {
        let mut g = generator(0);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
            assert_eq!(g.fill_pkt(pts, 1), pts);
        }
        assert!(!g.warned());
    }

    /// Reorder depth 2: the helper shifts the first outputs below the first
    /// PTS and then follows the decode order.  The old mux clamp flattened
    /// this to `[0, 1, 1, 2]`; the helper must preserve the decode spacing.
    #[test]
    fn reorder_depth_two_uses_the_exact_decode_timeline() {
        let mut g = generator(2);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 3, 1, 2, 4]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-2, -1, 0, 1, 2]);
        assert!(!g.warned());
    }

    /// Variable frame rate: only the first increasing input interval latches,
    /// so the seeded window uses the first step, not the later longer gaps.
    #[test]
    fn variable_frame_rate_latches_only_the_first_input_interval() {
        let mut g = generator(1);
        for pts in [0, 2, 5, 6] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 2, 5, 6]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 99))
            .collect();
        assert_eq!(output, vec![-2, 0, 2, 5]);
        assert!(!g.warned());
    }

    /// A delay above the real depth lowers every DTS by the excess frames.
    #[test]
    fn delay_above_real_depth_lowers_every_dts_by_the_excess() {
        let mut g = generator(4);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 1, 2, 3, 4]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-4, -3, -2, -1, 0]);
        assert!(!g.warned());
    }

    /// The first output packet need not carry the earliest PTS; the first
    /// recorded input frame anchors the extrapolation.
    #[test]
    fn first_packet_need_not_carry_the_earliest_pts() {
        let mut g = generator(1);
        for pts in [0, 1, 2, 3] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [3, 0, 1, 2]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-1, 0, 1, 2]);
        assert!(!g.warned());
    }

    /// Two input frames sharing a PTS cannot be fixed by any delay; the helper
    /// lowers the offending packet and warns exactly once.
    #[test]
    fn repeated_pts_is_accepted_but_warns_once() {
        let mut g = generator(1);
        for pts in [0, 1, 1, 2] {
            g.record_pts(pts);
        }
        let output: Vec<i64> = [0, 1, 1, 2]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 1))
            .collect();
        assert_eq!(output, vec![-1, 0, 1, 1]);
        assert!(g.warned());
    }

    /// A fallback step seeds the window when no increasing input interval was
    /// recorded (for example, only one frame was submitted before the first
    /// packet).
    #[test]
    fn fallback_step_seeds_the_window_without_recorded_intervals() {
        let mut g = generator(2);
        let output: Vec<i64> = [0, 3, 5]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 3))
            .collect();
        assert_eq!(output, vec![-6, -3, 0]);
    }

    /// `DELAY_SKIP` leaves every DTS unset.
    #[test]
    fn delay_skip_leaves_dts_unset() {
        let mut g = generator(DELAY_SKIP);
        g.record_pts(0);
        g.record_pts(1);
        assert_eq!(g.fill_pkt(0, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(1, 1), AV_NOPTS_VALUE);
    }

    /// `AV_NOPTS_VALUE` input is ignored; an output PTS without a value also
    /// yields an unset DTS.
    #[test]
    fn nopts_values_are_ignored() {
        let mut g = generator(1);
        g.record_pts(AV_NOPTS_VALUE);
        g.record_pts(0);
        assert_eq!(g.fill_pkt(AV_NOPTS_VALUE, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(0, 1), -1);
        assert_eq!(g.fill_pkt(3, 1), 0);
    }

    /// `reset` clears the input timeline and the output window but keeps the
    /// configured delay.
    #[test]
    fn reset_clears_the_timeline_but_keeps_the_delay() {
        let mut g = generator(2);
        g.record_pts(0);
        g.record_pts(1);
        assert_eq!(g.fill_pkt(0, 1), -2);
        g.reset();
        assert_eq!(g.delay(), 2);
        assert_eq!(g.fill_pkt(10, 1), 8);
        assert_eq!(g.fill_pkt(13, 1), 9);
    }

    /// Every delay outside `[DELAY_SKIP, DELAY_MAX]`, plus `DELAY_AUTO`, is
    /// rejected at this layer.
    #[test]
    fn invalid_delays_are_rejected() {
        for delay in [DELAY_AUTO, -3, DELAY_MAX + 1, 100] {
            assert_eq!(
                VideoDtsGen::new(delay, true).unwrap_err(),
                InvalidDelay(delay),
                "delay {delay} must be rejected"
            );
        }
        for delay in [DELAY_SKIP, 0, DELAY_MAX] {
            assert!(VideoDtsGen::new(delay, true).is_ok());
        }
    }

    /// A codec that cannot reorder is forced to delay 0 even when the caller
    /// asks for more.
    #[test]
    fn non_reordering_codec_forces_delay_zero() {
        let mut g = VideoDtsGen::new(4, false).expect("delay is valid");
        assert_eq!(g.delay(), 0);
        for pts in [0, 1, 2] {
            g.record_pts(pts);
            assert_eq!(g.fill_pkt(pts, 1), pts);
        }
    }
}
