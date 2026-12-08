//! Message accumulator: a port of the official TypeScript SDK's
//! `MessageStream#accumulateMessage`.
//!
//! Derived from `anthropics/anthropic-sdk-typescript` (Apache-2.0),
//! `src/lib/MessageStream.ts` L626-745 and `src/internal/message-stream-utils.ts`
//! (`withLazyInput`), version 1.17.0; translated to Rust with changes (see
//! `NOTICE`). Deliberate differences: tool input JSON is parsed strictly at
//! `content_block_stop` unless [`Accumulator::lenient_tool_input`] is on (the SDK
//! uses a tolerant lazy partial parse), and the
//! partial tool-input buffer lives in a side table instead of a hidden
//! property, so content blocks stay clean and round-trip.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::error::{ApiErrorBody, Error};
use crate::event::{Delta, StreamEvent};
use crate::message::Message;

/// Builds the final [`Message`] from a stream of [`StreamEvent`]s.
#[derive(Debug, Default)]
pub struct Accumulator {
    snapshot: Option<Value>,
    json_bufs: HashMap<usize, String>,
    stopped: bool,
    error: Option<(ApiErrorBody, String)>,
    lenient_tool_input: bool,
}

/// SDK `tracksToolInput` (L52).
fn tracks_tool_input(obj: &Map<String, Value>) -> bool {
    matches!(
        obj.get("type").and_then(Value::as_str),
        Some("tool_use" | "server_tool_use")
    )
}

/// `snapshot.content.at(index)` as a mutable object.
fn block_mut(snapshot: &mut Option<Value>, index: usize) -> Option<&mut Map<String, Value>> {
    snapshot
        .as_mut()?
        .get_mut("content")?
        .as_array_mut()?
        .get_mut(index)?
        .as_object_mut()
}

/// JS `obj.key = value`: a missing source value (`undefined`) removes the key
/// when serialised, so absent means remove.
fn assign(obj: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    match value {
        Some(v) => {
            obj.insert(key.to_owned(), v.clone());
        }
        None => {
            obj.shift_remove(key);
        }
    }
}

/// `if (value != null) obj.key = value`.
fn assign_if_present(obj: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(v) = value.filter(|v| !v.is_null()) {
        obj.insert(key.to_owned(), v.clone());
    }
}

impl Accumulator {
    /// A fresh accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse accumulated tool input like the SDK's lazy partial parser
    /// ([`partial_json::partial_parse`](crate::partial_json::partial_parse)):
    /// a truncated buffer such as `{"a":` becomes `{}` instead of failing the
    /// stream. Default `false` (strict). Input that is not truncated JSON
    /// still fails with [`Error::Decode`].
    pub fn lenient_tool_input(mut self, on: bool) -> Self {
        self.lenient_tool_input = on;
        self
    }

    /// The current partial message (a JSON object), once `message_start` was seen.
    pub fn snapshot(&self) -> Option<&Value> {
        self.snapshot.as_ref()
    }

    /// Whether `message_stop` was seen.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Apply one event.
    pub fn apply(&mut self, event: &StreamEvent) -> Result<(), Error> {
        // SDK L629-634: message_start.
        if let StreamEvent::MessageStart { message, .. } = event {
            if self.snapshot.is_some() {
                return Err(Error::Protocol(
                    "Unexpected event order, got message_start before receiving \"message_stop\""
                        .into(),
                ));
            }
            self.snapshot = Some(message.clone());
            return Ok(());
        }
        // SDK L636: `if (!snapshot) return;`
        if self.snapshot.is_none() {
            // An in-stream error before message_start still ends the stream.
            self.record_error(event);
            return Ok(());
        }
        match event {
            StreamEvent::MessageStop { .. } => self.stopped = true,
            StreamEvent::MessageDelta { delta, usage, .. } => self.message_delta(delta, usage),
            StreamEvent::ContentBlockStart { content_block, .. } => {
                if let Some(content) = self.content_mut() {
                    content.push(content_block.clone());
                }
            }
            StreamEvent::ContentBlockDelta { index, delta, .. } => {
                self.content_block_delta(*index, delta)
            }
            StreamEvent::ContentBlockStop { index, .. } => self.content_block_stop(*index)?,
            _ => self.record_error(event),
        }
        Ok(())
    }

    fn record_error(&mut self, event: &StreamEvent) {
        if let StreamEvent::Error { error, raw } = event {
            self.error = Some((error.clone(), raw.to_string()));
        }
    }

    fn snapshot_obj(&mut self) -> Option<&mut Map<String, Value>> {
        self.snapshot.as_mut().and_then(Value::as_object_mut)
    }

    fn content_mut(&mut self) -> Option<&mut Vec<Value>> {
        let obj = self.snapshot_obj()?;
        if !obj.get("content").is_some_and(Value::is_array) {
            obj.insert("content".into(), Value::Array(Vec::new()));
        }
        obj.get_mut("content").and_then(Value::as_array_mut)
    }

    /// SDK L641-672.
    fn message_delta(&mut self, delta: &Value, usage: &Value) {
        let Some(snap) = self.snapshot_obj() else {
            return;
        };
        // L642-644: assigned unconditionally.
        assign(snap, "stop_reason", delta.get("stop_reason"));
        assign(snap, "stop_sequence", delta.get("stop_sequence"));
        assign(snap, "stop_details", delta.get("stop_details"));
        // L647-649: container copied if non-null.
        assign_if_present(snap, "container", delta.get("container"));
        if !snap.get("usage").is_some_and(Value::is_object) {
            snap.insert("usage".into(), Value::Object(Map::new()));
        }
        let Some(Value::Object(snap_usage)) = snap.get_mut("usage") else {
            return;
        };
        // L645: output_tokens always overwritten.
        assign(snap_usage, "output_tokens", usage.get("output_tokens"));
        // L651-671: input_tokens, cache_*, server_tool_use, output_tokens_details
        // only when present and non-null. Superset of the SDK list: any other
        // usage key present in the event follows the same rule.
        if let Value::Object(event_usage) = usage {
            for (k, v) in event_usage {
                if k != "output_tokens" {
                    assign_if_present(snap_usage, k, Some(v));
                }
            }
        }
    }

    /// SDK L677-728.
    fn content_block_delta(&mut self, index: usize, delta: &Delta) {
        let Some(obj) = block_mut(&mut self.snapshot, index) else {
            return; // `.at(index)` out of range: undefined, no-op
        };
        match delta {
            // L681-689
            Delta::Text(text) if is_type_obj(obj, "text") => {
                let mut s = obj
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                s.push_str(text);
                obj.insert("text".into(), Value::String(s));
            }
            // L690-698
            Delta::Citation(citation) if is_type_obj(obj, "text") => {
                let mut list = match obj.get("citations") {
                    Some(Value::Array(a)) => a.clone(),
                    _ => Vec::new(), // `citations ?? []`
                };
                list.push(citation.clone());
                obj.insert("citations".into(), Value::Array(list));
            }
            // L699-705: only tool_use / server_tool_use buffer input.
            Delta::InputJson(part) if tracks_tool_input(obj) => {
                self.json_bufs.entry(index).or_default().push_str(part);
            }
            // L706-714
            Delta::Thinking(text) if is_type_obj(obj, "thinking") => {
                let mut s = obj
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                s.push_str(text);
                obj.insert("thinking".into(), Value::String(s));
            }
            // L715-723: REPLACE, not append.
            Delta::Signature(sig) if is_type_obj(obj, "thinking") => {
                obj.insert("signature".into(), Value::String(sig.clone()));
            }
            // Unknown deltas and deltas for a mismatching block type: no-op.
            _ => {}
        }
    }

    /// SDK L730-743 (`content_block_stop`), plus the strict parse (deviation).
    fn content_block_stop(&mut self, index: usize) -> Result<(), Error> {
        let Some(buf) = self.json_bufs.remove(&index) else {
            return Ok(());
        };
        let Some(block) = block_mut(&mut self.snapshot, index) else {
            return Ok(());
        };
        // SDK `withLazyInput`: an empty buffer yields `{}`.
        let input = if buf.is_empty() {
            Value::Object(Map::new())
        } else {
            let parsed = if self.lenient_tool_input {
                crate::partial_json::partial_parse(&buf)
            } else {
                serde_json::from_str(&buf)
            };
            parsed.map_err(|source| Error::Decode {
                source,
                raw_frame: buf,
            })?
        };
        block.insert("input".into(), input);
        Ok(())
    }

    /// The final message. `Err(Api)` if an in-stream error event was applied,
    /// `Err(StreamEnded)` if `message_stop` was never seen.
    pub fn finish(&self) -> Result<Message, Error> {
        if let Some((error, raw)) = &self.error {
            return Err(Error::Api {
                error: error.clone(),
                raw: raw.clone(),
            });
        }
        match (&self.snapshot, self.stopped) {
            (Some(snapshot), true) => Message::from_value(snapshot),
            _ => Err(Error::StreamEnded),
        }
    }
}

fn is_type_obj(obj: &Map<String, Value>, ty: &str) -> bool {
    obj.get("type").and_then(Value::as_str) == Some(ty)
}
