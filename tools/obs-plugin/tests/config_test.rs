use strimserver_obs::config::*;

#[test]
fn defaults_mirror_live_obs_settings() {
    let mut config = StreamerConfig::default();
    assert_eq!(config.schema_version, 1);
    assert_eq!(config.server.host, "");
    assert_eq!(config.server.controller_port, 4000);
    assert_eq!(config.server.request_timeout_ms, 5000);
    assert_eq!(config.video.codec, VideoCodec::Hevc);
    assert_eq!(config.video.profile, "main10");
    assert_eq!(config.video.pixel_format, PixelFormat::P010Le);
    assert_eq!(config.video.width, 3840);
    assert_eq!(config.video.height, 2160);
    assert_eq!(config.video.fps, 60);
    assert_eq!(config.video.bitrate_kbps, 40_000);
    assert!(config.video.constant_bit_rate);
    assert_eq!(config.video.gop_size, 120);
    assert_eq!(config.video.bframes, 0);
    assert!(config.video.realtime);
    assert_eq!(config.video.colorspace, "bt709");
    assert_eq!(config.video.color_primaries, "bt709");
    assert_eq!(config.video.color_trc, "bt709");
    assert_eq!(config.video.color_range, ColorRange::Tv);
    assert_eq!(config.audio.codec, AudioCodec::AacLc);
    assert_eq!(config.audio.sample_rate, 48_000);
    assert_eq!(config.audio.channels, 2);
    assert_eq!(config.audio.bitrate_kbps, 320);
    assert_eq!(config.audio.aac_at_mode, 0);
    assert_eq!(config.mux.program_number, 1);
    assert_eq!(config.mux.transport_stream_id, 1);
    assert_eq!(config.mux.pmt_pid, 0x1000);
    assert_eq!(config.mux.video_pid, 0x0100);
    assert_eq!(config.mux.audio_pid, 0x0101);
    assert_eq!(config.sei.uuid, DEFAULT_SEI_UUID);
    assert_eq!(config.sei.flags, 0);
    assert_eq!(config.probe.port, 9001);
    assert_eq!(config.probe.count, 5);
    assert_eq!(config.probe.timeout_ms, 500);
    assert_eq!(config.srt.input_bw_bytes_per_sec, 5_040_000);
    assert_eq!(config.srt.max_bw_bytes_per_sec, 0);
    assert_eq!(config.srt.overhead_bw_percent, 25);
    assert_eq!(config.srt.timeout_ms, 320);
    assert!(config.srt.tlpktdrop);
    assert_eq!(config.egress_interface, "auto");
    assert_eq!(config.reconnect.initial_backoff_ms, 500);
    assert_eq!(config.reconnect.max_backoff_ms, 8000);
    assert_eq!(config.reconnect.multiplier, 2);
    assert_eq!(config.reconnect.max_retries, None);
    assert!(config.validate().is_err());
    config.server.host = "controller.example.test".to_owned();
    config.validate().expect("defaults validate once server.host is set");
}

#[test]
fn requires_server_host_without_default() {
    for text in [
        "{}",
        r#"{"server":{}}"#,
        r#"{"server":{"controller_port":4000}}"#,
    ] {
        let error = StreamerConfig::from_json_str(text).expect_err("missing server.host");
        assert!(matches!(error, ConfigError::Invalid(_)), "{text}");
        assert!(
            error
                .to_string()
                .contains("server.host is required in streamer.json"),
            "{text}: {error}"
        );
    }
}

#[test]
fn rejects_empty_server_host() {
    for text in [
        r#"{"server":{"host":""}}"#,
        r#"{"server":{"host":"   "}}"#,
    ] {
        let error = StreamerConfig::from_json_str(text).expect_err("empty server.host");
        assert!(matches!(error, ConfigError::Invalid(_)), "{text}");
        assert!(error.to_string().contains("server.host"), "{text}: {error}");
    }
}

#[test]
fn fill_missing_keys_never_synthesizes_server_host() {
    let mut value: serde_json::Value =
        serde_json::from_str(r#"{"server":{"controller_port":4000}}"#).expect("json");
    let added = fill_missing_keys(&mut value).expect("fill");
    assert!(!added.contains(&"server.host".to_owned()));
    assert!(value["server"].get("host").is_none());
    let defaults = default_config_value().expect("default config value");
    assert!(defaults["server"].get("host").is_none());
}

#[test]
fn fills_missing_keys_additively_and_preserves_existing_values() {
    let input = r#"{
        "server": {"host": "192.168.1.10"},
        "video": {"bitrate_kbps": 22000},
        "egress_interface": "en0"
    }"#;
    let mut value: serde_json::Value = serde_json::from_str(input).expect("json");
    let added = fill_missing_keys(&mut value).expect("fill");
    assert!(added.contains(&"server.controller_port".to_owned()));
    assert!(added.contains(&"video.gop_size".to_owned()));
    assert!(added.contains(&"sei".to_owned()));
    assert!(added.contains(&"probe".to_owned()));
    assert!(!added.contains(&"server.host".to_owned()));
    assert!(!added.contains(&"video.bitrate_kbps".to_owned()));
    assert!(!added.contains(&"egress_interface".to_owned()));
    assert!(fill_missing_keys(&mut value).expect("second fill").is_empty());

    let config = StreamerConfig::from_json_str(input).expect("config parses with defaults");
    assert_eq!(config.server.host, "192.168.1.10");
    assert_eq!(config.server.controller_port, 4000);
    assert_eq!(config.server.request_timeout_ms, 5000);
    assert_eq!(config.video.bitrate_kbps, 22000);
    assert_eq!(config.video.gop_size, 120);
    assert_eq!(config.video.codec, VideoCodec::Hevc);
    assert_eq!(config.egress_interface, "en0");
    assert_eq!(config.probe.count, 5);
}

#[test]
fn rejects_unknown_enum_values_and_non_object_roots() {
    assert!(matches!(
        StreamerConfig::from_json_str("[]"),
        Err(ConfigError::Invalid(_))
    ));
    assert!(matches!(
        StreamerConfig::from_json_str(
            "{\"server\":{\"host\":\"controller.example.test\"},\"video\":{\"codec\":\"av1\"}}"
        ),
        Err(ConfigError::Json(_))
    ));
    assert!(matches!(
        StreamerConfig::from_json_str(
            "{\"server\":{\"host\":\"controller.example.test\"},\"audio\":{\"codec\":\"opus\"}}"
        ),
        Err(ConfigError::Json(_))
    ));
    assert!(matches!(
        StreamerConfig::from_json_str(
            "{\"server\":{\"host\":\"controller.example.test\"},\"video\":{\"color_range\":\"studio\"}}"
        ),
        Err(ConfigError::Json(_))
    ));
}

#[test]
fn validates_each_invalid_config_field() {
    let cases: Vec<(&str, Box<dyn Fn(&mut StreamerConfig)>)> = vec![
        ("schema_version", Box::new(|c| c.schema_version = 2)),
        ("server.host", Box::new(|c| c.server.host = "  ".to_owned())),
        ("server.controller_port", Box::new(|c| c.server.controller_port = 0)),
        ("server.request_timeout_ms", Box::new(|c| c.server.request_timeout_ms = 0)),
        ("server.request_timeout_ms", Box::new(|c| c.server.request_timeout_ms = 600_001)),
        ("video.profile", Box::new(|c| c.video.profile = String::new())),
        ("video.width", Box::new(|c| c.video.width = 0)),
        ("video.height", Box::new(|c| c.video.height = 0)),
        ("video.fps", Box::new(|c| c.video.fps = 0)),
        ("video.bitrate_kbps", Box::new(|c| c.video.bitrate_kbps = 0)),
        ("video.gop_size", Box::new(|c| c.video.gop_size = 0)),
        ("video.colorspace", Box::new(|c| c.video.colorspace.clear())),
        ("video.color_primaries", Box::new(|c| c.video.color_primaries.clear())),
        ("video.color_trc", Box::new(|c| c.video.color_trc.clear())),
        ("audio.sample_rate", Box::new(|c| c.audio.sample_rate = 0)),
        ("audio.channels", Box::new(|c| c.audio.channels = 0)),
        ("audio.channels", Box::new(|c| c.audio.channels = 9)),
        ("audio.bitrate_kbps", Box::new(|c| c.audio.bitrate_kbps = 0)),
        ("mux.program_number", Box::new(|c| c.mux.program_number = 0)),
        ("mux.pmt_pid", Box::new(|c| c.mux.pmt_pid = 0)),
        ("mux.video_pid", Box::new(|c| c.mux.video_pid = 0x1fff)),
        ("mux.audio_pid", Box::new(|c| c.mux.audio_pid = 0x1fff)),
        ("mux", Box::new(|c| c.mux.audio_pid = c.mux.video_pid)),
        ("sei.uuid", Box::new(|c| c.sei.uuid = "bad".to_owned())),
        ("probe.port", Box::new(|c| c.probe.port = 0)),
        ("probe.count", Box::new(|c| c.probe.count = 0)),
        ("probe.count", Box::new(|c| c.probe.count = 101)),
        ("probe.timeout_ms", Box::new(|c| c.probe.timeout_ms = 0)),
        ("srt.input_bw_bytes_per_sec", Box::new(|c| c.srt.input_bw_bytes_per_sec = 0)),
        ("srt.overhead_bw_percent", Box::new(|c| c.srt.overhead_bw_percent = 101)),
        ("srt.timeout_ms", Box::new(|c| c.srt.timeout_ms = 0)),
        ("egress_interface", Box::new(|c| c.egress_interface.clear())),
        ("reconnect.initial_backoff_ms", Box::new(|c| c.reconnect.initial_backoff_ms = 0)),
        ("reconnect.max_backoff_ms", Box::new(|c| c.reconnect.max_backoff_ms = 499)),
        ("reconnect.multiplier", Box::new(|c| c.reconnect.multiplier = 0)),
        ("reconnect.max_retries", Box::new(|c| c.reconnect.max_retries = Some(0))),
    ];
    for (field, mutate) in cases {
        let mut config = StreamerConfig::default();
        config.server.host = "controller.example.test".to_owned();
        mutate(&mut config);
        let error = config.validate().expect_err(field);
        match error {
            ConfigError::Invalid(message) => assert!(
                message.starts_with(field),
                "expected field {field}, got {message}"
            ),
            other => panic!("unexpected error type for {field}: {other:?}"),
        }
    }
}

#[test]
fn accepts_overridden_configuration_and_documented_aliases() {
    let text = r#"{
        "schema_version": 1,
        "server": {"host": "controller.example.test", "controller_port": 8443, "request_timeout_ms": 2500},
        "video": {
            "codec": "h264",
            "profile": "high",
            "pixel_format": "nv12",
            "width": 1920,
            "height": 1080,
            "fps": 30,
            "bitrate_kbps": 8000,
            "constant_bit_rate": false,
            "gop_size": 60,
            "bframes": 2,
            "realtime": false,
            "colorspace": "bt709",
            "color_primaries": "bt709",
            "color_trc": "bt709",
            "color_range": "full"
        },
        "audio": {"codec": "aac-lc", "sample_rate": 44100, "channels": 1, "bitrate_kbps": 128, "aac_at_mode": 1},
        "mux": {"program_number": 2, "transport_stream_id": 7, "pmt_pid": 4097, "video_pid": 256, "audio_pid": 257},
        "sei": {"uuid": "deadbeef-cafe-babe-0123-456789abcdef", "flags": 3},
        "probe": {"port": 9101, "count": 10, "timeout_ms": 250},
        "srt": {"input_bw_bytes_per_sec": 1000000, "max_bw_bytes_per_sec": 2000000, "overhead_bw_percent": 10, "timeout_ms": 100, "tlpktdrop": false},
        "egress_interface": "en5",
        "reconnect": {"initial_backoff_ms": 100, "max_backoff_ms": 1000, "multiplier": 3, "max_retries": 4}
    }"#;
    let config = StreamerConfig::from_json_str(text).expect("override config");
    assert_eq!(config.video.codec, VideoCodec::H264);
    assert_eq!(config.video.pixel_format, PixelFormat::Nv12);
    assert_eq!(config.video.color_range, ColorRange::Full);
    assert_eq!(config.audio.codec, AudioCodec::AacLc);
    assert_eq!(config.sei.flags, 3);
    assert_eq!(config.reconnect.max_retries, Some(4));
    assert_eq!(config.egress_interface, "en5");
    assert_eq!(config.server.request_timeout_ms, 2500);
}

#[test]
fn default_config_json_omits_required_server_host_and_round_trips_with_host() {
    let json = default_config_json().expect("default json");
    assert!(json.contains("\"schema_version\": 1"));
    assert!(json.contains("\"egress_interface\": \"auto\""));
    assert!(!json.contains("\"host\""));
    let missing = StreamerConfig::from_json_str(&json).expect_err("missing host");
    assert!(
        missing
            .to_string()
            .contains("server.host is required in streamer.json")
    );
    let mut value: serde_json::Value = serde_json::from_str(&json).expect("json value");
    value["server"]["host"] = serde_json::Value::String("controller.example.test".to_owned());
    let text = serde_json::to_string(&value).expect("encode");
    let config = StreamerConfig::from_json_str(&text).expect("round trip with host");
    assert_eq!(config.server.host, "controller.example.test");
    assert_eq!(config.server.controller_port, 4000);
}
