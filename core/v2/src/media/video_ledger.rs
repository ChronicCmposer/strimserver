use std::collections::{BTreeSet, VecDeque};

const AV_NOPTS_VALUE: i64 = i64::MIN;

pub const DEFAULT_HORIZON_FRAMES: i64 = 256;

pub const DESYNC_DROP_LIMIT: usize = 8;

pub const DESYNC_ACCEPT_WINDOW: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    Empty,
    Duplicate,
    StaleOrUnknown,
}

impl DropReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Duplicate => "duplicate",
            Self::StaleOrUnknown => "stale/unknown",
        }
    }

    pub fn is_non_empty(self) -> bool {
        !matches!(self, Self::Empty)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerDecision {
    Accept,
    Drop(DropReason),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoLedgerCounters {
    pub submitted: u64,
    pub accepted: u64,
    pub dropped_empty: u64,
    pub dropped_duplicate: u64,
    pub dropped_stale: u64,
    pub expired: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtsViolation {
    pub dts: i64,
    pub pts: i64,
    pub previous_dts: Option<i64>,
}

#[derive(Debug)]
pub struct VideoPacketLedger {
    horizon: i64,
    outstanding: BTreeSet<i64>,
    emitted: BTreeSet<i64>,
    newest_accepted: Option<i64>,
    last_written_dts: Option<i64>,
    counters: VideoLedgerCounters,
    drop_log_emitted: bool,
    recent_unknown_drop_accept_counts: VecDeque<u64>,
}

impl Default for VideoPacketLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoPacketLedger {
    pub fn new() -> Self {
        Self::with_horizon(DEFAULT_HORIZON_FRAMES)
    }

    pub fn with_horizon(horizon: i64) -> Self {
        Self {
            horizon: horizon.max(0),
            outstanding: BTreeSet::new(),
            emitted: BTreeSet::new(),
            newest_accepted: None,
            last_written_dts: None,
            counters: VideoLedgerCounters::default(),
            drop_log_emitted: false,
            recent_unknown_drop_accept_counts: VecDeque::new(),
        }
    }

    pub fn submit(&mut self, pts: i64) {
        if pts == AV_NOPTS_VALUE {
            return;
        }
        self.counters.submitted += 1;
        self.outstanding.insert(pts);
    }

    pub fn classify(&mut self, pts: i64, size: usize, _is_key: bool) -> LedgerDecision {
        if size == 0 {
            self.counters.dropped_empty += 1;
            return LedgerDecision::Drop(DropReason::Empty);
        }
        if pts != AV_NOPTS_VALUE && self.outstanding.remove(&pts) {
            self.counters.accepted += 1;
            self.emitted.insert(pts);
            let newest = self.newest_accepted.map_or(pts, |previous| previous.max(pts));
            self.newest_accepted = Some(newest);
            self.expire(newest);
            return LedgerDecision::Accept;
        }
        if pts != AV_NOPTS_VALUE && self.emitted.contains(&pts) {
            self.counters.dropped_duplicate += 1;
            return LedgerDecision::Drop(DropReason::Duplicate);
        }
        self.counters.dropped_stale += 1;
        LedgerDecision::Drop(DropReason::StaleOrUnknown)
    }

    fn expire(&mut self, newest: i64) {
        let cutoff = newest.saturating_sub(self.horizon);
        let expired: Vec<i64> = self.outstanding.range(..cutoff).copied().collect();
        if !expired.is_empty() {
            for pts in &expired {
                self.outstanding.remove(pts);
            }
            self.counters.expired += expired.len() as u64;
            log::warn!(
                target: "media",
                "video packet ledger expired {} outstanding pts older than horizon {} \
                 behind newest accepted {} (total expired {})",
                expired.len(),
                self.horizon,
                newest,
                self.counters.expired
            );
        }
        let stale: Vec<i64> = self.emitted.range(..cutoff).copied().collect();
        for pts in stale {
            self.emitted.remove(&pts);
        }
    }

    pub fn accept_written_dts(&mut self, dts: i64, pts: i64) -> Result<(), DtsViolation> {
        let violation = if dts > pts {
            Some(DtsViolation {
                dts,
                pts,
                previous_dts: self.last_written_dts,
            })
        } else if self.last_written_dts.is_some_and(|previous| dts <= previous) {
            Some(DtsViolation {
                dts,
                pts,
                previous_dts: self.last_written_dts,
            })
        } else {
            None
        };
        if let Some(violation) = violation {
            return Err(violation);
        }
        self.last_written_dts = Some(dts);
        Ok(())
    }

    pub fn note_unknown_nonempty_drop(&mut self) -> bool {
        self.recent_unknown_drop_accept_counts
            .push_back(self.counters.accepted);
        let cutoff = self.counters.accepted.saturating_sub(DESYNC_ACCEPT_WINDOW);
        while self
            .recent_unknown_drop_accept_counts
            .front()
            .is_some_and(|count| *count < cutoff)
        {
            self.recent_unknown_drop_accept_counts.pop_front();
        }
        self.recent_unknown_drop_accept_counts.len() > DESYNC_DROP_LIMIT
    }

    pub fn take_drop_log_permit(&mut self) -> bool {
        if self.drop_log_emitted {
            return false;
        }
        self.drop_log_emitted = true;
        true
    }

    pub fn counters(&self) -> VideoLedgerCounters {
        self.counters
    }

    pub fn outstanding_len(&self) -> usize {
        self.outstanding.len()
    }

    pub fn outstanding_bounds(&self) -> Option<(i64, i64)> {
        let min = *self.outstanding.iter().next()?;
        let max = *self.outstanding.iter().next_back()?;
        Some((min, max))
    }

    pub fn last_written_dts(&self) -> Option<i64> {
        self.last_written_dts
    }

    pub fn reset(&mut self) {
        self.outstanding.clear();
        self.emitted.clear();
        self.newest_accepted = None;
        self.last_written_dts = None;
        self.counters = VideoLedgerCounters::default();
        self.drop_log_emitted = false;
        self.recent_unknown_drop_accept_counts.clear();
    }
}

#[cfg(test)]
#[path = "video_ledger_test.rs"]
mod tests;
