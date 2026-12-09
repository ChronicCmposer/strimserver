//! CONTRACT §2: `config::Config` loading, validation, and env-example
//! generation. Exercises collected (not first-error) validation and the
//! frozen required-variable / range / choice rules.

use std::collections::HashMap;

use strimserver_v2::config::{Config, env_example, parse_env_file};

fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

/// The smallest environment that passes `validate()`.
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

    // The removed operator knob must not reappear in the generated env docs.
    assert!(!env_example().contains("STAGE_STOP_TIMEOUT"));
}

#[test]
fn zero_controller_actions_buffer_is_rejected() {
    // A zero-capacity channel is a rendezvous channel: `/control`'s `try_send`
    // would only succeed when the control thread is already blocked in recv.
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
    // Validation compares the trimmed value; storage must match so an
    // operator's padded preset is not passed to ffmpeg with embedded spaces.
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
