    use super::*;

    #[test]
    fn bounded_bus_drops_and_counts_when_full() {
        let bus = TelemetryBus::new(1, 8);
        bus.publish(b"one".to_vec());
        bus.publish(b"two".to_vec());
        assert_eq!(bus.dropped(), 1);
        assert_eq!(bus.try_recv().as_deref(), Some(&b"one"[..]));
        assert!(bus.try_recv().is_none());
    }

    #[test]
    fn client_slots_enforce_the_cap_and_release() {
        let bus = TelemetryBus::new(4, 2);
        assert!(bus.try_acquire_client());
        assert!(bus.try_acquire_client());
        assert!(!bus.try_acquire_client());
        bus.release_client();
        assert!(bus.try_acquire_client());
        assert_eq!(bus.active_clients(), 2);
    }
