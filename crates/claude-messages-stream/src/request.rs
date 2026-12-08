//! Request types and body serialisation.
//!
//! Messages and tool schemas are raw [`serde_json::Value`] so history
//! round-trips unchanged. Field order in the body: `model`, `max_tokens`,
//! `messages`, `system`, `tools`, `tool_choice`, `output_config`, `stream`,
//! then [`MessagesRequest::extra`].

use serde_json::{Map, Value, json};

use crate::error::Error;

/// One text block of the `system` prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemBlock {
    /// Block text.
    pub text: String,
    /// Optional `cache_control` object, for example `{"type":"ephemeral"}`.
    pub cache_control: Option<Value>,
}

impl SystemBlock {
    fn to_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), "text".into());
        obj.insert("text".into(), self.text.clone().into());
        if let Some(cc) = &self.cache_control {
            obj.insert("cache_control".into(), cc.clone());
        }
        Value::Object(obj)
    }
}

/// A tool definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// Tool name.
    pub name: String,
    /// Tool description.
    pub description: String,
    /// JSON schema of the input, sent verbatim.
    pub input_schema: Value,
    /// `strict` flag; omitted when `None`.
    pub strict: Option<bool>,
}

impl Tool {
    fn to_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".into(), self.name.clone().into());
        obj.insert("description".into(), self.description.clone().into());
        obj.insert("input_schema".into(), self.input_schema.clone());
        if let Some(strict) = self.strict {
            obj.insert("strict".into(), strict.into());
        }
        Value::Object(obj)
    }
}

/// How the model may use tools.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolChoice {
    /// `{"type":"auto"}`.
    Auto,
    /// `{"type":"any"}`.
    Any,
    /// `{"type":"none"}`.
    None,
    /// `{"type":"tool","name":...}`.
    Tool {
        /// Required tool name.
        name: String,
    },
}

impl ToolChoice {
    fn to_value(&self) -> Value {
        match self {
            ToolChoice::Auto => json!({"type": "auto"}),
            ToolChoice::Any => json!({"type": "any"}),
            ToolChoice::None => json!({"type": "none"}),
            ToolChoice::Tool { name } => json!({"type": "tool", "name": name}),
        }
    }
}

/// `output_config`. The effort level is a plain string so new levels need no
/// release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputConfig {
    /// Effort level, for example [`OutputConfig::HIGH`].
    pub effort: String,
}

impl OutputConfig {
    /// `"low"`.
    pub const LOW: &'static str = "low";
    /// `"medium"`.
    pub const MEDIUM: &'static str = "medium";
    /// `"high"`.
    pub const HIGH: &'static str = "high";

    /// Config with the given effort level.
    pub fn effort(effort: impl Into<String>) -> Self {
        Self {
            effort: effort.into(),
        }
    }
}

/// A `POST /v1/messages` request. `stream: true` is always forced.
///
/// ```
/// use claude_messages_stream::{MessagesRequest, OutputConfig, ToolChoice};
/// use serde_json::json;
///
/// let req = MessagesRequest::new("claude-sonnet-4-5", 64, vec![json!({"role": "user", "content": "hi"})])
///     .system_text("Be brief.")
///     .tool_choice(ToolChoice::None)
///     .output_config(OutputConfig::effort(OutputConfig::LOW));
/// let body = req.to_body_value().unwrap();
/// assert_eq!(body["stream"], true);
/// assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MessagesRequest {
    /// Model name.
    pub model: String,
    /// `max_tokens`.
    pub max_tokens: u32,
    /// Conversation history, sent verbatim.
    pub messages: Vec<Value>,
    /// System prompt blocks.
    pub system: Option<Vec<SystemBlock>>,
    /// Tool definitions (omitted when empty).
    pub tools: Vec<Tool>,
    /// Tool choice.
    pub tool_choice: Option<ToolChoice>,
    /// Output config.
    pub output_config: Option<OutputConfig>,
    /// Escape hatch: merged at the top level after the typed fields, so it can
    /// override them or add fields such as `metadata`, `thinking` or
    /// `stop_sequences`. It may not set `stream` to anything but `true`.
    ///
    /// Note that API version `2026-10-21` rejects `temperature`, `top_p` and
    /// `top_k`; this crate does not block them here.
    pub extra: Map<String, Value>,
}

impl MessagesRequest {
    /// A request with the three required fields.
    pub fn new(model: impl Into<String>, max_tokens: u32, messages: Vec<Value>) -> Self {
        Self {
            model: model.into(),
            max_tokens,
            messages,
            system: None,
            tools: Vec::new(),
            tool_choice: None,
            output_config: None,
            extra: Map::new(),
        }
    }

    /// Single text system block with `cache_control: ephemeral` on it.
    pub fn system_text(mut self, text: impl Into<String>) -> Self {
        self.system = Some(vec![SystemBlock {
            text: text.into(),
            cache_control: Some(json!({"type": "ephemeral"})),
        }]);
        self
    }

    /// Set the system blocks.
    pub fn system(mut self, blocks: Vec<SystemBlock>) -> Self {
        self.system = Some(blocks);
        self
    }

    /// Set the tools.
    pub fn tools(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }

    /// Set the tool choice.
    pub fn tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    /// Set the output config.
    pub fn output_config(mut self, cfg: OutputConfig) -> Self {
        self.output_config = Some(cfg);
        self
    }

    /// Add one extra top-level field.
    pub fn extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }

    /// The request body as a JSON value.
    pub fn to_body_value(&self) -> Result<Value, Error> {
        let mut obj = Map::new();
        obj.insert("model".into(), self.model.clone().into());
        obj.insert("max_tokens".into(), self.max_tokens.into());
        obj.insert("messages".into(), Value::Array(self.messages.clone()));
        if let Some(system) = &self.system {
            obj.insert(
                "system".into(),
                Value::Array(system.iter().map(SystemBlock::to_value).collect()),
            );
        }
        if !self.tools.is_empty() {
            obj.insert(
                "tools".into(),
                Value::Array(self.tools.iter().map(Tool::to_value).collect()),
            );
        }
        if let Some(choice) = &self.tool_choice {
            obj.insert("tool_choice".into(), choice.to_value());
        }
        if let Some(cfg) = &self.output_config {
            obj.insert("output_config".into(), json!({"effort": cfg.effort}));
        }
        obj.insert("stream".into(), true.into());
        for (k, v) in &self.extra {
            if k == "stream" && v != &Value::Bool(true) {
                return Err(Error::Config(
                    "`stream` in `extra` must be true; this crate only streams".into(),
                ));
            }
            obj.insert(k.clone(), v.clone());
        }
        Ok(Value::Object(obj))
    }
}
