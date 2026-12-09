//! Media-thread timer driver: the latch, run phase, and published media clock.
//!
//! Only the media side writes `MediaTimerState`; control reads the published
//! program snapshot and the timer model.  This module owns no I/O.

use super::*;

/// How a finishing run decides which frame is the last one written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishMode {
    /// Refuse to submit any frame at/after this absolute media PTS.
    Exact(i64),
    /// Complete the current GOP; drop the next GOP's first keyframe.
    NextKeyframe,
}

/// The run-level phase. `Finishing` stops taking new work and completes the
/// current output GOP before the mux trailer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunPhase {
    Running,
    Finishing {
        mode: FinishMode,
        boundary_seen: bool,
    },
}

/// Decision for one filtered video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VideoGate {
    Submit,
    /// Submit, then have the drain drop the next encoded keyframe.
    SubmitBoundary,
    StopBeforeSubmit,
}

/// Media-thread timer driver: owns the latch, the run phase, and the
/// published media clock. Only this side writes `MediaTimerState`.
pub(super) struct MediaTimerRun {
    pub(super) clock: MediaTimerClock,
    /// Absolute media ticks produced by earlier runs.
    pub(super) offset: i64,
    /// GOP length in 90 kHz ticks, used to decide exact vs GOP completion.
    pub(super) gop_ticks: i64,
    pub(super) latched_generation: u64,
    pub(super) phase: RunPhase,
    /// The generation that expired the timer, if that is why we are
    /// finishing (as opposed to an operator stop/SIGINT).
    pub(super) expiry_generation: Option<u64>,}

impl MediaTimerRun {
    pub(super) fn new(clock: MediaTimerClock, offset: i64, gop_ticks: i64) -> Self {
        // A restart must continue the existing anchor, not re-latch it at
        // the new run's first frame.
        let latched_generation = clock.state_snapshot().anchor_generation;
        Self {
            clock,
            offset,
            gop_ticks: gop_ticks.max(1),
            latched_generation,
            phase: RunPhase::Running,
            expiry_generation: None,
        }
    }

    pub(super) fn media_pts(&self, relative: i64) -> i64 {
        self.offset.saturating_add(relative)
    }

    pub(super) fn is_finishing(&self) -> bool {
        matches!(self.phase, RunPhase::Finishing { .. })
    }

    pub(super) fn is_done(&self) -> bool {
        matches!(
            self.phase,
            RunPhase::Finishing {
                boundary_seen: true,
                ..
            }
        )
    }

    pub(super) fn request_stop(&mut self) {
        if matches!(self.phase, RunPhase::Running) {
            self.phase = RunPhase::Finishing {
                mode: FinishMode::NextKeyframe,
                boundary_seen: false,
            };
        }
    }

    pub(super) fn note_boundary(&mut self) {
        if let RunPhase::Finishing { mode, .. } = self.phase {
            self.phase = RunPhase::Finishing {
                mode,
                boundary_seen: true,
            };
        }
    }

    pub(super) fn try_latch(&mut self, program: &TimerProgramSnapshot, media_pts: i64, is_key: bool) {
        if !is_key || program.generation == self.latched_generation {
            return;
        }
        let ready = match program.anchor_policy {
            AnchorPolicy::FirstFrame => true,
            AnchorPolicy::NextKeyframe => media_pts >= program.not_before_pts,
        };
        if !ready {
            return;
        }
        let deadline = media_pts.saturating_add(program.target_ticks);
        self.clock
            .state
            .publish_anchor(program.generation, media_pts, deadline);
        self.latched_generation = program.generation;
    }

    /// Decide what to do with a filtered video frame before submission.
    pub(super) fn before_submit(&mut self, media_pts: i64, is_key: bool) -> VideoGate {
        self.clock.state.publish_media_pts(media_pts);
        if let RunPhase::Finishing { mode, .. } = self.phase {
            return match mode {
                FinishMode::Exact(deadline) => {
                    if media_pts >= deadline {
                        self.note_boundary();
                        VideoGate::StopBeforeSubmit
                    } else {
                        VideoGate::Submit
                    }
                }
                FinishMode::NextKeyframe => {
                    if is_key {
                        self.note_boundary();
                        VideoGate::SubmitBoundary
                    } else {
                        VideoGate::Submit
                    }
                }
            };
        }

        let program = self.clock.program_snapshot();
        if !program.active {
            return VideoGate::Submit;
        }
        self.try_latch(&program, media_pts, is_key);
        let state = self.clock.state_snapshot();
        if state.anchor_generation != program.generation {
            return VideoGate::Submit;
        }
        if media_pts < state.deadline_pts {
            return VideoGate::Submit;
        }
        // Deadline reached. Aligned targets stop exactly before the
        // deadline frame; otherwise complete the current GOP.
        self.expiry_generation = Some(program.generation);
        if program.target_ticks % self.gop_ticks == 0 {
            self.phase = RunPhase::Finishing {
                mode: FinishMode::Exact(state.deadline_pts),
                boundary_seen: true,
            };
            VideoGate::StopBeforeSubmit
        } else {
            self.phase = RunPhase::Finishing {
                mode: FinishMode::NextKeyframe,
                boundary_seen: false,
            };
            if is_key {
                self.note_boundary();
                VideoGate::SubmitBoundary
            } else {
                VideoGate::Submit
            }
        }
    }

    /// Cut point for the graceful tail drain, in absolute media ticks.
    pub(super) fn tail_cut_pts(&self) -> Option<i64> {
        match self.phase {
            RunPhase::Finishing {
                mode: FinishMode::Exact(deadline),
                ..
            } => Some(deadline),
            _ => None,
        }
    }

    pub(super) fn cause(&self) -> StopCause {
        match self.expiry_generation {
            Some(generation) => StopCause::TimerExpired { generation },
            None => StopCause::Completed,
        }
    }
}

