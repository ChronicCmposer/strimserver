//! Shared media-time clock and timer program.
//!
//! The egress timer is counted in **output media time**, not wall time. Two
//! sides cooperate through this module:
//!
//! * the **control** thread is the only writer of [`TimerProgram`]: it decides
//!   whether a timer is active, its target in 90 kHz ticks, and the anchor
//!   policy for a (re)start;
//! * the **media** thread is the only writer of [`MediaTimerState`]: it
//!   publishes the latest output video PTS and, once it has seen the encoded
//!   keyframe the program asked for, the latched anchor and deadline.
//!
//! Splitting the two directions keeps the contract one-way per field, so the
//! timer can never observe a half-written program: a generation tag guards
//! every latch. Readers are lock-free (atomics only) because `/status` is
//! polled by HTTP/WS threads while media is running.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

/// Output media time base: 90 kHz, the same base as the rebased output PTS.
pub const TIMER_TICKS_PER_SECOND: i64 = 90_000;

/// Where the media thread latches a newly published timer program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPolicy {
    /// Latch on the first encoded keyframe of the run (a fresh start).
    FirstFrame = 0,
    /// Latch on the first encoded keyframe at/after `not_before_pts` (a
    /// re-arm while media is already flowing).
    NextKeyframe = 1,
}

impl AnchorPolicy {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::NextKeyframe,
            _ => Self::FirstFrame,
        }
    }
}

/// One immutable view of the program, captured without tearing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerProgramSnapshot {
    pub generation: u64,
    pub active: bool,
    pub target_ticks: i64,
    pub anchor_policy: AnchorPolicy,
    pub not_before_pts: i64,
}

/// Control-owned timer program. Only the control thread writes it.
#[derive(Debug, Default)]
pub struct TimerProgram {
    /// Seqlock sequence: even when quiescent, odd while a publish is writing.
    sequence: AtomicU64,
    generation: AtomicU64,
    active: AtomicBool,
    target_ticks: AtomicI64,
    anchor_policy: AtomicU8,
    not_before_pts: AtomicI64,
}

impl TimerProgram {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish a complete program generation. Target fields are written before
    /// the generation is bumped so a reader that observes the new generation
    /// also observes the matching target.
    pub fn publish(
        &self,
        generation: u64,
        active: bool,
        target_ticks: i64,
        anchor_policy: AnchorPolicy,
        not_before_pts: i64,
    ) {
        // Seqlock writer: mark the sequence odd, write every field, then make
        // it even again. A reader that overlaps the write retries.
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Ordering::SeqCst);
        self.generation.store(generation, Ordering::SeqCst);
        self.active.store(active, Ordering::SeqCst);
        self.target_ticks.store(target_ticks, Ordering::SeqCst);
        self.anchor_policy
            .store(anchor_policy as u8, Ordering::SeqCst);
        self.not_before_pts.store(not_before_pts, Ordering::SeqCst);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> TimerProgramSnapshot {
        // Seqlock reader: a stable, even sequence before and after the field
        // reads proves the snapshot is not torn.
        loop {
            let before = self.sequence.load(Ordering::SeqCst);
            if before & 1 == 1 {
                continue;
            }
            let snapshot = TimerProgramSnapshot {
                generation: self.generation.load(Ordering::SeqCst),
                active: self.active.load(Ordering::SeqCst),
                target_ticks: self.target_ticks.load(Ordering::SeqCst),
                anchor_policy: AnchorPolicy::from_u8(self.anchor_policy.load(Ordering::SeqCst)),
                not_before_pts: self.not_before_pts.load(Ordering::SeqCst),
            };
            if self.sequence.load(Ordering::SeqCst) == before {
                return snapshot;
            }
        }
    }
}

/// One immutable view of the media timer state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaTimerSnapshot {
    pub media_pts: i64,
    pub anchor_generation: u64,
    pub anchor_pts: i64,
    pub deadline_pts: i64,
}

/// Media-owned timer state. Only the media thread writes it.
#[derive(Debug, Default)]
pub struct MediaTimerState {
    /// Seqlock sequence: even when quiescent, odd while a publish is writing.
    sequence: AtomicU64,
    media_pts: AtomicI64,
    anchor_generation: AtomicU64,
    anchor_pts: AtomicI64,
    deadline_pts: AtomicI64,
}

impl MediaTimerState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The latest output video PTS (absolute media time), or 0 before the
    /// first frame.
    pub fn media_pts(&self) -> i64 {
        self.media_pts.load(Ordering::SeqCst)
    }

    /// Publish the latest output video PTS (absolute media time).
    pub fn publish_media_pts(&self, pts: i64) {
        self.begin_write();
        self.media_pts.store(pts, Ordering::SeqCst);
        self.end_write();
    }

    /// Latch the anchor and derived deadline for `generation`.
    pub fn publish_anchor(&self, generation: u64, anchor_pts: i64, deadline_pts: i64) {
        self.begin_write();
        self.anchor_pts.store(anchor_pts, Ordering::SeqCst);
        self.deadline_pts.store(deadline_pts, Ordering::SeqCst);
        self.anchor_generation.store(generation, Ordering::SeqCst);
        self.end_write();
    }

    fn begin_write(&self) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Ordering::SeqCst);
    }

    fn end_write(&self) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> MediaTimerSnapshot {
        // Seqlock reader: retry until the sequence is stable and even, so a
        // generation can never be paired with another publish's data.
        loop {
            let before = self.sequence.load(Ordering::SeqCst);
            if before & 1 == 1 {
                continue;
            }
            let snapshot = MediaTimerSnapshot {
                media_pts: self.media_pts.load(Ordering::SeqCst),
                anchor_generation: self.anchor_generation.load(Ordering::SeqCst),
                anchor_pts: self.anchor_pts.load(Ordering::SeqCst),
                deadline_pts: self.deadline_pts.load(Ordering::SeqCst),
            };
            if self.sequence.load(Ordering::SeqCst) == before {
                return snapshot;
            }
        }
    }
}

/// A cloneable handle to both halves of the shared media clock. The control
/// thread and the media thread each hold one clone of the same `Arc`s.
#[derive(Debug, Clone, Default)]
pub struct MediaTimerClock {
    pub program: Arc<TimerProgram>,
    pub state: Arc<MediaTimerState>,
}

impl MediaTimerClock {
    pub fn new() -> Self {
        Self {
            program: Arc::new(TimerProgram::new()),
            state: Arc::new(MediaTimerState::new()),
        }
    }

    pub fn program_snapshot(&self) -> TimerProgramSnapshot {
        self.program.snapshot()
    }

    pub fn state_snapshot(&self) -> MediaTimerSnapshot {
        self.state.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_generation_is_visible_only_after_a_complete_publish() {
        let program = TimerProgram::new();
        assert_eq!(program.snapshot().generation, 0);

        program.publish(7, true, 540_000, AnchorPolicy::NextKeyframe, 123_456);
        let snapshot = program.snapshot();
        assert_eq!(snapshot.generation, 7);
        assert!(snapshot.active);
        assert_eq!(snapshot.target_ticks, 540_000);
        assert_eq!(snapshot.anchor_policy, AnchorPolicy::NextKeyframe);
        assert_eq!(snapshot.not_before_pts, 123_456);
    }

    #[test]
    fn state_publishes_media_pts_and_anchor_independently_of_generation() {
        let state = MediaTimerState::new();
        state.publish_media_pts(1_000);
        state.publish_anchor(3, 500, 90_500);

        let snapshot = state.snapshot();
        assert_eq!(snapshot.media_pts, 1_000);
        assert_eq!(snapshot.anchor_generation, 3);
        assert_eq!(snapshot.anchor_pts, 500);
        assert_eq!(snapshot.deadline_pts, 90_500);
    }
}
