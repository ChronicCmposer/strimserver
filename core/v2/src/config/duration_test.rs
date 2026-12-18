    use super::*;

    #[test]
    fn parses_common_units() {
        assert_eq!(parse_go_duration("5s").unwrap(), Duration::from_secs(5));
        assert_eq!(
            parse_go_duration("1h30m").unwrap(),
            Duration::from_secs(5400)
        );
        assert_eq!(
            parse_go_duration("250ms").unwrap(),
            Duration::from_millis(250)
        );
        assert_eq!(
            parse_go_duration("1.5s").unwrap(),
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn zero_and_negative() {
        assert_eq!(parse_go_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_go_duration("0s").unwrap(), Duration::ZERO);
        assert!(parse_go_duration("-1s").is_err());
    }

    #[test]
    fn rejects_missing_units_and_junk() {
        assert!(parse_go_duration("5").is_err());
        assert!(parse_go_duration("").is_err());
        assert!(parse_go_duration("5x").is_err());
    }

    #[test]
    fn timer_rounds_up_and_caps() {
        assert_eq!(parse_timer_duration("1.2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_timer_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_timer_duration("").unwrap(), Duration::ZERO);
        assert!(parse_timer_duration("604801s").is_err());
        assert!(parse_timer_duration("-1s").is_err());
        assert_eq!(
            parse_timer_duration("604800s").unwrap(),
            Duration::from_secs(604_800)
        );
    }
