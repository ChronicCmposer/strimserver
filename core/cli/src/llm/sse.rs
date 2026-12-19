use std::collections::BTreeMap;

use serde_json::Value;

use crate::llm::{
    AssistantMessage, FunctionCall, OpenCodeTokens, OpenCodeUsage, ToolCall, UsageMetadata,
};

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Content(String),
    Reasoning(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        kind: Option<String>,
        name: Option<String>,
        arguments: Option<String>,
    },
    Finish(String),
}

#[derive(Debug, Default)]
struct ToolCallBuilder {
    id: String,
    kind: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Default)]
pub struct StreamAssembler {
    line_buffer: Vec<u8>,
    pending_data: Option<String>,
    content: String,
    reasoning_content: String,
    tool_builders: BTreeMap<usize, ToolCallBuilder>,
    response_id: Option<String>,
    model: Option<String>,
    finish_reason: Option<String>,
    usage: Option<UsageMetadata>,
    malformed_events: usize,
    done_seen: bool,
}

impl StreamAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_bytes(&mut self, chunk: &[u8], observer: &mut dyn FnMut(&StreamEvent)) {
        self.line_buffer.extend_from_slice(chunk);
        loop {
            let Some(position) = self.line_buffer.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let raw: Vec<u8> = self.line_buffer.drain(..=position).collect();
            let line = decode_line(&raw[..raw.len().saturating_sub(1)]);
            self.process_line(&line, observer);
        }
    }

    pub fn finish(&mut self, observer: &mut dyn FnMut(&StreamEvent)) {
        if !self.line_buffer.is_empty() {
            let raw = std::mem::take(&mut self.line_buffer);
            let line = decode_line(&raw);
            self.process_line(&line, observer);
        }
        self.flush_pending(observer);
    }

    pub fn message(&self) -> AssistantMessage {
        let tool_calls = self
            .tool_builders
            .values()
            .map(|builder| ToolCall {
                id: builder.id.clone(),
                kind: if builder.kind.is_empty() {
                    "function".to_owned()
                } else {
                    builder.kind.clone()
                },
                function: FunctionCall {
                    name: builder.name.clone(),
                    arguments: builder.arguments.clone(),
                },
            })
            .collect();
        AssistantMessage {
            content: self.content.clone(),
            reasoning_content: if self.reasoning_content.is_empty() {
                None
            } else {
                Some(self.reasoning_content.clone())
            },
            tool_calls,
        }
    }

    pub fn response_id(&self) -> Option<&str> {
        self.response_id.as_deref()
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn finish_reason(&self) -> Option<&str> {
        self.finish_reason.as_deref()
    }

    pub fn usage(&self) -> Option<&UsageMetadata> {
        self.usage.as_ref()
    }

    pub fn malformed_events(&self) -> usize {
        self.malformed_events
    }

    pub fn done_seen(&self) -> bool {
        self.done_seen
    }

    fn process_line(&mut self, line: &str, observer: &mut dyn FnMut(&StreamEvent)) {
        if line.is_empty() {
            self.flush_pending(observer);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.process_data_payload(payload, observer);
        }
    }

    fn process_data_payload(&mut self, payload: &str, observer: &mut dyn FnMut(&StreamEvent)) {
        let payload = payload.trim();
        if payload.is_empty() {
            return;
        }
        if payload == "[DONE]" {
            self.done_seen = true;
            self.flush_pending(observer);
            return;
        }
        if let Some(previous) = self.pending_data.take() {
            let combined = format!("{previous}\n{payload}");
            if let Ok(value) = serde_json::from_str::<Value>(&combined) {
                self.process_json(&value, observer);
            } else if let Ok(value) = serde_json::from_str::<Value>(payload) {
                self.malformed_events += 1;
                self.process_json(&value, observer);
            } else {
                self.pending_data = Some(combined);
            }
        } else if let Ok(value) = serde_json::from_str::<Value>(payload) {
            self.process_json(&value, observer);
        } else {
            self.pending_data = Some(payload.to_owned());
        }
    }

    fn flush_pending(&mut self, observer: &mut dyn FnMut(&StreamEvent)) {
        let Some(pending) = self.pending_data.take() else {
            return;
        };
        match serde_json::from_str::<Value>(&pending) {
            Ok(value) => self.process_json(&value, observer),
            Err(_) => self.malformed_events += 1,
        }
    }

    fn process_json(&mut self, value: &Value, observer: &mut dyn FnMut(&StreamEvent)) {
        let Some(object) = value.as_object() else {
            self.malformed_events += 1;
            return;
        };
        if let Some(id) = object.get("id").and_then(Value::as_str) {
            if !id.is_empty() {
                self.response_id = Some(id.to_owned());
            }
        }
        if let Some(model) = object.get("model").and_then(Value::as_str) {
            if !model.is_empty() {
                self.model = Some(model.to_owned());
            }
        }
        if let Some(usage) = object.get("usage") {
            if !usage.is_null() {
                self.usage = Some(parse_usage(usage));
            }
        }
        let Some(choices) = object.get("choices").and_then(Value::as_array) else {
            return;
        };
        let Some(choice) = choices.first() else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(content) = delta.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    self.content.push_str(content);
                    observer(&StreamEvent::Content(content.to_owned()));
                }
            }
            if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
                if !reasoning.is_empty() {
                    self.reasoning_content.push_str(reasoning);
                    observer(&StreamEvent::Reasoning(reasoning.to_owned()));
                }
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for fragment in tool_calls {
                    self.process_tool_call_fragment(fragment, observer);
                }
            }
        }
        if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
            if !finish.is_empty() {
                self.finish_reason = Some(finish.to_owned());
                observer(&StreamEvent::Finish(finish.to_owned()));
            }
        }
    }

    fn process_tool_call_fragment(
        &mut self,
        fragment: &Value,
        observer: &mut dyn FnMut(&StreamEvent),
    ) {
        let Some(object) = fragment.as_object() else {
            return;
        };
        let index = object
            .get("index")
            .and_then(|value| value_u64(Some(value)))
            .map(|value| value as usize);
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let function = object.get("function");
        let name = function
            .and_then(|value| value.get("name"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let arguments = function
            .and_then(|value| value.get("arguments"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);

        let key = match index {
            Some(index) => index,
            None => match &id {
                Some(id) => self
                    .tool_builders
                    .iter()
                    .find(|(_, builder)| builder.id == *id)
                    .map(|(key, _)| *key)
                    .unwrap_or_else(|| self.next_tool_index()),
                None => self
                    .tool_builders
                    .keys()
                    .next_back()
                    .copied()
                    .unwrap_or(0),
            },
        };

        let builder = self.tool_builders.entry(key).or_default();
        if let Some(id) = &id {
            if builder.id.is_empty() {
                builder.id = id.clone();
            }
        }
        if let Some(kind) = &kind {
            builder.kind = kind.clone();
        }
        if let Some(name) = &name {
            builder.name.push_str(name);
        }
        if let Some(arguments) = &arguments {
            builder.arguments.push_str(arguments);
        }

        observer(&StreamEvent::ToolCallDelta {
            index: key,
            id,
            kind,
            name,
            arguments,
        });
    }

    fn next_tool_index(&self) -> usize {
        self.tool_builders
            .keys()
            .next_back()
            .map(|key| key + 1)
            .unwrap_or(0)
    }
}

fn decode_line(raw: &[u8]) -> String {
    let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
    String::from_utf8_lossy(trimmed).into_owned()
}

fn get_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for segment in path {
        current = current.get(*segment)?;
    }
    Some(current)
}

fn value_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|inner| *inner >= 0.0).map(|inner| inner as u64)),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn value_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(flag) => Some(*flag),
        _ => None,
    }
}

pub fn parse_usage(value: &Value) -> UsageMetadata {
    let prompt_tokens = value_u64(value.get("prompt_tokens")).unwrap_or(0);
    let completion_tokens = value_u64(value.get("completion_tokens")).unwrap_or(0);
    let total_tokens = value_u64(value.get("total_tokens")).unwrap_or(0);
    let cached_tokens = value_u64(get_path(value, &["prompt_tokens_details", "cached_tokens"]))
        .or_else(|| value_u64(value.get("prompt_cache_hit_tokens")))
        .or_else(|| value_u64(value.get("cached_tokens")))
        .or_else(|| value_u64(value.get("cache_read_input_tokens")))
        .unwrap_or(0);
    let cache_write_tokens =
        value_u64(get_path(value, &["prompt_tokens_details", "cache_write_tokens"]))
            .or_else(|| value_u64(value.get("cache_created_input_tokens")))
            .unwrap_or(0);
    let reasoning_tokens =
        value_u64(get_path(value, &["completion_tokens_details", "reasoning_tokens"])).unwrap_or(0);
    let cost = value_f64(value.get("cost"));
    let opencode = value.get("opencode").and_then(parse_opencode_usage);
    UsageMetadata {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        cost,
        opencode,
    }
}

fn parse_opencode_usage(value: &Value) -> Option<OpenCodeUsage> {
    let object = value.as_object()?;
    let billing_source = object
        .get("billing_source")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let list_cost = value_f64(object.get("list_cost"));
    let estimated = value_bool(object.get("estimated"));
    let allowance = object.get("allowance").cloned();
    let tokens = object.get("tokens").and_then(parse_opencode_tokens);
    Some(OpenCodeUsage {
        billing_source,
        list_cost,
        estimated,
        allowance,
        tokens,
    })
}

fn parse_opencode_tokens(value: &Value) -> Option<OpenCodeTokens> {
    let object = value.as_object()?;
    Some(OpenCodeTokens {
        input: value_u64(object.get("input")).unwrap_or(0),
        output: value_u64(object.get("output")).unwrap_or(0),
        reasoning: value_u64(object.get("reasoning")).unwrap_or(0),
        cache_read: value_u64(object.get("cache_read")).unwrap_or(0),
        cache_write_5m: value_u64(object.get("cache_write_5m")).unwrap_or(0),
        cache_write_1h: value_u64(object.get("cache_write_1h")).unwrap_or(0),
    })
}
