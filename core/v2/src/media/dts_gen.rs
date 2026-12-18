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
#[path = "dts_gen_test.rs"]
mod tests;
