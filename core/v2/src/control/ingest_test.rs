use super::*;

fn probe(max_rtt_us: u64) -> ProbeSummary {
    ProbeSummary {
        sent: 5,
        received: 5,
        min_rtt_us: 0,
        median_rtt_us: 0,
        max_rtt_us,
    }
}

fn default_formula() -> LatencyFormula {
    LatencyFormula {
        multiplier: 4,
        offset_ms: 20,
        min_ms: 60,
        max_ms: 1000,
    }
}

#[test]
fn latency_formula_clamps_and_rounds_up() {
    let formula = default_formula();
    assert_eq!(formula.latency_ms(&probe(0)).expect("valid probe"), 60);
    assert_eq!(formula.latency_ms(&probe(1_000)).expect("valid probe"), 60);
    assert_eq!(formula.latency_ms(&probe(12_600)).expect("valid probe"), 71);
    assert_eq!(formula.latency_ms(&probe(25_000)).expect("valid probe"), 120);
    assert_eq!(
        formula.latency_ms(&probe(2_000_000)).expect("valid probe"),
        1000
    );
    assert_eq!(
        formula.latency_ms(&probe(u64::MAX)).expect("valid probe"),
        1000
    );
}

#[test]
fn latency_formula_honors_configured_constants() {
    let formula = LatencyFormula {
        multiplier: 2,
        offset_ms: 10,
        min_ms: 20,
        max_ms: 50,
    };
    assert_eq!(formula.latency_ms(&probe(0)).expect("valid probe"), 20);
    assert_eq!(formula.latency_ms(&probe(10_000)).expect("valid probe"), 30);
    assert_eq!(
        formula.latency_ms(&probe(100_000)).expect("valid probe"),
        50
    );
    let floor_only = LatencyFormula {
        multiplier: 2,
        offset_ms: 0,
        min_ms: 5,
        max_ms: 50,
    };
    assert_eq!(floor_only.latency_ms(&probe(0)).expect("valid probe"), 5);
}

#[test]
fn latency_formula_rejects_all_loss_probe() {
    let formula = default_formula();
    let mut lost = probe(0);
    lost.received = 0;
    assert_eq!(
        formula.latency_ms(&lost),
        Err(IngestError::NoProbeResponses)
    );
}

#[test]
fn probe_validation_distinguishes_all_loss_from_malformed_summaries() {
    let lost = ProbeSummary {
        sent: 5,
        received: 0,
        min_rtt_us: 0,
        median_rtt_us: 0,
        max_rtt_us: 0,
    };
    assert_eq!(lost.validate(), Err(IngestError::NoProbeResponses));

    let too_many = ProbeSummary {
        sent: 4,
        received: 5,
        min_rtt_us: 0,
        median_rtt_us: 0,
        max_rtt_us: 0,
    };
    assert!(matches!(too_many.validate(), Err(IngestError::BadRequest(_))));

    let unordered = ProbeSummary {
        sent: 5,
        received: 5,
        min_rtt_us: 30,
        median_rtt_us: 20,
        max_rtt_us: 10,
    };
    assert!(matches!(
        unordered.validate(),
        Err(IngestError::BadRequest(_))
    ));

    let unknown_schema = IngestRequest {
        schema_version: 2,
        probe: probe(1_000),
    };
    assert!(matches!(
        unknown_schema.validate(),
        Err(IngestError::BadRequest(_))
    ));
}

#[test]
fn ingest_settings_redact_the_passphrase_in_debug_output() {
    let mut config = Config::default();
    config.srt_publish_passphrase = SecretString::new("debug-secret-passphrase");
    let settings = IngestSettings::from_config(&config);
    let debug = format!("{settings:?}");
    assert!(!debug.contains("debug-secret-passphrase"));
    assert!(debug.contains("<redacted>"));

    let descriptor = settings.descriptor(120);
    let descriptor_debug = format!("{descriptor:?}");
    assert!(!descriptor_debug.contains("debug-secret-passphrase"));
    assert!(descriptor_debug.contains("<redacted>"));
    let json = serde_json::to_string(&descriptor).expect("descriptor serializes");
    assert!(json.contains("debug-secret-passphrase"));
}

#[test]
fn ingest_settings_allow_only_listed_client_common_names() {
    let mut config = Config::default();
    config.ingest_credential_client_cns = vec!["streamer-mac".to_owned()];
    let settings = IngestSettings::from_config(&config);
    assert!(settings.client_allowed("streamer-mac"));
    assert!(!settings.client_allowed("other-client"));

    config.ingest_credential_client_cns = Vec::new();
    let empty = IngestSettings::from_config(&config);
    assert!(!empty.client_allowed("streamer-mac"));
}
