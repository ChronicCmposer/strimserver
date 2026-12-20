use serde_json::json;
use strimserver_control_types::{
    CommandError, ControlAction, ControlRequest, EventRequest, MAX_TIMER_SECS, MIN_TIMER_SECS,
    TimerError,
};

#[test]
fn control_request_decodes_duration_and_defaults_missing_to_none() {
    let with_duration: ControlRequest =
        serde_json::from_slice(br#"{"component":"egress","action":"start","durationSec":12}"#)
            .unwrap();
    assert_eq!(with_duration.component, "egress");
    assert_eq!(with_duration.action, "start");
    assert_eq!(with_duration.duration_secs, Some(12));

    let without_duration: ControlRequest =
        serde_json::from_slice(br#"{"component":"timer","action":"clear"}"#).unwrap();
    assert_eq!(without_duration.duration_secs, None);
}

#[test]
fn control_request_encodes_camel_case_duration_field() {
    let request = ControlRequest {
        component: "egress".to_owned(),
        action: "start".to_owned(),
        duration_secs: Some(7),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"component": "egress", "action": "start", "durationSec": 7})
    );
    let decoded: ControlRequest = serde_json::from_value(serde_json::to_value(&request).unwrap())
        .unwrap();
    assert_eq!(decoded, request);
}

#[test]
fn event_request_round_trips_wire_fields() {
    let request = EventRequest {
        path: "ingress0".to_owned(),
        status: "not-ready".to_owned(),
    };
    let encoded = serde_json::to_value(&request).unwrap();
    assert_eq!(encoded, json!({"path": "ingress0", "status": "not-ready"}));
    let decoded: EventRequest = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, request);
}

#[test]
fn command_error_maps_status_codes_and_newline_bodies() {
    assert_eq!(CommandError::BadRequest("bad".to_owned()).status(), 400);
    assert_eq!(CommandError::NotImplemented("nope".to_owned()).status(), 500);
    assert_eq!(CommandError::Internal("boom".to_owned()).status(), 500);
    assert_eq!(CommandError::Unavailable("busy".to_owned()).status(), 503);

    assert_eq!(CommandError::BadRequest("bad".to_owned()).body(), "bad\n");
    assert_eq!(
        CommandError::NotImplemented("nope".to_owned()).body(),
        "nope\n"
    );
    assert_eq!(
        CommandError::Internal("boom".to_owned()).body(),
        "boom\n"
    );
    assert_eq!(
        CommandError::Unavailable("busy".to_owned()).body(),
        "busy\n"
    );
}

#[test]
fn control_action_variants_hold_expected_payloads() {
    assert_eq!(
        ControlAction::EgressStart {
            duration_secs: Some(1)
        },
        ControlAction::EgressStart {
            duration_secs: Some(1)
        }
    );
    assert_eq!(
        ControlAction::TimerArm { duration_secs: 0 },
        ControlAction::TimerArm { duration_secs: 0 }
    );
    assert_ne!(ControlAction::EgressStop, ControlAction::TimerClear);
    assert_ne!(ControlAction::Terminate, ControlAction::EgressStop);
}

#[test]
fn timer_bounds_and_errors_match_frozen_contract() {
    assert_eq!(MIN_TIMER_SECS, 1);
    assert_eq!(MAX_TIMER_SECS, 604_800);
    assert!((MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&MIN_TIMER_SECS));
    assert!((MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&MAX_TIMER_SECS));
    assert!(!(MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&0));
    assert!(!(MIN_TIMER_SECS..=MAX_TIMER_SECS).contains(&604_801));

    assert_eq!(
        TimerError::Negative(-3).to_string(),
        "durationSec must not be negative, got -3"
    );
    assert_eq!(
        TimerError::OutOfRange(0).to_string(),
        "durationSec must be in [1,604800], got 0"
    );
    assert_eq!(
        TimerError::OutOfRange(604_801).to_string(),
        "durationSec must be in [1,604800], got 604801"
    );
}
