use serde_json::json;
use strimserver_cli::tools::Tool;
use strimserver_cli::tools::build_info::BuildInfoTool;
use strimserver_cli::{COMMIT, VERSION};

#[test]
fn build_info_returns_exact_version_and_commit_json() {
    let tool = BuildInfoTool::new();
    assert_eq!(tool.name(), "build_info");
    assert_eq!(tool.parameters(), json!({"type": "object", "properties": {}}));
    let result = tool.execute(&json!({}));
    assert_eq!(result.title, "build_info");
    let expected = format!(
        "{{\"version\":{},\"commit\":{}}}",
        serde_json::to_string(VERSION).expect("version"),
        serde_json::to_string(COMMIT).expect("commit")
    );
    assert_eq!(result.output, expected);

    let parsed: serde_json::Value = serde_json::from_str(&result.output).expect("json");
    assert_eq!(parsed["version"].as_str(), Some(VERSION));
    assert_eq!(parsed["commit"].as_str(), Some(COMMIT));
    assert_eq!(parsed.as_object().map(serde_json::Map::len), Some(2));
    assert!(result.metadata.is_none());
}

#[test]
fn build_info_rejects_non_object_arguments_without_panicking() {
    let result = BuildInfoTool::new().execute(&json!([]));
    assert_eq!(result.title, "build_info");
    assert_eq!(
        result.output,
        "build_info: arguments must be a JSON object"
    );
}
