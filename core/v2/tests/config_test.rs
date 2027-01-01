use std::collections::HashMap;

use strimserver_v2::config::{
    Config, DEFAULT_CONTROLLER_TLS_CA_FILE, DEFAULT_CONTROLLER_TLS_CERT_FILE,
    DEFAULT_CONTROLLER_TLS_KEY_FILE, env_example, parse_env_file,
};

fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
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

fn base_with(extra: &[(&'static str, &'static str)]) -> HashMap<String, String> {
    let mut entries = base();
    entries.extend_from_slice(extra);
    map(&entries)
}

#[test]
fn valid_config_uses_design_defaults() {
    let config = Config::from_map(&base_with(&[])).expect("valid config parses");
    config.validate().expect("valid config validates");

    assert_eq!(config.controller_http_port, 4000);
    assert_eq!(config.srt_port, 9000);
    assert_eq!(config.srt_latency_ms, 200);
    assert_eq!(config.egress_nvenc_preset, "p7");
    assert_eq!(config.egress_audio_bitrate, 160_000);
    assert_eq!(config.stream_target_duration_secs, 0);
    assert!(!config.auth_enabled());
}

#[test]
fn validation_collects_every_error_not_just_the_first() {
    let config = Config::from_map(&base_with(&[
        ("CONTROLLER_HTTP_PORT", "0"),
        ("SRT_LATENCY_MS", "9000"),
        ("EGRESS_NVENC_PRESET", "bogus"),
        ("SCALED_VIDEO_HEIGHT_PIXELS", "3"),
        ("EGRESS_VIDEO_BITRATE", "0"),
    ]))
    .expect("parsing succeeds; validation is separate");

    let errors = config.validate().expect_err("invalid config is rejected");
    assert!(errors.len() >= 5, "collected {} errors", errors.len());

    let variables: Vec<&str> = errors
        .errors()
        .iter()
        .filter_map(|error| error.variable.as_deref())
        .collect();
    for expected in [
        "CONTROLLER_HTTP_PORT",
        "SRT_LATENCY_MS",
        "EGRESS_NVENC_PRESET",
        "SCALED_VIDEO_HEIGHT_PIXELS",
        "EGRESS_VIDEO_BITRATE",
    ] {
        assert!(
            variables.contains(&expected),
            "missing error for {expected}: {variables:?}"
        );
    }
}

#[test]
fn missing_required_variables_are_all_reported() {
    let config = Config::from_map(&HashMap::new()).expect("empty map parses");
    let errors = config.validate().expect_err("empty environment is invalid");

    let joined = errors.to_string();
    for key in [
        "TWITCH_INGEST_SERVER",
        "TWITCH_STREAM_KEY",
        "SRT_PUBLISH_PASSPHRASE",
        "BANDWIDTH_TEST",
    ] {
        assert!(joined.contains(key), "no error for {key}:\n{joined}");
    }
}

#[test]
fn set_but_empty_auth_token_is_a_validation_error() {
    let config = Config::from_map(&base_with(&[("CONTROLLER_AUTH_TOKEN", "   ")]))
        .expect("parses");
    assert!(config.auth_enabled());
    let errors = config.validate().expect_err("whitespace token is invalid");
    assert!(errors
        .errors()
        .iter()
        .any(|error| error.variable.as_deref() == Some("CONTROLLER_AUTH_TOKEN")));
}

#[test]
fn control_and_srt_ports_must_differ() {
    let config = Config::from_map(&base_with(&[
        ("CONTROLLER_HTTP_PORT", "9000"),
        ("STRIMSERVER_SRT_PORT", "9000"),
    ]))
    .expect("parses");
    let errors = config.validate().expect_err("colliding ports are invalid");
    assert!(errors
        .errors()
        .iter()
        .any(|error| error.message.contains("must differ")));
}

#[test]
fn malformed_values_are_collected_at_parse_time() {
    let errors = Config::from_map(&base_with(&[
        ("CONTROLLER_HTTP_PORT", "not-a-port"),
        ("EGRESS_VIDEO_BITRATE", "lots"),
        ("CONTROLLER_BIND_ADDR", "not-an-ip"),
        ("SRT_LATENCY_MS", "12ms"),
    ]))
    .expect_err("parse errors are returned");

    let joined = errors.to_string();
    for key in [
        "CONTROLLER_HTTP_PORT",
        "EGRESS_VIDEO_BITRATE",
        "CONTROLLER_BIND_ADDR",
        "SRT_LATENCY_MS",
    ] {
        assert!(joined.contains(key), "no parse error for {key}:\n{joined}");
    }
}

#[test]
fn bandwidth_truth_table_and_invalid_value() {
    for value in ["1", "true", "YES", "y", "on"] {
        let config = Config::from_map(&base_with(&[("BANDWIDTH_TEST", value)]))
            .unwrap_or_else(|errors| panic!("{value} should parse: {errors}"));
        assert!(config.bandwidth_test, "{value} should be true");
    }
    for value in ["0", "false", "NO", "n", "off"] {
        let config = Config::from_map(&base_with(&[("BANDWIDTH_TEST", value)]))
            .unwrap_or_else(|errors| panic!("{value} should parse: {errors}"));
        assert!(!config.bandwidth_test, "{value} should be false");
    }

    let errors = Config::from_map(&base_with(&[("BANDWIDTH_TEST", "maybe")]))
        .expect_err("invalid boolean is a parse error");
    assert!(errors.to_string().contains("BANDWIDTH_TEST"));
}

#[test]
fn timer_seed_bounds_and_disabling() {
    let disabled = Config::from_map(&base_with(&[("STREAM_TARGET_DURATION", "0s")]))
        .expect("0s parses");
    disabled.validate().expect("0s disables the timer and validates");
    assert_eq!(disabled.stream_target_duration_secs, 0);

    let max = Config::from_map(&base_with(&[("STREAM_TARGET_DURATION", "604800s")]))
        .expect("seven days parses");
    max.validate().expect("seven days is in range");
    assert_eq!(max.stream_target_duration_secs, 604_800);

    let errors = Config::from_map(&base_with(&[("STREAM_TARGET_DURATION", "604801s")]))
        .expect_err("more than seven days is rejected");
    assert!(errors.to_string().contains("STREAM_TARGET_DURATION"));
}

#[test]
fn env_example_keeps_secrets_empty_and_has_frozen_keys() {
    let example = env_example();
    assert!(example.contains("TWITCH_STREAM_KEY=\"\""));
    assert!(example.contains("CONTROLLER_AUTH_TOKEN=\"\""));
    assert!(example.contains("SRT_PUBLISH_PASSPHRASE=\"\""));
    for key in [
        "CONTROLLER_HTTP_PORT=\"4000\"",
        "SRT_LATENCY_MS=\"200\"",
        "EGRESS_NVENC_PRESET=\"p7\"",
        "STREAM_TARGET_DURATION=\"0s\"",
    ] {
        assert!(example.contains(key), "env example missing {key}");
    }
}

#[test]
fn env_file_parser_handles_export_quotes_and_comments() {
    let entries = parse_env_file(
        "# comment\n\n export FOO=\"bar baz\"\nQUX='single value'\nEMPTY=\nDOTTED=1.2s\n",
    )
    .expect("well-formed env file parses");
    assert_eq!(
        entries,
        vec![
            ("FOO".to_string(), "bar baz".to_string()),
            ("QUX".to_string(), "single value".to_string()),
            ("EMPTY".to_string(), String::new()),
            ("DOTTED".to_string(), "1.2s".to_string()),
        ]
    );
    assert!(parse_env_file("BAD KEY=value\n").is_err());
    assert!(parse_env_file("UNTERMINATED=\"value\n").is_err());
}

#[test]
fn reconcile_interval_is_range_validated() {
    for good in ["50ms", "5s", "60s"] {
        let config = Config::from_map(&base_with(&[("CONTROLLER_RECONCILE_INTERVAL", good)]))
            .expect("duration parses");
        config.validate().expect("in-range interval validates");
    }
    for bad in ["49ms", "61s"] {
        let config = Config::from_map(&base_with(&[("CONTROLLER_RECONCILE_INTERVAL", bad)]))
            .expect("duration parses");
        let errors = config.validate().expect_err("out-of-range interval is rejected");
        assert!(
            errors.to_string().contains("CONTROLLER_RECONCILE_INTERVAL"),
            "unexpected errors: {errors}"
        );
    }
}

#[test]
fn removed_inert_knobs_are_absent_from_debug_and_env_example() {
    let config = Config::from_map(&base_with(&[])).expect("valid config parses");
    let debug = format!("{config:?}");
    let example = strimserver_v2::config::env_example();
    for key in [
        "srt_pts_backward_jump_ms",
        "srt_pts_forward_jump_ms",
        "pipeline_decode_queue_frames",
        "pipeline_filter_queue_frames",
        "pipeline_mux_queue_ms",
        "pipeline_mux_queue_bytes",
        "pipeline_audio_queue_ms",
        "pipeline_drop_idr_after_ms",
        "live_join_timeout_ms",
        "enable_single_stage_pipeline",
    ] {
        assert!(!debug.contains(key), "Config::Debug still exposes {key}");
        assert!(!example.contains(key), "env example still lists {key}");
    }
    for env_key in [
        "SRT_PTS_BACKWARD_JUMP_MS",
        "SRT_PTS_FORWARD_JUMP_MS",
        "PIPELINE_DECODE_QUEUE_FRAMES",
        "PIPELINE_FILTER_QUEUE_FRAMES",
        "PIPELINE_MUX_QUEUE_MS",
        "PIPELINE_MUX_QUEUE_BYTES",
        "PIPELINE_AUDIO_QUEUE_MS",
        "PIPELINE_DROP_IDR_AFTER_MS",
        "LIVE_JOIN_TIMEOUT_MS",
        "ENABLE_SINGLE_STAGE_PIPELINE",
    ] {
        assert!(!example.contains(env_key), "env example still lists {env_key}");
    }
}

#[test]
fn derived_shutdown_bound_grows_with_the_gop_and_replaces_stage_stop_timeout() {
    use std::time::Duration;

    let mut small = Config::from_map(&base_with(&[("EGRESS_NVENC_GOP", "60")]))
        .expect("gop 60 parses");
    small.egress_nvenc_gop = 60;
    let mut large = Config::from_map(&base_with(&[("EGRESS_NVENC_GOP", "300")]))
        .expect("gop 300 parses");
    large.egress_nvenc_gop = 300;

    let small_bound = small.derived_shutdown_bound();
    let large_bound = large.derived_shutdown_bound();
    assert!(small_bound > Duration::from_secs(12), "bound includes the SRT receive timeout");
    assert!(
        large_bound > small_bound,
        "longer GOP => longer graceful bound: {large_bound:?} !> {small_bound:?}"
    );

    assert!(!env_example().contains("STAGE_STOP_TIMEOUT"));
}

#[test]
fn zero_controller_actions_buffer_is_rejected() {
    let config = Config::from_map(&base_with(&[("CONTROLLER_ACTIONS_BUFFER_SIZE", "0")]))
        .expect("parsing succeeds; validation is separate");
    let errors = config
        .validate()
        .expect_err("zero capacity must be rejected");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.variable.as_deref() == Some("CONTROLLER_ACTIONS_BUFFER_SIZE")),
        "expected a CONTROLLER_ACTIONS_BUFFER_SIZE error, got {errors}"
    );

    let one = Config::from_map(&base_with(&[("CONTROLLER_ACTIONS_BUFFER_SIZE", "1")]))
        .expect("capacity 1 parses");
    one.validate().expect("capacity 1 is valid");
}

#[test]
fn nvenc_string_fields_are_trimmed_before_validation_and_use() {
    let config = Config::from_map(&base_with(&[
        ("EGRESS_NVENC_PRESET", "  p7  "),
        ("EGRESS_NVENC_TUNE", " hq "),
        ("EGRESS_NVENC_MULTIPASS", " qres "),
    ]))
    .expect("padded values parse");
    assert_eq!(config.egress_nvenc_preset, "p7");
    assert_eq!(config.egress_nvenc_tune, "hq");
    assert_eq!(config.egress_nvenc_multipass, "qres");
    config.validate().expect("trimmed values validate");
}

#[test]
fn instance_idle_defaults_match_contract() {
    use std::time::Duration;

    let config = Config::from_map(&base_with(&[])).expect("valid config parses");
    config.validate().expect("defaults validate");
    assert_eq!(config.instance_idle_grace, Duration::from_secs(600));
    assert_eq!(config.instance_idle_warn, Duration::from_secs(1_200));
    assert_eq!(config.instance_idle_terminate, Duration::from_secs(1_800));
    assert_eq!(
        config.instance_idle_termination_grace,
        Duration::from_secs(60)
    );
}

#[test]
fn instance_idle_explicit_values_parse() {
    use std::time::Duration;

    let config = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_GRACE_DURATION", "90s"),
        ("INSTANCE_IDLE_WARN_DURATION", "2m"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "45m"),
        ("INSTANCE_IDLE_TERMINATION_GRACE_DURATION", "5s"),
    ]))
    .expect("explicit idle durations parse");
    config.validate().expect("explicit idle durations validate");
    assert_eq!(config.instance_idle_grace, Duration::from_secs(90));
    assert_eq!(config.instance_idle_warn, Duration::from_secs(120));
    assert_eq!(config.instance_idle_terminate, Duration::from_secs(2_700));
    assert_eq!(config.instance_idle_termination_grace, Duration::from_secs(5));
}

#[test]
fn instance_idle_zero_terminate_disables_auto_termination() {
    let config = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_TERMINATE_DURATION", "0s"),
        ("INSTANCE_IDLE_WARN_DURATION", "0s"),
        ("INSTANCE_IDLE_GRACE_DURATION", "0s"),
        ("INSTANCE_IDLE_TERMINATION_GRACE_DURATION", "0s"),
    ]))
    .expect("0s durations parse");
    config.validate().expect("disabled terminate allows warn=0 and ordering");
    assert!(config.instance_idle_terminate.is_zero());
    assert!(config.instance_idle_warn.is_zero());

    // Disabled terminate skips the warn <= terminate ordering check entirely.
    let config = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_TERMINATE_DURATION", "0s"),
        ("INSTANCE_IDLE_WARN_DURATION", "1h"),
    ]))
    .expect("parses");
    config.validate().expect("warn > terminate is ignored while disabled");
}

#[test]
fn instance_idle_rejects_bad_syntax_and_negative_values() {
    for (key, value) in [
        ("INSTANCE_IDLE_GRACE_DURATION", "not-a-duration"),
        ("INSTANCE_IDLE_WARN_DURATION", "10"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "-1s"),
        ("INSTANCE_IDLE_TERMINATION_GRACE_DURATION", "-5m"),
    ] {
        let errors = Config::from_map(&base_with(&[(key, value)]))
            .expect_err(&format!("{key}={value} must be rejected at parse time"));
        assert!(
            errors.to_string().contains(key),
            "missing parse error for {key}: {errors}"
        );
    }
}

#[test]
fn instance_idle_rejects_values_above_seven_days() {
    for key in [
        "INSTANCE_IDLE_GRACE_DURATION",
        "INSTANCE_IDLE_WARN_DURATION",
        "INSTANCE_IDLE_TERMINATE_DURATION",
        "INSTANCE_IDLE_TERMINATION_GRACE_DURATION",
    ] {
        let mut entries = base();
        entries.push((key, "169h"));
        let config = Config::from_map(&map(&entries)).expect("169h parses as a duration");
        let errors = config
            .validate()
            .expect_err(&format!("{key}=169h is out of range"));
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some(key)),
            "missing range error for {key}: {errors}"
        );
    }

    let seven_days = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_GRACE_DURATION", "168h"),
        ("INSTANCE_IDLE_WARN_DURATION", "20m"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "30m"),
        ("INSTANCE_IDLE_TERMINATION_GRACE_DURATION", "60s"),
    ]))
    .expect("parses");
    seven_days.validate().expect("168h is in range");
}

#[test]
fn instance_idle_warning_must_not_exceed_terminate_when_enabled() {
    let rejected = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_WARN_DURATION", "31m"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "30m"),
    ]))
    .expect("parses");
    let errors = rejected
        .validate()
        .expect_err("warn > terminate is rejected when enabled");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.variable.as_deref() == Some("INSTANCE_IDLE_WARN_DURATION")),
        "unexpected errors: {errors}"
    );

    let equal = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_WARN_DURATION", "30m"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "30m"),
    ]))
    .expect("parses");
    equal.validate().expect("warn == terminate is allowed");
}

#[test]
fn instance_idle_enabled_rejects_zero_warning() {
    let config = Config::from_map(&base_with(&[
        ("INSTANCE_IDLE_WARN_DURATION", "0s"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "30m"),
    ]))
    .expect("parses");
    let errors = config
        .validate()
        .expect_err("warn=0 is rejected while termination is enabled");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.variable.as_deref() == Some("INSTANCE_IDLE_WARN_DURATION")),
        "unexpected errors: {errors}"
    );
}

#[test]
fn instance_idle_env_example_lists_the_four_documented_keys() {
    let example = env_example();
    assert!(
        example.contains("Instance idle / self-termination"),
        "env example missing the idle group heading"
    );
    for key in [
        "INSTANCE_IDLE_GRACE_DURATION=\"10m\"",
        "INSTANCE_IDLE_WARN_DURATION=\"20m\"",
        "INSTANCE_IDLE_TERMINATE_DURATION=\"30m\"",
        "INSTANCE_IDLE_TERMINATION_GRACE_DURATION=\"60s\"",
    ] {
        assert!(example.contains(key), "env example missing {key}");
    }
}

#[test]
fn instance_idle_config_debug_exposes_duration_fields() {
    let config = Config::from_map(&base_with(&[])).expect("parses");
    let debug = format!("{config:?}");
    for field in [
        "instance_idle_grace",
        "instance_idle_warn",
        "instance_idle_terminate",
        "instance_idle_termination_grace",
    ] {
        assert!(debug.contains(field), "Config::Debug missing {field}");
    }
}

#[test]
fn instance_idle_rejects_sub_second_durations() {
    for (key, value) in [
        ("INSTANCE_IDLE_GRACE_DURATION", "500ms"),
        ("INSTANCE_IDLE_WARN_DURATION", "1.5s"),
        ("INSTANCE_IDLE_TERMINATE_DURATION", "1500ms"),
        ("INSTANCE_IDLE_TERMINATION_GRACE_DURATION", "2.5s"),
    ] {
        let config = Config::from_map(&base_with(&[(key, value)]))
            .expect("sub-second duration parses as a Go duration");
        let errors = config
            .validate()
            .expect_err(&format!("{key}={value} must be rejected as sub-second"));
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some(key)),
            "missing whole-seconds error for {key}: {errors}"
        );
    }
}

#[test]
fn tls_latency_probe_defaults() {
    let config = Config::from_map(&base_with(&[])).expect("valid config parses");
    config.validate().expect("valid config validates");
    assert_eq!(
        config.controller_tls_cert_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_CERT_FILE)
    );
    assert_eq!(
        config.controller_tls_key_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_KEY_FILE)
    );
    assert_eq!(
        config.controller_tls_ca_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_CA_FILE)
    );
    assert_eq!(
        config.ingest_credential_client_cns,
        vec!["streamer-mac".to_string()]
    );
    assert_eq!(config.srt_latency_floor_ms, 20);
    assert_eq!(config.udp_probe_port, 9001);
    assert_eq!(config.latency_formula_multiplier, 4);
    assert_eq!(config.latency_formula_offset_ms, 20);
    assert_eq!(config.latency_formula_min_ms, 60);
    assert_eq!(config.latency_formula_max_ms, 1000);
    assert_eq!(config.srt_port, 9000);
    assert_eq!(config.srt_latency_ms, 200);
}

#[test]
fn tls_latency_probe_overrides() {
    let config = Config::from_map(&base_with(&[
        ("CONTROLLER_TLS_CERT_FILE", "/etc/strim/server.crt"),
        ("CONTROLLER_TLS_KEY_FILE", "/etc/strim/server.key"),
        ("CONTROLLER_TLS_CA_FILE", "/etc/strim/ca.crt"),
        ("INGEST_CREDENTIAL_CLIENT_CNS", " streamer-mac , desk-ipad "),
        ("SRT_LATENCY_FLOOR_MS", "40"),
        ("UDP_PROBE_PORT", "9100"),
        ("LATENCY_FORMULA_MULTIPLIER", "6"),
        ("LATENCY_FORMULA_OFFSET_MS", "25"),
        ("LATENCY_FORMULA_MIN_MS", "80"),
        ("LATENCY_FORMULA_MAX_MS", "2000"),
    ]))
    .expect("valid config parses");
    config.validate().expect("valid config validates");
    assert_eq!(
        config.controller_tls_cert_file,
        std::path::PathBuf::from("/etc/strim/server.crt")
    );
    assert_eq!(
        config.controller_tls_key_file,
        std::path::PathBuf::from("/etc/strim/server.key")
    );
    assert_eq!(
        config.controller_tls_ca_file,
        std::path::PathBuf::from("/etc/strim/ca.crt")
    );
    assert_eq!(
        config.ingest_credential_client_cns,
        vec!["streamer-mac".to_string(), "desk-ipad".to_string()]
    );
    assert_eq!(config.srt_latency_floor_ms, 40);
    assert_eq!(config.udp_probe_port, 9100);
    assert_eq!(config.latency_formula_multiplier, 6);
    assert_eq!(config.latency_formula_offset_ms, 25);
    assert_eq!(config.latency_formula_min_ms, 80);
    assert_eq!(config.latency_formula_max_ms, 2000);
}

#[test]
fn tls_paths_default_when_blank_or_whitespace() {
    let config = Config::from_map(&base_with(&[
        ("CONTROLLER_TLS_CERT_FILE", ""),
        ("CONTROLLER_TLS_KEY_FILE", "   "),
        ("CONTROLLER_TLS_CA_FILE", ""),
    ]))
    .expect("valid config parses");
    config.validate().expect("valid config validates");
    assert_eq!(
        config.controller_tls_cert_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_CERT_FILE)
    );
    assert_eq!(
        config.controller_tls_key_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_KEY_FILE)
    );
    assert_eq!(
        config.controller_tls_ca_file,
        std::path::PathBuf::from(DEFAULT_CONTROLLER_TLS_CA_FILE)
    );
}

#[test]
fn empty_cn_allowlist_denies_all() {
    for value in ["", "   ", "\t"] {
        let config = Config::from_map(&base_with(&[("INGEST_CREDENTIAL_CLIENT_CNS", value)]))
            .expect("blank allowlist parses");
        config.validate().expect("blank allowlist validates");
        assert!(
            config.ingest_credential_client_cns.is_empty(),
            "allowlist for {value:?} should be empty"
        );
    }
}

#[test]
fn malformed_cn_allowlists_are_rejected() {
    for value in [
        "streamer-mac,,desk-ipad",
        ",",
        "streamer-mac,",
        ",streamer-mac",
        "streamer\nmac",
    ] {
        let errors = Config::from_map(&base_with(&[("INGEST_CREDENTIAL_CLIENT_CNS", value)]))
            .expect_err("malformed allowlist must be rejected");
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some("INGEST_CREDENTIAL_CLIENT_CNS")),
            "missing allowlist error for {value:?}: {errors}"
        );
    }
    let mut entries = map(&base());
    entries.insert("INGEST_CREDENTIAL_CLIENT_CNS".to_string(), "a".repeat(65));
    let errors = Config::from_map(&entries).expect_err("overlong CN must be rejected");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.variable.as_deref() == Some("INGEST_CREDENTIAL_CLIENT_CNS")),
        "missing allowlist error for overlong CN: {errors}"
    );
}

#[test]
fn latency_and_probe_bounds() {
    let parse = |key: &str, value: &str| {
        let mut entries = map(&base());
        entries.insert(key.to_string(), value.to_string());
        if key == "LATENCY_FORMULA_MIN_MS" {
            entries.insert("LATENCY_FORMULA_MAX_MS".to_string(), "8000".to_string());
        }
        if key == "LATENCY_FORMULA_MAX_MS" {
            entries.insert("LATENCY_FORMULA_MIN_MS".to_string(), "1".to_string());
        }
        Config::from_map(&entries).expect("numeric value parses")
    };
    for (key, values) in [
        ("SRT_LATENCY_FLOOR_MS", vec!["1", "8000"]),
        ("UDP_PROBE_PORT", vec!["1", "65535"]),
        ("LATENCY_FORMULA_MULTIPLIER", vec!["1", "100"]),
        ("LATENCY_FORMULA_OFFSET_MS", vec!["0", "8000"]),
        ("LATENCY_FORMULA_MIN_MS", vec!["1", "8000"]),
        ("LATENCY_FORMULA_MAX_MS", vec!["1", "8000"]),
    ] {
        for value in values {
            let config = parse(key, value);
            config
                .validate()
                .unwrap_or_else(|errors| panic!("{key}={value} must validate: {errors}"));
        }
    }
    for (key, values) in [
        ("SRT_LATENCY_FLOOR_MS", vec!["0", "8001"]),
        ("UDP_PROBE_PORT", vec!["0"]),
        ("LATENCY_FORMULA_MULTIPLIER", vec!["0", "101"]),
        ("LATENCY_FORMULA_OFFSET_MS", vec!["8001"]),
        ("LATENCY_FORMULA_MIN_MS", vec!["0"]),
        ("LATENCY_FORMULA_MAX_MS", vec!["8001"]),
    ] {
        for value in values {
            let config = parse(key, value);
            let errors = config.validate().expect_err("out-of-range value is rejected");
            assert!(
                errors
                    .errors()
                    .iter()
                    .any(|error| error.variable.as_deref() == Some(key)),
                "missing range error for {key}={value}: {errors}"
            );
        }
    }
}

#[test]
fn latency_formula_min_must_not_exceed_max() {
    let config = Config::from_map(&base_with(&[
        ("LATENCY_FORMULA_MIN_MS", "700"),
        ("LATENCY_FORMULA_MAX_MS", "600"),
    ]))
    .expect("config parses");
    let errors = config.validate().expect_err("inverted range is rejected");
    assert!(
        errors
            .errors()
            .iter()
            .any(|error| error.variable.as_deref() == Some("LATENCY_FORMULA_MIN_MS")),
        "missing inverted range error: {errors}"
    );
}

#[test]
fn malformed_latency_and_probe_values_are_rejected() {
    for (key, value) in [
        ("SRT_LATENCY_FLOOR_MS", "abc"),
        ("SRT_LATENCY_FLOOR_MS", "-1"),
        ("UDP_PROBE_PORT", "70000"),
        ("UDP_PROBE_PORT", "probe"),
        ("LATENCY_FORMULA_MULTIPLIER", "4.5"),
        ("LATENCY_FORMULA_OFFSET_MS", "-5"),
        ("LATENCY_FORMULA_MIN_MS", ""),
        ("LATENCY_FORMULA_MAX_MS", "ten"),
    ] {
        let errors = Config::from_map(&base_with(&[(key, value)]))
            .expect_err("malformed numeric value is rejected");
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some(key)),
            "missing parse error for {key}={value}: {errors}"
        );
    }
}

#[test]
fn env_example_lists_tls_and_latency_probe_configuration() {
    let example = env_example();
    assert!(example.contains(&format!(
        "CONTROLLER_TLS_CERT_FILE=\"{}\"",
        DEFAULT_CONTROLLER_TLS_CERT_FILE
    )));
    assert!(example.contains(&format!(
        "CONTROLLER_TLS_KEY_FILE=\"{}\"",
        DEFAULT_CONTROLLER_TLS_KEY_FILE
    )));
    assert!(example.contains(&format!(
        "CONTROLLER_TLS_CA_FILE=\"{}\"",
        DEFAULT_CONTROLLER_TLS_CA_FILE
    )));
    assert!(example.contains("INGEST_CREDENTIAL_CLIENT_CNS=\"streamer-mac\""));
    assert!(example.contains("SRT_LATENCY_FLOOR_MS=\"20\""));
    assert!(example.contains("UDP_PROBE_PORT=\"9001\""));
    assert!(example.contains("LATENCY_FORMULA_MULTIPLIER=\"4\""));
    assert!(example.contains("LATENCY_FORMULA_OFFSET_MS=\"20\""));
    assert!(example.contains("LATENCY_FORMULA_MIN_MS=\"60\""));
    assert!(example.contains("LATENCY_FORMULA_MAX_MS=\"1000\""));
}

#[test]
fn telemetry_clock_anchoring_and_obs_sei_uuid_defaults_are_configured() {
    let config = Config::from_map(&base_with(&[])).expect("valid config parses");
    config.validate().expect("valid config validates");
    assert_eq!(config.telemetry_clock_anchor_seconds, 10);
    assert_eq!(config.telemetry_clock_step_warn_ms, 500);
    assert_eq!(
        config.obs_sei_uuid,
        strimserver_v2::config::DEFAULT_OBS_SEI_UUID
    );
    assert_eq!(
        strimserver_v2::media::sei::parse_uuid(&config.obs_sei_uuid),
        Some(strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID)
    );
    let example = env_example();
    assert!(example.contains("TELEMETRY_CLOCK_ANCHOR_SECONDS=\"10\""));
    assert!(example.contains("TELEMETRY_CLOCK_STEP_WARN_MS=\"500\""));
    assert!(example.contains(&format!(
        "OBS_SEI_UUID=\"{}\"",
        strimserver_v2::config::DEFAULT_OBS_SEI_UUID
    )));

    let custom = Config::from_map(&base_with(&[
        ("TELEMETRY_CLOCK_ANCHOR_SECONDS", "30"),
        ("TELEMETRY_CLOCK_STEP_WARN_MS", "1500"),
        (
            "OBS_SEI_UUID",
            "00112233445566778899aabbccddeeff",
        ),
    ]))
    .expect("custom values parse");
    custom.validate().expect("custom values validate");
    assert_eq!(custom.telemetry_clock_anchor_seconds, 30);
    assert_eq!(custom.telemetry_clock_step_warn_ms, 1500);
    assert_eq!(
        strimserver_v2::media::sei::parse_uuid(&custom.obs_sei_uuid),
        Some([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ])
    );
}

#[test]
fn telemetry_clock_anchor_validation_rejects_boundary_violations() {
    for (key, value) in [
        ("TELEMETRY_CLOCK_ANCHOR_SECONDS", "0"),
        ("TELEMETRY_CLOCK_ANCHOR_SECONDS", "3601"),
        ("TELEMETRY_CLOCK_STEP_WARN_MS", "0"),
        ("TELEMETRY_CLOCK_STEP_WARN_MS", "600001"),
        ("OBS_SEI_UUID", "not-a-uuid"),
        ("OBS_SEI_UUID", "73747269-6d73-6572-7665-72000000000"),
    ] {
        let config = Config::from_map(&base_with(&[(key, value)]))
            .expect("value parses before validation");
        let errors = config.validate().expect_err("out-of-range value is rejected");
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some(key)),
            "missing validation error for {key}={value}: {errors}"
        );
    }
    for (key, value) in [
        ("TELEMETRY_CLOCK_ANCHOR_SECONDS", "ten"),
        ("TELEMETRY_CLOCK_STEP_WARN_MS", "-5"),
    ] {
        let errors = Config::from_map(&base_with(&[(key, value)]))
            .expect_err("malformed numeric value is rejected");
        assert!(
            errors
                .errors()
                .iter()
                .any(|error| error.variable.as_deref() == Some(key)),
            "missing parse error for {key}={value}: {errors}"
        );
    }
}
