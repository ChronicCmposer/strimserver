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
