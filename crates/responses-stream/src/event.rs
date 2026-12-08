//! Lenient decoding of Responses API stream events.
//!
//! Every decoded event keeps its parsed JSON and the exact `data:` text. Only fields
//! this crate depends on are required; everything else is optional and unknown
//! fields are ignored. Unknown event types become [`EventKind::Unknown`], never errors.

use serde_json::Value;

use crate::error::{DecodeSource, Error};
use crate::sse::RawFrame;

/// Token usage from a terminal event. Every field is optional because proxies omit them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Usage {
    /// `input_tokens`.
    pub input_tokens: Option<u64>,
    /// `output_tokens`.
    pub output_tokens: Option<u64>,
    /// `total_tokens`.
    pub total_tokens: Option<u64>,
    /// `input_tokens_details.cached_tokens`.
    pub cached_tokens: Option<u64>,
    /// `output_tokens_details.reasoning_tokens`.
    pub reasoning_tokens: Option<u64>,
}

/// The parts of a `response` object this crate surfaces. The rest is in [`Event::raw`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResponseSummary {
    /// `response.id`.
    pub id: Option<String>,
    /// `response.status`.
    pub status: Option<String>,
    /// `response.usage`.
    pub usage: Option<Usage>,
}

/// An API error body, from `response.failed` or the stream-level `error` event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApiErrorBody {
    /// Error code.
    pub code: Option<String>,
    /// Human-readable message.
    pub message: Option<String>,
    /// Offending parameter.
    pub param: Option<String>,
    /// Error `type`, when present.
    pub error_type: Option<String>,
}

impl std::fmt::Display for ApiErrorBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {}",
            self.code.as_deref().unwrap_or("unknown"),
            self.message.as_deref().unwrap_or("")
        )
    }
}

/// The item inside `response.output_item.added`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum OutputItem {
    /// A function call.
    FunctionCall {
        /// Item id (`fc_...`); absent from some proxies.
        id: Option<String>,
        /// The call id to answer with `function_call_output`.
        call_id: String,
        /// Function name.
        name: String,
        /// Initial arguments (normally empty).
        arguments: String,
    },
    /// An assistant message.
    Message {
        /// Item id.
        id: Option<String>,
    },
    /// Anything else, as raw JSON.
    Other(Value),
}

/// A decoded event. See [`Event::kind`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum EventKind {
    /// `response.output_text.delta`.
    OutputTextDelta {
        /// Item id.
        item_id: Option<String>,
        /// Output index.
        output_index: Option<u64>,
        /// Content index.
        content_index: Option<u64>,
        /// The text.
        delta: String,
        /// Ordering hint; absent from LiteLLM translations.
        sequence_number: Option<u64>,
    },
    /// `response.output_item.added`.
    OutputItemAdded {
        /// Output index.
        output_index: Option<u64>,
        /// The item.
        item: OutputItem,
        /// Ordering hint.
        sequence_number: Option<u64>,
    },
    /// `response.function_call_arguments.delta`.
    FunctionCallArgumentsDelta {
        /// Item id.
        item_id: Option<String>,
        /// Output index.
        output_index: Option<u64>,
        /// Argument text fragment.
        delta: String,
        /// Ordering hint.
        sequence_number: Option<u64>,
    },
    /// `response.function_call_arguments.done`.
    FunctionCallArgumentsDone {
        /// Item id.
        item_id: Option<String>,
        /// Output index.
        output_index: Option<u64>,
        /// The complete arguments JSON text.
        arguments: String,
        /// Function name, when sent.
        name: Option<String>,
        /// Ordering hint.
        sequence_number: Option<u64>,
    },
    /// `response.completed`.
    Completed {
        /// Summary of the response.
        response: ResponseSummary,
    },
    /// `response.failed`.
    Failed {
        /// Summary of the response.
        response: ResponseSummary,
        /// `response.error`.
        error: Option<ApiErrorBody>,
    },
    /// The stream-level `error` event.
    Error {
        /// Error code.
        code: Option<String>,
        /// Message.
        message: String,
        /// Offending parameter.
        param: Option<String>,
    },
    /// Any other event type (including `response.created`, `response.incomplete`, ...).
    Unknown {
        /// The event type (`type` field, else the SSE `event:` name, else empty).
        event_type: String,
    },
}

/// One stream event: its typed [`EventKind`] plus the raw JSON and raw frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    kind: EventKind,
    raw: Value,
    raw_frame: String,
    sse_event: Option<String>,
}

impl Event {
    /// The typed view.
    pub fn kind(&self) -> &EventKind {
        &self.kind
    }

    /// Consume the event, keeping only the typed view.
    pub fn into_kind(self) -> EventKind {
        self.kind
    }

    /// The parsed `data` JSON.
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    /// The exact `data:` text of the frame.
    pub fn raw_frame(&self) -> &str {
        &self.raw_frame
    }

    /// The SSE `event:` name, if the frame had one.
    pub fn sse_event(&self) -> Option<&str> {
        self.sse_event.as_deref()
    }

    /// The error body for `response.failed` (when it has one) and `error` events.
    pub fn as_error(&self) -> Option<ApiErrorBody> {
        match &self.kind {
            EventKind::Failed { error, .. } => error.clone(),
            EventKind::Error { .. } => Some(error_body(&self.raw)),
            _ => None,
        }
    }
}

/// Result of decoding one frame.
pub(crate) enum Decoded {
    Event(Box<Event>),
    /// The `[DONE]` sentinel.
    Done,
    /// Empty data (keep-alive style); nothing to yield.
    Skip,
}

pub(crate) fn decode_frame(frame: RawFrame) -> Result<Decoded, Error> {
    let trimmed = frame.data.trim();
    if trimmed.is_empty() {
        return Ok(Decoded::Skip);
    }
    if trimmed == "[DONE]" {
        return Ok(Decoded::Done);
    }
    let fail = |source: DecodeSource, data: &str| Error::Decode {
        raw_frame: data.to_owned(),
        source,
    };
    let raw: Value =
        serde_json::from_str(&frame.data).map_err(|e| fail(DecodeSource::Json(e), &frame.data))?;
    if !raw.is_object() {
        return Err(fail(DecodeSource::NotAnObject, &frame.data));
    }
    let event_type = raw
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| frame.event.clone())
        .unwrap_or_default();
    let kind = extract(&event_type, &raw).map_err(|s| fail(s, &frame.data))?;
    Ok(Decoded::Event(Box::new(Event {
        kind,
        raw,
        raw_frame: frame.data,
        sse_event: frame.event,
    })))
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn n(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn required_str(v: &Value, key: &'static str) -> Result<String, DecodeSource> {
    s(v, key).ok_or(DecodeSource::Field(key))
}

fn extract(event_type: &str, raw: &Value) -> Result<EventKind, DecodeSource> {
    Ok(match event_type {
        "response.output_text.delta" => EventKind::OutputTextDelta {
            item_id: s(raw, "item_id"),
            output_index: n(raw, "output_index"),
            content_index: n(raw, "content_index"),
            delta: required_str(raw, "delta")?,
            sequence_number: n(raw, "sequence_number"),
        },
        "response.output_item.added" => {
            let item = raw.get("item").ok_or(DecodeSource::Field("item"))?;
            let item = match item.get("type").and_then(Value::as_str) {
                Some("function_call") => OutputItem::FunctionCall {
                    id: s(item, "id"),
                    call_id: required_str(item, "call_id")
                        .map_err(|_| DecodeSource::Field("item.call_id"))?,
                    name: required_str(item, "name")
                        .map_err(|_| DecodeSource::Field("item.name"))?,
                    arguments: s(item, "arguments").unwrap_or_default(),
                },
                Some("message") => OutputItem::Message { id: s(item, "id") },
                _ => OutputItem::Other(item.clone()),
            };
            EventKind::OutputItemAdded {
                output_index: n(raw, "output_index"),
                item,
                sequence_number: n(raw, "sequence_number"),
            }
        }
        "response.function_call_arguments.delta" => EventKind::FunctionCallArgumentsDelta {
            item_id: s(raw, "item_id"),
            output_index: n(raw, "output_index"),
            delta: required_str(raw, "delta")?,
            sequence_number: n(raw, "sequence_number"),
        },
        "response.function_call_arguments.done" => EventKind::FunctionCallArgumentsDone {
            item_id: s(raw, "item_id"),
            output_index: n(raw, "output_index"),
            arguments: required_str(raw, "arguments")?,
            name: s(raw, "name"),
            sequence_number: n(raw, "sequence_number"),
        },
        "response.completed" => EventKind::Completed {
            response: summary(raw.get("response")),
        },
        "response.failed" => {
            let response = raw.get("response");
            let error = response
                .and_then(|r| r.get("error"))
                .filter(|e| e.is_object())
                .map(body_from);
            EventKind::Failed {
                response: summary(response),
                error,
            }
        }
        "error" => {
            let body = error_body(raw);
            EventKind::Error {
                code: body.code,
                message: body.message.unwrap_or_default(),
                param: body.param,
            }
        }
        other => EventKind::Unknown {
            event_type: other.to_owned(),
        },
    })
}

fn summary(response: Option<&Value>) -> ResponseSummary {
    let Some(r) = response else {
        return ResponseSummary::default();
    };
    ResponseSummary {
        id: s(r, "id"),
        status: s(r, "status"),
        usage: r.get("usage").filter(|u| u.is_object()).map(|u| Usage {
            input_tokens: n(u, "input_tokens"),
            output_tokens: n(u, "output_tokens"),
            total_tokens: n(u, "total_tokens"),
            cached_tokens: u
                .get("input_tokens_details")
                .and_then(|d| n(d, "cached_tokens")),
            reasoning_tokens: u
                .get("output_tokens_details")
                .and_then(|d| n(d, "reasoning_tokens")),
        }),
    }
}

fn body_from(e: &Value) -> ApiErrorBody {
    ApiErrorBody {
        code: s(e, "code"),
        message: s(e, "message"),
        param: s(e, "param"),
        error_type: s(e, "type"),
    }
}

/// Flat `error` event, or a nested `{"error": {...}}` object as some proxies send.
fn error_body(raw: &Value) -> ApiErrorBody {
    match raw.get("error").filter(|e| e.is_object()) {
        Some(nested) => body_from(nested),
        None => ApiErrorBody {
            error_type: None,
            ..body_from(raw)
        },
    }
}
