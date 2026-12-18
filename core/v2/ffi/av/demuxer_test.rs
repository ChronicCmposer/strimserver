    use super::*;
    use crate::media::source::Deadline;

    #[test]
    fn opening_a_missing_url_returns_a_bounded_error() {
        let started = std::time::Instant::now();
        let deadline = Arc::new(Deadline::with_timeout(Duration::from_millis(500)));
        let result = InputDemuxer::open_with_options(
            "/nonexistent/strimserver-w6-no-input.ts",
            None,
            &[],
            deadline,
        );
        assert!(result.is_err(), "a missing input must fail");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the open path must be bounded"
        );
    }
