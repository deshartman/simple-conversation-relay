//! Request body building for `POST {base}/responses` with `stream: true`.

use bytes::Bytes;
use serde_json::{Map, Value, json};

use std::time::Duration;

use crate::error::Error;
use crate::retry::RetryConfig;

/// A tool definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool(Value);

impl Tool {
    /// A function tool in the flat Responses shape (not Chat Completions' nested `function`).
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        strict: bool,
    ) -> Self {
        Tool(json!({
            "type": "function",
            "name": name.into(),
            "description": description.into(),
            "parameters": parameters,
            "strict": strict,
        }))
    }

    /// Any other tool definition, sent as given.
    pub fn raw(value: Value) -> Self {
        Tool(value)
    }

    /// The JSON that will be sent.
    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

/// How the model may use tools.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ToolChoice {
    /// `"auto"`.
    Auto,
    /// `"none"`.
    None,
    /// `"required"`.
    Required,
    /// Force one function: `{"type":"function","name":...}`.
    Function(String),
    /// Any other value, sent as given.
    Raw(Value),
}

impl ToolChoice {
    fn to_value(&self) -> Value {
        match self {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::None => json!("none"),
            ToolChoice::Required => json!("required"),
            ToolChoice::Function(name) => json!({"type": "function", "name": name}),
            ToolChoice::Raw(v) => v.clone(),
        }
    }
}

/// A streaming Responses API request.
///
/// Top-level fields serialise in a fixed order: `model`, `instructions`, `input`,
/// `tools`, `tool_choice`, `reasoning`, `stream`, then `extra`. `stream` is always
/// `true`. `input` items keep the key order they were built with (`serde_json`
/// `preserve_order`); numbers are normalised by `serde_json`. For true byte
/// fidelity use [`Request::raw_body`].
#[derive(Debug, Clone)]
pub struct Request {
    model: String,
    instructions: Option<String>,
    input: Vec<Value>,
    tools: Vec<Tool>,
    reasoning_effort: Option<String>,
    tool_choice: Option<ToolChoice>,
    extra: Map<String, Value>,
    raw_body: Option<Vec<u8>>,
    idle_timeout: Option<Option<Duration>>,
    retry: Option<RetryConfig>,
}

impl Request {
    /// A request for `model`.
    pub fn new(model: impl Into<String>) -> Self {
        Request {
            model: model.into(),
            instructions: None,
            input: Vec::new(),
            tools: Vec::new(),
            reasoning_effort: None,
            tool_choice: None,
            extra: Map::new(),
            raw_body: None,
            idle_timeout: None,
            retry: None,
        }
    }

    /// System instructions.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Set the input items, sent verbatim.
    pub fn input(mut self, input: Vec<Value>) -> Self {
        self.input = input;
        self
    }

    /// Append one tool.
    pub fn tool(mut self, tool: Tool) -> Self {
        self.tools.push(tool);
        self
    }

    /// Set all tools. An empty list omits `tools`.
    pub fn tools(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }

    /// Reasoning effort, sent as `"reasoning": {"effort": ...}`.
    pub fn reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Tool choice. Leaving it unset omits the field; [`ToolChoice::None`] sends `"none"`.
    pub fn tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    /// Add a top-level field (e.g. `temperature`, `max_output_tokens`). Collisions with
    /// typed fields are rejected by [`Request::build_body`].
    pub fn extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }

    /// Escape hatch: send exactly these bytes and ignore every typed field.
    pub fn raw_body(mut self, body: Vec<u8>) -> Self {
        self.raw_body = Some(body);
        self
    }

    /// Override the client's idle timeout for this request (`None` disables it).
    pub fn idle_timeout(mut self, idle: Option<Duration>) -> Self {
        self.idle_timeout = Some(idle);
        self
    }

    /// Override the client's retry settings for this request.
    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.retry = Some(retry);
        self
    }

    pub(crate) fn idle_timeout_override(&self) -> Option<Option<Duration>> {
        self.idle_timeout
    }

    pub(crate) fn retry_override(&self) -> Option<&RetryConfig> {
        self.retry.as_ref()
    }

    /// Serialise the request body.
    pub fn build_body(&self) -> Result<Bytes, Error> {
        if let Some(raw) = &self.raw_body {
            return Ok(Bytes::copy_from_slice(raw));
        }
        let mut reserved = vec!["model", "input", "stream"];
        let mut body = Map::new();
        body.insert("model".into(), Value::String(self.model.clone()));
        if let Some(i) = &self.instructions {
            body.insert("instructions".into(), Value::String(i.clone()));
            reserved.push("instructions");
        }
        body.insert("input".into(), Value::Array(self.input.clone()));
        if !self.tools.is_empty() {
            let tools = self.tools.iter().map(|t| t.0.clone()).collect();
            body.insert("tools".into(), Value::Array(tools));
            reserved.push("tools");
        }
        if let Some(c) = &self.tool_choice {
            body.insert("tool_choice".into(), c.to_value());
            reserved.push("tool_choice");
        }
        if let Some(e) = &self.reasoning_effort {
            body.insert("reasoning".into(), json!({"effort": e}));
            reserved.push("reasoning");
        }
        body.insert("stream".into(), Value::Bool(true));
        for (k, v) in &self.extra {
            if reserved.contains(&k.as_str()) {
                return Err(Error::Config(format!(
                    "extra field `{k}` collides with a typed request field"
                )));
            }
            body.insert(k.clone(), v.clone());
        }
        serde_json::to_vec(&Value::Object(body))
            .map(Bytes::from)
            .map_err(|e| Error::Config(format!("request body serialisation failed: {e}")))
    }
}
