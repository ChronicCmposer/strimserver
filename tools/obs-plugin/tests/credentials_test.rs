use strimserver_obs::credentials::*;
use strimserver_obs::probe::ProbeSummary;

fn valid_json() -> &'static str {
    r#"{"schema_version":1,"srt":{"port":9000,"streamid":"publish:ingress0","passphrase":"s3cret","pbkeylen":32,"latency_ms":120,"packet_size":1316}}"#
}

#[test]
fn request_serializes_probe_summary() {
    let summary = ProbeSummary {
        sent: 5,
        received: 5,
        min_rtt_us: 1000,
        median_rtt_us: 2000,
        max_rtt_us: 3000,
    };
    let json = CredentialRequest::new(summary).to_json().expect("json");
    let value: serde_json::Value = serde_json::from_str(&json).expect("parse");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["probe"]["sent"], 5);
    assert_eq!(value["probe"]["received"], 5);
    assert_eq!(value["probe"]["min_rtt_us"], 1000);
    assert_eq!(value["probe"]["median_rtt_us"], 2000);
    assert_eq!(value["probe"]["max_rtt_us"], 3000);
}

#[test]
fn response_parses_valid_descriptor_and_redacts_debug() {
    let response = CredentialResponse::parse(valid_json()).expect("valid response");
    assert_eq!(response.schema_version, 1);
    assert_eq!(response.srt.port, 9000);
    assert_eq!(response.srt.streamid, "publish:ingress0");
    assert_eq!(response.srt.passphrase, "s3cret");
    assert_eq!(response.srt.pbkeylen, 32);
    assert_eq!(response.srt.latency_ms, 120);
    assert_eq!(response.srt.packet_size, 1316);
    let debug = format!("{response:?}");
    assert!(!debug.contains("s3cret"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn response_rejects_malformed_schema_and_fields() {
    assert!(matches!(
        CredentialResponse::parse("not json"),
        Err(CredentialError::Json(_))
    ));
    let wrong_schema = valid_json().replace("\"schema_version\":1", "\"schema_version\":2");
    assert_eq!(
        CredentialResponse::parse(&wrong_schema),
        Err(CredentialError::UnsupportedSchema(2))
    );
    let zero_port = valid_json().replace("\"port\":9000", "\"port\":0");
    assert!(matches!(
        CredentialResponse::parse(&zero_port),
        Err(CredentialError::Invalid(_))
    ));
    let empty_stream = valid_json().replace("publish:ingress0", "");
    assert!(matches!(
        CredentialResponse::parse(&empty_stream),
        Err(CredentialError::Invalid(_))
    ));
    let empty_pass = valid_json().replace("s3cret", "");
    assert!(matches!(
        CredentialResponse::parse(&empty_pass),
        Err(CredentialError::Invalid(_))
    ));
    let bad_keylen = valid_json().replace("\"pbkeylen\":32", "\"pbkeylen\":20");
    assert!(matches!(
        CredentialResponse::parse(&bad_keylen),
        Err(CredentialError::Invalid(_))
    ));
    let zero_latency = valid_json().replace("\"latency_ms\":120", "\"latency_ms\":0");
    assert!(matches!(
        CredentialResponse::parse(&zero_latency),
        Err(CredentialError::Invalid(_))
    ));
    let huge_latency = valid_json().replace("\"latency_ms\":120", "\"latency_ms\":8001");
    assert!(matches!(
        CredentialResponse::parse(&huge_latency),
        Err(CredentialError::Invalid(_))
    ));
    let zero_packet = valid_json().replace("\"packet_size\":1316", "\"packet_size\":0");
    assert!(matches!(
        CredentialResponse::parse(&zero_packet),
        Err(CredentialError::Invalid(_))
    ));
}

#[test]
fn response_accepts_all_valid_pbkeylens_and_missing_unknown_fields() {
    for keylen in [16, 24, 32] {
        let json = valid_json().replace("\"pbkeylen\":32", &format!("\"pbkeylen\":{keylen}"));
        let response = CredentialResponse::parse(&json).expect("valid keylen");
        assert_eq!(response.srt.pbkeylen, keylen);
    }
    let extra = valid_json().replace("}}", "},\"ignored\":true}");
    assert!(CredentialResponse::parse(&extra).is_ok());
}
