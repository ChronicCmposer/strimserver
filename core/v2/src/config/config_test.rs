    use super::*;

    fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn base() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "TWITCH_INGEST_SERVER",
                "ingest.global-contribute.live-video.net",
            ),
            ("TWITCH_STREAM_KEY", "secret-key"),
            ("BANDWIDTH_TEST", "false"),
            ("SRT_PUBLISH_PASSPHRASE", "pass"),
        ]
    }

    #[test]
    fn defaults_match_design() {
        let config = Config::from_map(&map(&base())).unwrap();
        config.validate().unwrap();
        assert_eq!(config.controller_http_port, 4000);
        assert_eq!(config.srt_latency_ms, 200);
        assert_eq!(config.egress_nvenc_preset, "p7");
    }

    #[test]
    fn collects_multiple_errors() {
        let mut entries = base();
        entries.push(("CONTROLLER_HTTP_PORT", "0"));
        entries.push(("SRT_LATENCY_MS", "9000"));
        entries.push(("EGRESS_NVENC_PRESET", "bogus"));
        let config = Config::from_map(&map(&entries)).unwrap();
        let errors = config.validate().unwrap_err();
        assert!(errors.len() >= 3);
    }

    #[test]
    fn bandwidth_truth_table() {
        for value in ["1", "true", "YES", "y", "on"] {
            let mut entries = base();
            entries[2] = ("BANDWIDTH_TEST", value);
            let config = Config::from_map(&map(&entries)).unwrap();
            assert!(config.bandwidth_test, "{value} should be true");
        }
        for value in ["0", "false", "NO", "n", "off"] {
            let mut entries = base();
            entries[2] = ("BANDWIDTH_TEST", value);
            let config = Config::from_map(&map(&entries)).unwrap();
            assert!(!config.bandwidth_test, "{value} should be false");
        }
        let mut entries = base();
        entries[2] = ("BANDWIDTH_TEST", "maybe");
        assert!(Config::from_map(&map(&entries)).is_err());
    }

    #[test]
    fn env_example_keeps_secrets_empty() {
        let example = env_example();
        assert!(example.contains("TWITCH_STREAM_KEY=\"\""));
        assert!(example.contains("CONTROLLER_AUTH_TOKEN=\"\""));
        assert!(example.contains("SRT_PUBLISH_PASSPHRASE=\"\""));
        assert!(example.contains("SRT_LATENCY_MS=\"200\""));
        assert!(example.contains("EGRESS_NVENC_PRESET=\"p7\""));
    }
