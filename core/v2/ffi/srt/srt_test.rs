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
