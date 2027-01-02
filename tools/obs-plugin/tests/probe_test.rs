use std::sync::atomic::AtomicBool;
use std::time::Duration;

use strimserver_obs::probe::*;

#[test]
fn probe_datagram_round_trips_and_is_fixed_size() {
    let datagram = encode_probe(0x0123456789abcdef, 0xdeadbeef);
    assert_eq!(datagram.len(), PROBE_DATAGRAM_BYTES);
    assert_eq!(&datagram[..4], b"STRP");
    assert_eq!(
        decode_probe(&datagram),
        Some(ProbeDatagram {
            nonce: 0x0123456789abcdef,
            sequence: 0xdeadbeef
        })
    );
}

#[test]
fn probe_decode_rejects_wrong_size_and_magic() {
    assert_eq!(decode_probe(&[]), None);
    assert_eq!(decode_probe(&[0u8; PROBE_DATAGRAM_BYTES - 1]), None);
    let mut oversized = encode_probe(1, 1).to_vec();
    oversized.push(0);
    assert_eq!(decode_probe(&oversized), None);
    let mut wrong = encode_probe(1, 1);
    wrong[0] = b'X';
    assert_eq!(decode_probe(&wrong), None);
}

#[test]
fn tracker_measures_rtts_and_ignores_stale_or_foreign_replies() {
    let mut tracker = ProbeTracker::new(42, 3, Duration::from_millis(100));
    let (sequence, datagram) = tracker.start_probe(Duration::from_millis(0)).unwrap();
    assert_eq!(sequence, 0);
    assert_eq!(tracker.pending_count(), 1);
    assert!(tracker.handle_response(&datagram, Duration::from_millis(12)));
    assert!(!tracker.handle_response(&datagram, Duration::from_millis(13)));
    let (_, second) = tracker.start_probe(Duration::from_millis(20)).unwrap();
    let mut foreign = second;
    foreign[4] = 99;
    assert!(!tracker.handle_response(&foreign, Duration::from_millis(40)));
    assert!(tracker.handle_response(&second, Duration::from_millis(50)));
    let summary = tracker.summary();
    assert_eq!(summary.sent, 2);
    assert_eq!(summary.received, 2);
    assert_eq!(summary.min_rtt_us, 12_000);
    assert_eq!(summary.max_rtt_us, 30_000);
    assert_eq!(summary.median_rtt_us, 21_000);
}

#[test]
fn tracker_stops_after_configured_count_and_expires_pending() {
    let mut tracker = ProbeTracker::new(7, 2, Duration::from_millis(50));
    assert!(tracker.start_probe(Duration::from_millis(0)).is_some());
    assert!(tracker.start_probe(Duration::from_millis(10)).is_some());
    assert!(tracker.start_probe(Duration::from_millis(20)).is_none());
    assert_eq!(tracker.sent_count(), 2);
    assert!(tracker.expire(Duration::from_millis(49)).is_empty());
    let expired = tracker.expire(Duration::from_millis(50));
    assert_eq!(expired, vec![0]);
    assert_eq!(tracker.expire(Duration::from_millis(60)), vec![1]);
    assert!(tracker.expire(Duration::from_millis(60)).is_empty());
    assert!(tracker.is_complete());
    assert_eq!(tracker.summary().received, 0);
}

#[test]
fn summary_computes_all_statistics_and_empty_case() {
    let empty = ProbeSummary::from_rtts_ns(5, &[]);
    assert_eq!(
        empty,
        ProbeSummary {
            sent: 5,
            received: 0,
            min_rtt_us: 0,
            median_rtt_us: 0,
            max_rtt_us: 0
        }
    );
    let summary = ProbeSummary::from_rtts_ns(5, &[5_000_000, 1_000_000, 9_000_000, 3_000_000, 7_000_000]);
    assert_eq!(summary.sent, 5);
    assert_eq!(summary.received, 5);
    assert_eq!(summary.min_rtt_us, 1_000);
    assert_eq!(summary.median_rtt_us, 5_000);
    assert_eq!(summary.max_rtt_us, 9_000);
    let even = ProbeSummary::from_rtts_ns(4, &[1_001_000, 2_000_000, 3_000_000, 4_001_000]);
    assert_eq!(even.min_rtt_us, 1_001);
    assert_eq!(even.max_rtt_us, 4_001);
    assert_eq!(even.median_rtt_us, 2_500);
}

#[test]
fn udp_probe_honors_a_cancelled_request() {
    let selection = strimserver_obs::interface::EgressSelection {
        interface: "lo0".to_owned(),
        address: "127.0.0.1".parse().expect("ip"),
    };
    let target = "127.0.0.1:9".parse().expect("target");
    let config = strimserver_obs::config::ProbeConfig {
        port: 9,
        count: 1,
        timeout_ms: 1000,
    };
    let cancel = AtomicBool::new(true);
    let error = run_udp_probe_cancellable(&selection, target, &config, 1, &cancel)
        .expect_err("cancelled probe");
    assert_eq!(error, "UDP probe cancelled");
}
