use serde_json::{Value, json};
use strimserver_cli::strimserver::StrimserverClient;
use strimserver_cli::tools::current_time::CurrentTimeTool;
use strimserver_cli::tools::strimserver::{
    StrimserverEgressStartTool, StrimserverStatusTool, StrimserverTerminateTool,
    StrimserverTimerArmTool, StrimserverTimerClearTool,
};
use strimserver_cli::tools::{Tool, ToolRegistry};
use strimserver_cli_test_mtls::pki_paths;

fn offline_registry() -> ToolRegistry {
    let client = StrimserverClient::new("https://127.0.0.1:1", None, &pki_paths()).expect("client");
    ToolRegistry::with_client(client)
}

#[test]
fn registry_contains_exactly_seven_tools_in_order() {
    let registry = offline_registry();
    assert_eq!(
        registry.names(),
        vec![
            "strimserver_status",
            "strimserver_timer_arm",
            "strimserver_timer_clear",
            "strimserver_egress_start",
            "strimserver_terminate",
            "current_time",
            "build_info",
        ]
    );
    assert_eq!(registry.tools().len(), 7);
}

#[test]
fn openai_definitions_have_function_shape_and_valid_schemas() {
    let registry = offline_registry();
    let definitions = registry.definitions();
    assert_eq!(definitions.len(), 7);
    assert_eq!(registry.openai_tools().as_array().map(Vec::len), Some(7));

    for definition in &definitions {
        assert_eq!(definition["type"], "function");
        let function = definition["function"].as_object().expect("function object");
        assert!(function.get("name").is_some_and(Value::is_string));
        assert!(function.get("description").is_some_and(Value::is_string));
        let parameters = function["parameters"].as_object().expect("parameters");
        assert_eq!(parameters.get("type"), Some(&json!("object")));
        assert!(parameters.get("properties").is_some_and(Value::is_object));
    }

    let arm = registry
        .definitions()
        .into_iter()
        .find(|definition| definition["function"]["name"] == "strimserver_timer_arm")
        .expect("arm definition");
    let arm_parameters = &arm["function"]["parameters"];
    assert_eq!(arm_parameters["required"], json!(["durationSec"]));
    assert_eq!(arm_parameters["properties"]["durationSec"]["type"], "integer");
    assert_eq!(arm_parameters["properties"]["durationSec"]["minimum"], 1);
    assert_eq!(arm_parameters["properties"]["durationSec"]["maximum"], 604800);

    let egress = registry
        .definitions()
        .into_iter()
        .find(|definition| definition["function"]["name"] == "strimserver_egress_start")
        .expect("egress definition");
    let egress_parameters = &egress["function"]["parameters"];
    assert!(egress_parameters.get("required").is_none());
    assert_eq!(egress_parameters["properties"]["durationSec"]["type"], "integer");
    assert_eq!(egress_parameters["properties"]["durationSec"]["minimum"], 1);
    assert_eq!(egress_parameters["properties"]["durationSec"]["maximum"], 604800);
}

#[test]
fn descriptions_match_plugin_text_verbatim() {
    let registry = offline_registry();
    let status = registry.get("strimserver_status").expect("status");
    assert_eq!(
        status.description(),
        "Read the strimserver controller's /status response and return it as JSON, including paths, stages, timer, health, and instanceIdle. The controller is authoritative: never estimate or guess the countdown from wall-clock time; always call this tool for the current value. A transport failure means the controller is unreachable; an HTTP, decode, or response-shape failure is a controller error, not an unreachable host. This tool never throws."
    );
    let arm = registry.get("strimserver_timer_arm").expect("arm");
    assert_eq!(
        arm.description(),
        "Set the timer target to durationSec seconds (1..604800). Arming does NOT start a stopped stream — it only sets the target; the timer counts down only once egress is running. Arming while a timer is running restarts the countdown from the new target. If the timer is expired but egress is still running, arming cancels the committed stop and counts down from now. If egress is stopped, arming just sets the target and waits. To stream for N seconds starting from a stopped stream, use strimserver_egress_start with durationSec instead. The controller enforces the deadline."
    );
    let clear = registry.get("strimserver_timer_clear").expect("clear");
    assert_eq!(
        clear.description(),
        "Clear the timer target. Idempotent: clearing when no timer is set is a no-op success. Clearing does not resume egress and does not cancel an already-committed stop. Because this is an explicit clear, it suppresses the environment-default auto-arm until an explicit arm, an explicit egress start, or an egress stop from another client."
    );
    let egress = registry.get("strimserver_egress_start").expect("egress");
    assert_eq!(
        egress.description(),
        "Start egress. With durationSec, first GET /status as a preflight, and only when the timer carries a string state send a single atomic POST /control that arms and starts egress — do not also call strimserver_timer_arm. An absent timer means the controller predates the timer wire (version mismatch): use a plain start or upgrade the controller. A present-but-malformed timer is reported as a malformed-timer error. Without durationSec it is a plain start with no preflight. Starting egress is consequential because there is no stop tool."
    );
    let terminate = registry.get("strimserver_terminate").expect("terminate");
    assert_eq!(
        terminate.description(),
        "Request termination of this strimserver EC2 instance. This is irreversible: it stops all streaming and terminates the instance using the same self-termination path as idle auto-termination. Use only when the user explicitly requests instance termination."
    );
    let current_time = registry.get("current_time").expect("current_time");
    assert_eq!(
        current_time.description(),
        "Return the current system date and time with timezone offset. Use this whenever you need the present moment instead of guessing."
    );
    assert_eq!(registry.get("build_info").expect("build_info").name(), "build_info");
}

#[test]
fn tool_types_share_registry_contract() {
    let client = StrimserverClient::new("https://127.0.0.1:1", None, &pki_paths()).expect("client");
    let status = StrimserverStatusTool::new(client.clone());
    let arm = StrimserverTimerArmTool::new(client.clone());
    let clear = StrimserverTimerClearTool::new(client.clone());
    let egress = StrimserverEgressStartTool::new(client.clone());
    let terminate = StrimserverTerminateTool::new(client);
    let time = CurrentTimeTool::new();
    assert_eq!(status.name(), "strimserver_status");
    assert_eq!(arm.name(), "strimserver_timer_arm");
    assert_eq!(clear.name(), "strimserver_timer_clear");
    assert_eq!(egress.name(), "strimserver_egress_start");
    assert_eq!(terminate.name(), "strimserver_terminate");
    assert_eq!(time.name(), "current_time");
    assert_eq!(status.parameters(), json!({"type": "object", "properties": {}}));
}

#[test]
fn malformed_and_missing_arguments_become_error_text() {
    let registry = offline_registry();

    let invalid_json = registry.execute_raw("strimserver_timer_arm", "{not json");
    assert!(invalid_json.output.starts_with("strimserver_timer_arm: invalid JSON arguments:"));
    assert_eq!(invalid_json.title, "strimserver_timer_arm");

    let non_object = registry.execute_raw("strimserver_timer_arm", "[]");
    assert_eq!(
        non_object.output,
        "strimserver_timer_arm: arguments must be a JSON object"
    );

    let missing = registry.execute_raw("strimserver_timer_arm", "");
    assert_eq!(
        missing.output,
        "strimserver_timer_arm: missing required argument durationSec"
    );

    for arguments in [
        json!({"durationSec": 0}),
        json!({"durationSec": 604801}),
        json!({"durationSec": -1}),
        json!({"durationSec": 1.5}),
        json!({"durationSec": "60"}),
        json!({"durationSec": null}),
    ] {
        let result = registry.execute_raw("strimserver_timer_arm", &arguments.to_string());
        assert_eq!(
            result.output,
            "strimserver_timer_arm: durationSec must be an integer in [1, 604800]"
        );
    }

    let egress_invalid = registry.execute_raw(
        "strimserver_egress_start",
        &json!({"durationSec": 0}).to_string(),
    );
    assert_eq!(
        egress_invalid.output,
        "strimserver_egress_start: durationSec must be an integer in [1, 604800]"
    );

    let unknown = registry.execute_raw("no_such_tool", "{}");
    assert_eq!(unknown.output, "no_such_tool: unknown tool");

    let direct_non_object = registry.execute("strimserver_status", &json!([]));
    assert_eq!(
        direct_non_object.output,
        "strimserver_status: arguments must be a JSON object"
    );
}

#[test]
fn sequential_execution_runs_in_order_and_isolates_errors() {
    let registry = offline_registry();
    let results = registry.execute_sequential(&[
        ("build_info".to_owned(), String::new()),
        ("current_time".to_owned(), "{}".to_owned()),
        ("missing_tool".to_owned(), "{}".to_owned()),
    ]);
    assert_eq!(results.len(), 3);
    assert!(results[0].output.contains("\"version\""));
    assert!(results[1].output.contains("\"epoch_ms\""));
    assert_eq!(results[2].output, "missing_tool: unknown tool");
}
