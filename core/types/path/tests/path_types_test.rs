use serde_json::json;
use strimserver_path_types::{PathStatus, PathsStatus};

#[test]
fn path_status_serializes_kebab_case_names() {
    assert_eq!(serde_json::to_value(PathStatus::Unknown).unwrap(), json!("unknown"));
    assert_eq!(serde_json::to_value(PathStatus::Ready).unwrap(), json!("ready"));
    assert_eq!(
        serde_json::to_value(PathStatus::NotReady).unwrap(),
        json!("not-ready")
    );
}

#[test]
fn path_status_round_trips_from_wire_strings() {
    for status in [PathStatus::Unknown, PathStatus::Ready, PathStatus::NotReady] {
        let encoded = serde_json::to_string(&status).unwrap();
        let decoded: PathStatus = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, status);
    }
    assert_eq!(
        serde_json::from_str::<PathStatus>("\"not-ready\"").unwrap(),
        PathStatus::NotReady
    );
}

#[test]
fn paths_status_default_matches_frozen_shape() {
    let default = PathsStatus::default();
    assert_eq!(
        serde_json::to_value(&default).unwrap(),
        json!({"ingress0": "unknown", "normalized": "unknown"})
    );
}

#[test]
fn paths_status_round_trips_through_json() {
    let status = PathsStatus {
        ingress0: PathStatus::Ready,
        normalized: PathStatus::NotReady,
    };
    let encoded = serde_json::to_string(&status).unwrap();
    assert_eq!(
        encoded,
        r#"{"ingress0":"ready","normalized":"not-ready"}"#
    );
    let decoded: PathsStatus = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, status);
}
