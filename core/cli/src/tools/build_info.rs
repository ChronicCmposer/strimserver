use serde::Serialize;
use serde_json::Value;

use super::{Tool, ToolResult, empty_parameters, require_object};
use crate::{COMMIT, VERSION};

#[derive(Serialize)]
struct BuildInfo {
    version: &'static str,
    commit: &'static str,
}

pub struct BuildInfoTool;

impl BuildInfoTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for BuildInfoTool {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for BuildInfoTool {
    fn name(&self) -> &'static str {
        "build_info"
    }

    fn description(&self) -> &'static str {
        "Return the strimserver-cli build version and commit SHA."
    }

    fn parameters(&self) -> Value {
        empty_parameters()
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        if let Err(result) = require_object(self.name(), arguments) {
            return result;
        }
        let output = serde_json::to_string(&BuildInfo {
            version: VERSION,
            commit: COMMIT,
        })
        .unwrap_or_else(|_| "{}".to_owned());
        ToolResult::new(self.name(), output)
    }
}
