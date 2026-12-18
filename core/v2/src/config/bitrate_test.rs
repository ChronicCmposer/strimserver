    use super::*;

    #[test]
    fn parses_suffixes() {
        assert_eq!(parse_bitrate("2500k").unwrap(), 2_500_000);
        assert_eq!(parse_bitrate("160K").unwrap(), 160_000);
        assert_eq!(parse_bitrate("4M").unwrap(), 4_000_000);
        assert_eq!(parse_bitrate("1G").unwrap(), 1_000_000_000);
        assert_eq!(parse_bitrate("9000").unwrap(), 9_000);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse_bitrate("").is_err());
        assert!(parse_bitrate("k").is_err());
        assert!(parse_bitrate("12mb").is_err());
        assert!(parse_bitrate("1.5M").is_err());
        assert!(parse_bitrate("-1k").is_err());
    }
