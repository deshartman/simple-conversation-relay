//! The assembled assistant message.

use serde_json::{Map, Value, json};

use crate::error::Error;

/// A complete `message` object, raw-preserving: content blocks are kept as
/// received (plus accumulated deltas), unknown top-level fields live in
/// [`extra`](Self::extra).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// Message id.
    pub id: String,
    /// Model name.
    pub model: String,
    /// Role (`assistant`).
    pub role: String,
    /// Why generation stopped.
    pub stop_reason: Option<String>,
    /// The stop sequence that matched, if any.
    pub stop_sequence: Option<String>,
    /// `stop_details`, if present and non-null.
    pub stop_details: Option<Value>,
    /// Usage object as accumulated.
    pub usage: Value,
    /// Content blocks, exactly as accumulated.
    pub content: Vec<Value>,
    /// Every other top-level field (`type`, `container`, unknown ones), in order.
    pub extra: Map<String, Value>,
}

impl Message {
    /// Interpret an accumulated message object.
    pub fn from_value(value: &Value) -> Result<Message, Error> {
        let Value::Object(obj) = value else {
            return Err(Error::Protocol("message is not a JSON object".into()));
        };
        let text = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_owned);
        let content = match obj.get("content") {
            Some(Value::Array(blocks)) => blocks.clone(),
            None | Some(Value::Null) => Vec::new(),
            Some(_) => return Err(Error::Protocol("message.content is not an array".into())),
        };
        let known = [
            "id",
            "model",
            "role",
            "stop_reason",
            "stop_sequence",
            "stop_details",
            "usage",
            "content",
        ];
        let extra = obj
            .iter()
            .filter(|(k, _)| !known.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(Message {
            id: text("id").unwrap_or_default(),
            model: text("model").unwrap_or_default(),
            role: text("role").unwrap_or_default(),
            stop_reason: text("stop_reason"),
            stop_sequence: text("stop_sequence"),
            stop_details: obj.get("stop_details").filter(|v| !v.is_null()).cloned(),
            usage: obj.get("usage").cloned().unwrap_or(Value::Null),
            content,
            extra,
        })
    }

    /// `{"role":"assistant","content":[...]}` with the content blocks cloned
    /// untouched (nothing is stripped), ready to append to the history.
    pub fn to_assistant_param(&self) -> Value {
        json!({ "role": "assistant", "content": self.content })
    }
}
