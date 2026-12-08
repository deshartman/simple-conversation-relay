//! Stream events: the typed envelope around raw JSON.
//!
//! Only the envelope and delta kinds are interpreted. Everything else stays a
//! raw [`serde_json::Value`], and every event keeps the full parsed JSON
//! ([`StreamEvent::raw`]). Unknown event or delta types never fail.

use serde_json::Value;

use crate::error::{ApiErrorBody, Error};
use crate::sse::RawFrame;

/// A content block delta.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Delta {
    /// `text_delta`: text to append.
    Text(String),
    /// `input_json_delta`: a fragment of tool input JSON.
    InputJson(String),
    /// `thinking_delta`: thinking text to append.
    Thinking(String),
    /// `signature_delta`: the thinking block signature (replaces, never appends).
    Signature(String),
    /// `citations_delta`: one citation object to append.
    Citation(Value),
    /// Any other (or malformed) delta, kept whole.
    Unknown(Value),
}

impl Delta {
    /// Interpret a `delta` object.
    pub fn from_value(delta: &Value) -> Delta {
        let s = |key: &str| delta.get(key).and_then(Value::as_str).map(str::to_owned);
        let known = match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => s("text").map(Delta::Text),
            Some("input_json_delta") => s("partial_json").map(Delta::InputJson),
            Some("thinking_delta") => s("thinking").map(Delta::Thinking),
            Some("signature_delta") => s("signature").map(Delta::Signature),
            Some("citations_delta") => delta.get("citation").cloned().map(Delta::Citation),
            _ => None,
        };
        known.unwrap_or_else(|| Delta::Unknown(delta.clone()))
    }
}

/// One event of a Messages stream. Every variant carries `raw`, the whole
/// parsed event JSON (not re-serialised).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StreamEvent {
    /// `message_start`.
    MessageStart {
        /// The `message` object.
        message: Value,
        /// Whole event JSON.
        raw: Value,
    },
    /// `content_block_start`.
    ContentBlockStart {
        /// Block index.
        index: usize,
        /// The initial block.
        content_block: Value,
        /// Whole event JSON.
        raw: Value,
    },
    /// `content_block_delta`.
    ContentBlockDelta {
        /// Block index.
        index: usize,
        /// The delta.
        delta: Delta,
        /// Whole event JSON.
        raw: Value,
    },
    /// `content_block_stop`.
    ContentBlockStop {
        /// Block index.
        index: usize,
        /// Whole event JSON.
        raw: Value,
    },
    /// `message_delta`.
    MessageDelta {
        /// The `delta` object (`stop_reason`, `stop_sequence`, ...).
        delta: Value,
        /// The `usage` object.
        usage: Value,
        /// Whole event JSON.
        raw: Value,
    },
    /// `message_stop`.
    MessageStop {
        /// Whole event JSON.
        raw: Value,
    },
    /// `ping`.
    Ping {
        /// Whole event JSON (`null` if the frame data was not JSON).
        raw: Value,
    },
    /// In-stream `error` event.
    Error {
        /// The parsed error.
        error: ApiErrorBody,
        /// Whole event JSON.
        raw: Value,
    },
    /// Any event type this crate does not know (or a known type with an
    /// unusable shape). The accumulator ignores it.
    Unknown(Value),
}

impl StreamEvent {
    /// The whole parsed JSON of the event.
    pub fn raw(&self) -> &Value {
        match self {
            StreamEvent::MessageStart { raw, .. }
            | StreamEvent::ContentBlockStart { raw, .. }
            | StreamEvent::ContentBlockDelta { raw, .. }
            | StreamEvent::ContentBlockStop { raw, .. }
            | StreamEvent::MessageDelta { raw, .. }
            | StreamEvent::MessageStop { raw }
            | StreamEvent::Ping { raw }
            | StreamEvent::Error { raw, .. }
            | StreamEvent::Unknown(raw) => raw,
        }
    }

    /// Interpret a parsed event JSON. `event_name` is the SSE `event:` field;
    /// the JSON `type` is authoritative and the name is only a fallback.
    pub fn from_value(raw: Value, event_name: Option<&str>) -> StreamEvent {
        let kind = raw
            .get("type")
            .and_then(Value::as_str)
            .or(event_name)
            .map(str::to_owned);
        #[cfg(feature = "tracing")]
        if let (Some(k), Some(n)) = (&kind, event_name)
            && k != n
        {
            tracing::debug!(event_name = n, data_type = %k, "SSE event name and data.type disagree; trusting data.type");
        }
        let index = |raw: &Value| raw.get("index").and_then(Value::as_u64).map(|i| i as usize);
        let known = match kind.as_deref() {
            Some("message_start") => {
                raw.get("message")
                    .cloned()
                    .map(|message| StreamEvent::MessageStart {
                        message,
                        raw: raw.clone(),
                    })
            }
            Some("content_block_start") => {
                index(&raw)
                    .zip(raw.get("content_block").cloned())
                    .map(|(index, content_block)| StreamEvent::ContentBlockStart {
                        index,
                        content_block,
                        raw: raw.clone(),
                    })
            }
            Some("content_block_delta") => {
                index(&raw).zip(raw.get("delta")).map(|(index, delta)| {
                    StreamEvent::ContentBlockDelta {
                        index,
                        delta: Delta::from_value(delta),
                        raw: raw.clone(),
                    }
                })
            }
            Some("content_block_stop") => index(&raw).map(|index| StreamEvent::ContentBlockStop {
                index,
                raw: raw.clone(),
            }),
            Some("message_delta") => {
                raw.get("delta")
                    .cloned()
                    .map(|delta| StreamEvent::MessageDelta {
                        delta,
                        usage: raw.get("usage").cloned().unwrap_or(Value::Null),
                        raw: raw.clone(),
                    })
            }
            Some("message_stop") => Some(StreamEvent::MessageStop { raw: raw.clone() }),
            Some("ping") => Some(StreamEvent::Ping { raw: raw.clone() }),
            Some("error") => Some(StreamEvent::Error {
                error: api_error_body(&raw),
                raw: raw.clone(),
            }),
            _ => None,
        };
        known.unwrap_or(StreamEvent::Unknown(raw))
    }
}

/// Build an [`ApiErrorBody`] from `{"type":"error","error":{...}}` (or from a
/// bare error object).
pub(crate) fn api_error_body(raw: &Value) -> ApiErrorBody {
    let obj = raw.get("error").filter(|e| e.is_object()).unwrap_or(raw);
    let text = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    ApiErrorBody {
        r#type: text("type"),
        message: text("message"),
        raw: obj.clone(),
    }
}

/// Turn one SSE frame into an event.
///
/// Returns `Ok(None)` for frames with empty data (skipped, as the official
/// SDK does). A `ping` whose data is not JSON still yields `Ping`. Any other
/// frame whose data is not JSON is [`Error::Decode`].
pub fn parse_frame(frame: &RawFrame) -> Result<Option<StreamEvent>, Error> {
    if frame.data.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<Value>(&frame.data) {
        Ok(raw) => Ok(Some(StreamEvent::from_value(raw, frame.event.as_deref()))),
        Err(_) if frame.event.as_deref() == Some("ping") => {
            Ok(Some(StreamEvent::Ping { raw: Value::Null }))
        }
        Err(source) => Err(Error::Decode {
            source,
            raw_frame: frame.data.clone(),
        }),
    }
}
