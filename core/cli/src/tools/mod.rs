use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::strimserver::{ClientError, StrimserverClient};

pub mod build_info;
pub mod current_time;
pub mod strimserver;

pub struct ToolResult {
    pub title: String,
    pub output: String,
    pub metadata: Option<Value>,
    pub is_error: bool,
}

impl ToolResult {
    pub fn new(title: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            output: output.into(),
            metadata: None,
            is_error: false,
        }
    }

    pub fn error(title: impl Into<String>, output: impl Into<String>) -> Self {
        Self::new(title, output).with_error()
    }

    pub fn with_metadata(mut self, metadata: Value) -> Self {
        self.metadata = Some(metadata);
        self
    }

    pub fn with_error(mut self) -> Self {
        self.is_error = true;
        self
    }
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn parameters(&self) -> Value;
    fn execute(&self, arguments: &Value) -> ToolResult;
}

pub fn empty_parameters() -> Value {
    json!({"type": "object", "properties": {}})
}

pub fn malformed_arguments(tool: &str, detail: &str) -> ToolResult {
    ToolResult::error(tool, format!("{tool}: {detail}"))
}

pub fn require_object<'a>(
    tool: &str,
    arguments: &'a Value,
) -> Result<&'a Map<String, Value>, ToolResult> {
    arguments
        .as_object()
        .ok_or_else(|| malformed_arguments(tool, "arguments must be a JSON object"))
}

pub fn parse_arguments(tool: &str, raw: &str) -> Result<Value, ToolResult> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|error| malformed_arguments(tool, &format!("invalid JSON arguments: {error}")))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(malformed_arguments(tool, "arguments must be a JSON object"))
    }
}

pub fn tool_definition(tool: &dyn Tool) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name(),
            "description": tool.description(),
            "parameters": tool.parameters(),
        }
    })
}

pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn from_config(config: &Config) -> Result<Self, ClientError> {
        let client = StrimserverClient::from_config(config, None)?;
        Ok(Self::with_client(client))
    }

    pub fn with_client(client: StrimserverClient) -> Self {
        Self {
            tools: vec![
                Box::new(strimserver::StrimserverStatusTool::new(client.clone())),
                Box::new(strimserver::StrimserverTimerArmTool::new(client.clone())),
                Box::new(strimserver::StrimserverTimerClearTool::new(client.clone())),
                Box::new(strimserver::StrimserverEgressStartTool::new(client.clone())),
                Box::new(strimserver::StrimserverTerminateTool::new(client)),
                Box::new(current_time::CurrentTimeTool::new()),
                Box::new(build_info::BuildInfoTool::new()),
            ],
        }
    }

    pub fn tools(&self) -> &[Box<dyn Tool>] {
        &self.tools
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.tools.iter().map(|tool| tool.name()).collect()
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .find(|tool| tool.name() == name)
            .map(|tool| tool.as_ref())
    }

    pub fn definitions(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|tool| tool_definition(tool.as_ref()))
            .collect()
    }

    pub fn openai_tools(&self) -> Value {
        Value::Array(self.definitions())
    }

    pub fn execute(&self, name: &str, arguments: &Value) -> ToolResult {
        match self.get(name) {
            Some(tool) => tool.execute(arguments),
            None => malformed_arguments(name, "unknown tool"),
        }
    }

    pub fn execute_raw(&self, name: &str, arguments: &str) -> ToolResult {
        match parse_arguments(name, arguments) {
            Ok(value) => self.execute(name, &value),
            Err(result) => result,
        }
    }

    pub fn execute_sequential(&self, calls: &[(String, String)]) -> Vec<ToolResult> {
        calls
            .iter()
            .map(|(name, arguments)| self.execute_raw(name, arguments))
            .collect()
    }
}
