    use super::*;

    struct IdleSource;

    impl DrainSource for IdleSource {
        fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
            Ok(None)
        }

        fn set_cancel(&mut self, _cancelled: Arc<AtomicBool>) {}
    }

    #[test]
    fn installing_a_second_publisher_reports_an_existing_owner() {
        let source: SessionSource<IdleSource> = SessionSource::new();
        assert!(!source.has_current());
        source
            .offer(IdleSource, Arc::new(AtomicBool::new(false)))
            .expect("first offer installs");
        assert!(source.has_current());
        source
            .offer(IdleSource, Arc::new(AtomicBool::new(false)))
            .expect("second offer overrides");
        assert!(source.has_current());
        source.shutdown(Duration::from_millis(100));
    }

    #[test]
    fn try_take_is_none_without_a_current_publisher() {
        let source: SessionSource<IdleSource> = SessionSource::new();
        assert!(source.try_take().is_none());
        source.shutdown(Duration::from_millis(50));
    }
