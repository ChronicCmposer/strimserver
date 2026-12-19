use serde_json::json;
use strimserver_path_types::{PathStatus, PathsStatus};
use strimserver_status_types::{
    ControlHealth, EgressStageStatus, GpuHealth, HealthReason, HealthSnapshot, HealthStatus,
    IdleState, InstanceIdleSnapshot, SrtHealth, StageState, StageStatus, StagesStatus,
    StatusSnapshot, SupervisorHealth, TimerSnapshot, TimerState,
};

fn representative_snapshot() -> StatusSnapshot {
    StatusSnapshot {
        paths: PathsStatus {
            ingress0: PathStatus::Ready,
            normalized: PathStatus::NotReady,
        },
        stages: StagesStatus {
            mediamtx: StageStatus::STOPPED,
            normalize: StageStatus::from_bools(true, false),
            scale_and_egress: StageStatus::STOPPED,
            single_stage_egress: EgressStageStatus {
                desired: StageState::Running,
                actual: StageState::Stopped,
                restart_count: 2,
                last_error: Some("exit 1".to_owned()),
                last_exit: Some("signal 9".to_owned()),
                dropped_frames: 5,
                reconnect_count: 3,
            },
        },
        timer: TimerSnapshot {
            state: TimerState::Running,
            target_sec: 60,
            remaining_sec: 42,
        },
        health: HealthSnapshot::starting(),
        instance_idle: InstanceIdleSnapshot {
            state: IdleState::IdleWarning,
            remaining_sec: 30,
            idle_sec: 1200,
            grace_remaining_sec: 0,
            warn_after_sec: 1200,
            terminate_after_sec: 1800,
        },
    }
}

#[test]
fn stage_state_serializes_lowercase_and_round_trips() {
    assert_eq!(serde_json::to_value(StageState::Running).unwrap(), json!("running"));
    assert_eq!(serde_json::to_value(StageState::Stopped).unwrap(), json!("stopped"));
    for state in [StageState::Running, StageState::Stopped] {
        let decoded: StageState = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(decoded, state);
    }
}

#[test]
fn stage_status_helpers_match_wire_shape() {
    assert_eq!(
        serde_json::to_value(StageStatus::STOPPED).unwrap(),
        json!({"desired": "stopped", "actual": "stopped"})
    );
    assert_eq!(
        StageStatus::from_bools(true, false),
        StageStatus {
            desired: StageState::Running,
            actual: StageState::Stopped,
        }
    );
    let decoded: StageStatus =
        serde_json::from_value(json!({"desired": "running", "actual": "stopped"})).unwrap();
    assert_eq!(decoded, StageStatus::from_bools(true, false));
}

#[test]
fn egress_stage_status_uses_exact_camel_case_field_names() {
    let status = EgressStageStatus {
        desired: StageState::Running,
        actual: StageState::Stopped,
        restart_count: 4,
        last_error: Some("boom".to_owned()),
        last_exit: Some("exit 1".to_owned()),
        dropped_frames: 9,
        reconnect_count: 6,
    };
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(value["desired"], "running");
    assert_eq!(value["actual"], "stopped");
    assert_eq!(value["restartCount"], 4);
    assert_eq!(value["lastError"], "boom");
    assert_eq!(value["lastExit"], "exit 1");
    assert_eq!(value["droppedFrames"], 9);
    assert_eq!(value["reconnectCount"], 6);
    for forbidden in [
        "restart_count",
        "last_error",
        "last_exit",
        "dropped_frames",
        "reconnect_count",
    ] {
        assert!(value.get(forbidden).is_none(), "unexpected key {forbidden}");
    }
    let decoded: EgressStageStatus = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, status);
}

#[test]
fn stages_status_round_trips() {
    let stages = representative_snapshot().stages;
    let decoded: StagesStatus =
        serde_json::from_value(serde_json::to_value(&stages).unwrap()).unwrap();
    assert_eq!(decoded, stages);
}

#[test]
fn status_snapshot_has_exact_top_level_keys_and_round_trips() {
    let snapshot = representative_snapshot();
    let value = serde_json::to_value(&snapshot).unwrap();
    let object = value.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["health", "instanceIdle", "paths", "stages", "timer"]);
    assert_eq!(value["paths"]["ingress0"], "ready");
    assert_eq!(value["paths"]["normalized"], "not-ready");
    assert_eq!(value["timer"]["state"], "running");
    assert_eq!(value["timer"]["targetSec"], 60);
    assert_eq!(value["timer"]["remainingSec"], 42);
    assert_eq!(value["instanceIdle"]["state"], "idle_warning");
    assert_eq!(value["instanceIdle"]["remainingSec"], 30);
    assert_eq!(value["instanceIdle"]["idleSec"], 1200);
    assert_eq!(value["instanceIdle"]["graceRemainingSec"], 0);
    assert_eq!(value["instanceIdle"]["warnAfterSec"], 1200);
    assert_eq!(value["instanceIdle"]["terminateAfterSec"], 1800);
    let decoded: StatusSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, snapshot);
}

#[test]
fn timer_state_and_snapshot_round_trip() {
    let expected = [
        (TimerState::Idle, "idle"),
        (TimerState::Armed, "armed"),
        (TimerState::Running, "running"),
        (TimerState::Expired, "expired"),
    ];
    for (state, name) in expected {
        let encoded = serde_json::to_value(state).unwrap();
        assert_eq!(encoded, json!(name));
        let decoded: TimerState = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, state);
    }
    let snapshot = TimerSnapshot {
        state: TimerState::Expired,
        target_sec: 0,
        remaining_sec: 0,
    };
    let value = serde_json::to_value(snapshot).unwrap();
    assert_eq!(
        value,
        json!({"state": "expired", "targetSec": 0, "remainingSec": 0})
    );
    let decoded: TimerSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, snapshot);
}

#[test]
fn idle_state_names_are_exact_and_round_trip() {
    let expected = [
        (IdleState::AutoTerminateDisabled, "auto_terminate_disabled"),
        (IdleState::EgressRunning, "egress_running"),
        (IdleState::BootGrace, "boot_grace"),
        (IdleState::IdleBelowWarning, "idle_below_warning"),
        (IdleState::IdleWarning, "idle_warning"),
        (IdleState::TerminationPending, "termination_pending"),
    ];
    assert_eq!(IdleState::ALL.len(), expected.len());
    for (state, name) in expected {
        assert_eq!(state.as_str(), name);
        assert_eq!(serde_json::to_value(state).unwrap(), json!(name));
        let decoded: IdleState = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(decoded, state);
    }
}

#[test]
fn instance_idle_snapshot_round_trips_camel_case_fields() {
    let snapshot = InstanceIdleSnapshot {
        state: IdleState::BootGrace,
        remaining_sec: 2400,
        idle_sec: 0,
        grace_remaining_sec: 600,
        warn_after_sec: 1200,
        terminate_after_sec: 1800,
    };
    let value = serde_json::to_value(snapshot).unwrap();
    let object = value.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "graceRemainingSec",
            "idleSec",
            "remainingSec",
            "state",
            "terminateAfterSec",
            "warnAfterSec",
        ]
    );
    let decoded: InstanceIdleSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, snapshot);
}

#[test]
fn health_enums_serialize_exact_wire_names() {
    assert_eq!(serde_json::to_value(HealthStatus::Starting).unwrap(), json!("starting"));
    assert_eq!(serde_json::to_value(HealthStatus::Ok).unwrap(), json!("ok"));
    assert_eq!(serde_json::to_value(HealthStatus::Degraded).unwrap(), json!("degraded"));
    assert_eq!(serde_json::to_value(HealthStatus::Failed).unwrap(), json!("failed"));
    assert_eq!(serde_json::to_value(SupervisorHealth::Starting).unwrap(), json!("starting"));
    assert_eq!(serde_json::to_value(SupervisorHealth::Healthy).unwrap(), json!("healthy"));
    assert_eq!(serde_json::to_value(SupervisorHealth::Degraded).unwrap(), json!("degraded"));
    assert_eq!(serde_json::to_value(SupervisorHealth::Failed).unwrap(), json!("failed"));
    assert_eq!(serde_json::to_value(GpuHealth::Ok).unwrap(), json!("ok"));
    assert_eq!(serde_json::to_value(GpuHealth::Software).unwrap(), json!("software"));
    assert_eq!(serde_json::to_value(GpuHealth::Failed).unwrap(), json!("failed"));
    assert_eq!(serde_json::to_value(SrtHealth::Listening).unwrap(), json!("listening"));
    assert_eq!(serde_json::to_value(SrtHealth::Failed).unwrap(), json!("failed"));
    assert_eq!(serde_json::to_value(ControlHealth::Listening).unwrap(), json!("listening"));
    assert_eq!(serde_json::to_value(ControlHealth::Failed).unwrap(), json!("failed"));
    assert_eq!(
        serde_json::to_value(HealthReason::ControlNotListening).unwrap(),
        json!("control_not_listening")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::GpuInitFailed).unwrap(),
        json!("gpu_init_failed")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::NvencInitFailed).unwrap(),
        json!("nvenc_init_failed")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::CuvidInitFailed).unwrap(),
        json!("cuvid_init_failed")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::SrtBindFailed).unwrap(),
        json!("srt_bind_failed")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::SupervisorFailed).unwrap(),
        json!("supervisor_failed")
    );
    assert_eq!(
        serde_json::to_value(HealthReason::ShuttingDown).unwrap(),
        json!("shutting_down")
    );
    assert_eq!(HealthStatus::Starting.as_str(), "starting");
    assert_eq!(HealthStatus::Ok.as_str(), "ok");
    assert_eq!(HealthStatus::Degraded.as_str(), "degraded");
    assert_eq!(HealthStatus::Failed.as_str(), "failed");
    assert_eq!(HealthReason::Starting.as_str(), "starting");
}

#[test]
fn health_snapshot_serializes_without_private_detail() {
    let starting = HealthSnapshot::starting();
    let value = serde_json::to_value(&starting).unwrap();
    assert_eq!(
        value,
        json!({
            "status": "starting",
            "supervisor": "starting",
            "gpu": "ok",
            "srt": "listening",
            "control": "listening",
            "reason": "starting"
        })
    );
    let decoded: HealthSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, starting);
    assert_eq!(decoded.detail(), None);
    assert_eq!(HealthSnapshot::default(), starting);
}

#[test]
fn health_snapshot_constructors_preserve_accessors_and_healthz() {
    assert_eq!(HealthSnapshot::starting().http_status(), 503);
    assert_eq!(
        HealthSnapshot::starting().healthz_body(),
        "{\"status\":\"starting\",\"reason\":\"starting\",\"detail\":null}"
    );

    let ready = HealthSnapshot::ok(
        GpuHealth::Ok,
        SrtHealth::Listening,
        ControlHealth::Listening,
    );
    assert!(ready.is_ready());
    assert_eq!(ready.http_status(), 200);
    assert_eq!(ready.healthz_body(), "ok\n");

    let failed = HealthSnapshot::failed(HealthReason::SrtBindFailed, "bind failed");
    assert_eq!(failed.status, HealthStatus::Failed);
    assert_eq!(failed.supervisor, SupervisorHealth::Failed);
    assert_eq!(failed.gpu, GpuHealth::Ok);
    assert_eq!(failed.srt, SrtHealth::Failed);
    assert_eq!(failed.control, ControlHealth::Listening);
    assert_eq!(failed.detail(), Some("bind failed"));
    assert_eq!(failed.http_status(), 503);
    assert_eq!(
        failed.healthz_body(),
        "{\"status\":\"failed\",\"reason\":\"srt_bind_failed\",\"detail\":\"bind failed\"}"
    );

    let degraded = HealthSnapshot::degraded(HealthReason::SupervisorFailed, "line\n\"quoted\"")
        .with_components(
            SupervisorHealth::Degraded,
            GpuHealth::Software,
            SrtHealth::Listening,
            ControlHealth::Listening,
        );
    assert_eq!(degraded.status, HealthStatus::Degraded);
    assert_eq!(degraded.supervisor, SupervisorHealth::Degraded);
    assert_eq!(degraded.gpu, GpuHealth::Software);
    assert_eq!(degraded.detail(), Some("line\n\"quoted\""));
    assert_eq!(
        degraded.to_healthz_json(),
        "{\"status\":\"degraded\",\"reason\":\"supervisor_failed\",\"detail\":\"line\\n\\\"quoted\\\"\"}"
    );
}

#[test]
fn health_snapshot_deserializes_representative_status_payload() {
    let payload = json!({
        "status": "failed",
        "supervisor": "failed",
        "gpu": "failed",
        "srt": "failed",
        "control": "failed",
        "reason": "srt_bind_failed",
        "detail": "ignored"
    });
    let decoded: HealthSnapshot = serde_json::from_value(payload).unwrap();
    assert_eq!(decoded.status, HealthStatus::Failed);
    assert_eq!(decoded.supervisor, SupervisorHealth::Failed);
    assert_eq!(decoded.gpu, GpuHealth::Failed);
    assert_eq!(decoded.srt, SrtHealth::Failed);
    assert_eq!(decoded.control, ControlHealth::Failed);
    assert_eq!(decoded.reason, Some(HealthReason::SrtBindFailed));
    assert_eq!(decoded.detail(), None);
}
