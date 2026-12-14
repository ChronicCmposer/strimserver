pub const DELAY_AUTO: i32 = -1;
pub const DELAY_SKIP: i32 = -2;
pub const DELAY_MAX: i32 = 16;

pub fn resolve_reorder_delay(declared_has_b_frames: i32, configured_b_frames: i32) -> i32 {
    declared_has_b_frames
        .max(configured_b_frames)
        .clamp(0, DELAY_MAX)
}

const WINDOW_LEN: usize = DELAY_MAX as usize + 1;
const AV_NOPTS_VALUE: i64 = i64::MIN;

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

#[derive(Clone, Copy, Debug)]
pub struct VideoDtsGen {
    delay: i32,

    first_in_pts: i64,
    prev_in_pts: i64,
    step: i64,

    window: [i64; WINDOW_LEN],
    prev_dts: i64,
    started: bool,
    warned: bool,
}

impl VideoDtsGen {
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

    pub fn delay(&self) -> i32 {
        self.delay
    }

    pub fn warned(&self) -> bool {
        self.warned
    }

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

    pub fn last_input_pts(&self) -> Option<i64> {
        (self.prev_in_pts != AV_NOPTS_VALUE).then_some(self.prev_in_pts)
    }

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

    pub fn reset(&mut self) {
        self.first_in_pts = AV_NOPTS_VALUE;
        self.prev_in_pts = AV_NOPTS_VALUE;
        self.step = 0;
        self.prev_dts = AV_NOPTS_VALUE;
        self.started = false;
        self.warned = false;
    }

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

    #[test]
    fn reorder_delay_never_underestimates_the_configured_depth() {
        assert_eq!(resolve_reorder_delay(2, 4), 4);
        assert!(resolve_reorder_delay(2, 4) >= 4);
        assert_eq!(resolve_reorder_delay(0, 4), 4);
        assert_eq!(resolve_reorder_delay(-1, 4), 4);
        assert_eq!(resolve_reorder_delay(3, 1), 3);
    }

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

    #[test]
    fn reorder_delay_is_zero_when_both_sources_are_zero() {
        assert_eq!(resolve_reorder_delay(0, 0), 0);
    }

    #[test]
    fn reorder_delay_is_clamped_to_the_supported_range() {
        assert_eq!(resolve_reorder_delay(100, 4), DELAY_MAX);
        assert_eq!(resolve_reorder_delay(-10, -10), 0);
    }

    #[test]
    fn no_reorder_returns_pts_as_dts() {
        let mut g = generator(0);
        for pts in [0, 1, 2, 3, 4] {
            g.record_pts(pts);
            assert_eq!(g.fill_pkt(pts, 1), pts);
        }
        assert!(!g.warned());
    }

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

    #[test]
    fn fallback_step_seeds_the_window_without_recorded_intervals() {
        let mut g = generator(2);
        let output: Vec<i64> = [0, 3, 5]
            .into_iter()
            .map(|pts| g.fill_pkt(pts, 3))
            .collect();
        assert_eq!(output, vec![-6, -3, 0]);
    }

    #[test]
    fn delay_skip_leaves_dts_unset() {
        let mut g = generator(DELAY_SKIP);
        g.record_pts(0);
        g.record_pts(1);
        assert_eq!(g.fill_pkt(0, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(1, 1), AV_NOPTS_VALUE);
    }

    #[test]
    fn nopts_values_are_ignored() {
        let mut g = generator(1);
        g.record_pts(AV_NOPTS_VALUE);
        g.record_pts(0);
        assert_eq!(g.fill_pkt(AV_NOPTS_VALUE, 1), AV_NOPTS_VALUE);
        assert_eq!(g.fill_pkt(0, 1), -1);
        assert_eq!(g.fill_pkt(3, 1), 0);
    }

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
