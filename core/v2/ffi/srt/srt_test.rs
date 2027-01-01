    use super::SrtStats;

    #[test]
    fn retransmit_field_is_named_sender_side() {
        let stats = SrtStats {
            pkt_retrans_total: 3,
            ..SrtStats::default()
        };
        assert_eq!(stats.pkt_retrans_total, 3);
        let _ = (
            stats.pkt_recv_total,
            stats.pkt_rcv_loss_total,
            stats.byte_rcv_loss_total,
        );
    }

    use super::{SrtRecvTiming, SRT_MSGCTRL};

    #[test]
    fn msgctrl_default_matches_libsrt_defaults() {
        let mctrl = SRT_MSGCTRL::default();
        assert_eq!(mctrl.flags, 0);
        assert_eq!(mctrl.msgttl, -1);
        assert_eq!(mctrl.inorder, 0);
        assert_eq!(mctrl.boundary, 0);
        assert_eq!(mctrl.srctime, 0);
        assert_eq!(mctrl.pktseq, -1);
        assert_eq!(mctrl.msgno, -1);
        assert!(mctrl.grpdata.is_null());
        assert_eq!(mctrl.grpdata_size, 0);
    }

    #[test]
    fn recv_timing_single_and_merge_keep_first_and_last_boundaries() {
        let first = SrtRecvTiming::single(10, 20, i64::MIN, i32::MIN, i32::MIN);
        assert_eq!(first.recv_msgs, 1);
        assert_eq!(first.first_srctime, first.last_srctime);
        assert_eq!(first.first_pktseq, first.last_pktseq);
        assert_eq!(first.first_msgno, first.last_msgno);

        let mut merged = SrtRecvTiming::default();
        merged.merge(first);
        assert_eq!(merged, first);
        merged.merge(SrtRecvTiming::default());
        assert_eq!(merged, first);

        let last = SrtRecvTiming::single(30, u64::MAX, i64::MAX, i32::MAX, i32::MAX);
        merged.merge(last);
        assert_eq!(merged.recv_msgs, 2);
        assert_eq!(merged.recv_start_ns, 10);
        assert_eq!(merged.recv_end_ns, u64::MAX);
        assert_eq!(merged.first_srctime, i64::MIN);
        assert_eq!(merged.last_srctime, i64::MAX);
        assert_eq!(merged.first_pktseq, i32::MIN);
        assert_eq!(merged.last_pktseq, i32::MAX);
        assert_eq!(merged.first_msgno, i32::MIN);
        assert_eq!(merged.last_msgno, i32::MAX);

        let mut saturated = SrtRecvTiming {
            recv_msgs: u32::MAX,
            ..SrtRecvTiming::default()
        };
        saturated.merge(last);
        assert_eq!(saturated.recv_msgs, u32::MAX);
    }
