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
mod tests {
    use super::*;

    #[test]
    fn accepts_a_submitted_pts_and_removes_it_from_outstanding() {
        let mut ledger = VideoPacketLedger::new();
        ledger.submit(10);
        assert_eq!(ledger.classify(10, 100, true), LedgerDecision::Accept);
        assert_eq!(ledger.counters().submitted, 1);
        assert_eq!(ledger.counters().accepted, 1);
        assert_eq!(ledger.outstanding_len(), 0);
    }

    #[test]
    fn drops_a_zero_sized_packet_as_empty_even_if_submitted() {
        let mut ledger = VideoPacketLedger::new();
        ledger.submit(10);
        assert_eq!(
            ledger.classify(10, 0, false),
            LedgerDecision::Drop(DropReason::Empty)
        );
        assert_eq!(ledger.counters().dropped_empty, 1);
        assert_eq!(ledger.outstanding_len(), 1);
        assert_eq!(ledger.classify(10, 100, true), LedgerDecision::Accept);
    }

    #[test]
    fn drops_an_unknown_non_empty_packet_as_stale() {
        let mut ledger = VideoPacketLedger::new();
        ledger.submit(10);
        assert_eq!(
            ledger.classify(9_999, 100, false),
            LedgerDecision::Drop(DropReason::StaleOrUnknown)
        );
        assert_eq!(ledger.counters().dropped_stale, 1);
        assert_eq!(ledger.outstanding_len(), 1);
    }

    #[test]
    fn drops_a_second_copy_as_duplicate() {
        let mut ledger = VideoPacketLedger::new();
        ledger.submit(10);
        assert_eq!(ledger.classify(10, 100, true), LedgerDecision::Accept);
        assert_eq!(
            ledger.classify(10, 100, true),
            LedgerDecision::Drop(DropReason::Duplicate)
        );
        assert_eq!(ledger.counters().dropped_duplicate, 1);
    }

    #[test]
    fn drops_a_nopts_packet_as_stale() {
        let mut ledger = VideoPacketLedger::new();
        assert_eq!(
            ledger.classify(AV_NOPTS_VALUE, 100, false),
            LedgerDecision::Drop(DropReason::StaleOrUnknown)
        );
        assert_eq!(ledger.counters().dropped_stale, 1);
    }

    #[test]
    fn reset_drops_the_previous_runs_timeline() {
        let mut ledger = VideoPacketLedger::new();
        ledger.submit(100);
        assert_eq!(ledger.classify(100, 100, true), LedgerDecision::Accept);
        ledger.reset();
        assert_eq!(
            ledger.classify(100, 100, false),
            LedgerDecision::Drop(DropReason::StaleOrUnknown)
        );
        ledger.submit(0);
        assert_eq!(ledger.classify(0, 100, true), LedgerDecision::Accept);
    }

    #[test]
    fn expires_outstanding_entries_beyond_the_horizon() {
        let mut ledger = VideoPacketLedger::with_horizon(4);
        ledger.submit(0);
        ledger.submit(100);
        assert_eq!(ledger.classify(100, 100, true), LedgerDecision::Accept);
        assert_eq!(ledger.outstanding_len(), 0);
        assert_eq!(ledger.counters().expired, 1);
        assert_eq!(
            ledger.classify(0, 100, false),
            LedgerDecision::Drop(DropReason::StaleOrUnknown)
        );
    }

    #[test]
    fn desync_bound_counts_only_unknown_drops_within_the_window() {
        let mut ledger = VideoPacketLedger::new();
        for _ in 0..DESYNC_DROP_LIMIT {
            assert!(!ledger.note_unknown_nonempty_drop());
        }
        assert!(ledger.note_unknown_nonempty_drop());

        ledger.reset();
        ledger.submit(0);
        assert_eq!(ledger.classify(0, 100, false), LedgerDecision::Accept);
        for _ in 0..DESYNC_DROP_LIMIT {
            assert!(!ledger.note_unknown_nonempty_drop());
        }
        assert!(ledger.note_unknown_nonempty_drop());
        for pts in 1..=(DESYNC_ACCEPT_WINDOW as i64 + 1) {
            ledger.submit(pts);
            assert_eq!(ledger.classify(pts, 100, false), LedgerDecision::Accept);
        }
        assert!(!ledger.note_unknown_nonempty_drop());
    }

    #[test]
    fn written_dts_invariant_rejects_regressions_and_pts_underflow() {
        let mut ledger = VideoPacketLedger::new();
        assert!(ledger.accept_written_dts(0, 5).is_ok());
        assert!(ledger.accept_written_dts(1, 6).is_ok());
        assert!(ledger.accept_written_dts(1, 7).is_err());
        assert!(ledger.accept_written_dts(9, 7).is_err());
    }
}
