//! Frames Twilio sends to the server.

use std::fmt;

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use super::FrameError;

/// The `customParameters` object of a `setup` frame: string values only, in wire order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomParameters(Vec<(String, String)>);

impl CustomParameters {
    /// The value of a parameter.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Name and value pairs in wire order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Number of parameters.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True when there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for CustomParameters {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de> Deserialize<'de> for CustomParameters {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CustomParameters;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with string values")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut out: Vec<(String, String)> = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, String>()? {
                    // a repeated key keeps its first position and takes the last value, as a JS object does
                    match out.iter_mut().find(|(ek, _)| *ek == k) {
                        Some(slot) => slot.1 = v,
                        None => out.push((k, v)),
                    }
                }
                Ok(CustomParameters(out))
            }
        }
        d.deserialize_map(V)
    }
}

/// `setup`: the first frame of a call. Every field is optional.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SetupFrame {
    /// Conversation Relay session id (`VX...`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Account SID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_sid: Option<String>,
    /// Parent call SID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_call_sid: Option<String>,
    /// Call SID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_sid: Option<String>,
    /// Caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Called party.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Forwarding number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarded_from: Option<String>,
    /// Call type, for example `PSTN`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_type: Option<String>,
    /// Caller name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_name: Option<String>,
    /// `inbound` or `outbound`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// Call status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_status: Option<String>,
    /// The `<Parameter>` values from the TwiML.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_parameters: Option<CustomParameters>,
    /// Every other field (for example `connectionType`, `reconnectAttempt`), in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `prompt`: the caller said something.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PromptFrame {
    /// The transcribed speech.
    pub voice_prompt: String,
    /// Language of the speech.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// True when this is the final transcript of the utterance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<bool>,
    /// Every other field (for example `turnState`), in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `interrupt`: the caller interrupted the agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct InterruptFrame {
    /// What the agent had said when interrupted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utterance_until_interrupt: Option<String>,
    /// How long the agent had been speaking, in ms (a JSON number, so `460` stays `460`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_until_interrupt_ms: Option<Number>,
    /// Every other field, in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `dtmf`: the caller pressed a key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DtmfFrame {
    /// The key.
    pub digit: String,
    /// Every other field, in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `info`: an informational message (for example a config update; `name` and `value` land in `extra`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InfoFrame {
    /// Description, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Every other field, in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `error`: Twilio rejected something the server sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ErrorFrame {
    /// What went wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Every other field, in wire order.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A frame whose `type` this crate does not know (or that has no `type`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct UnknownFrame {
    /// The `type` value; empty when the frame has none.
    pub type_: String,
    /// The complete object as received, including `type`, in wire order.
    pub fields: Map<String, Value>,
}

/// A frame from Twilio.
// `setup` arrives once per call, so keeping it unboxed is simpler than the size gap is costly.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum IncomingFrame {
    /// `setup`
    Setup(SetupFrame),
    /// `prompt`
    Prompt(PromptFrame),
    /// `interrupt`
    Interrupt(InterruptFrame),
    /// `dtmf`
    Dtmf(DtmfFrame),
    /// `info`
    Info(InfoFrame),
    /// `error`
    Error(ErrorFrame),
    /// Any other `type`, kept whole.
    Unknown(UnknownFrame),
}

impl IncomingFrame {
    /// Parse one frame from JSON text.
    pub fn parse(text: &str) -> Result<IncomingFrame, FrameError> {
        Self::parse_with_raw(text).map(|(frame, _)| frame)
    }

    /// Parse one frame and also return the original JSON value, whose objects keep the exact
    /// wire key order (use it to dump the frame verbatim, for example into an LLM prompt).
    pub fn parse_with_raw(text: &str) -> Result<(IncomingFrame, Value), FrameError> {
        let raw: Value = serde_json::from_str(text).map_err(FrameError::Json)?;
        let frame = Self::from_value(&raw)?;
        Ok((frame, raw))
    }

    /// Build a frame from an already parsed JSON value.
    pub fn from_value(raw: &Value) -> Result<IncomingFrame, FrameError> {
        let Value::Object(obj) = raw else {
            return Err(FrameError::NotAnObject);
        };
        let frame_type = match obj.get("type") {
            None => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Err(FrameError::TypeNotString),
        };
        // The typed structs keep unknown fields in `extra`, so `type` must not land there.
        let body = || {
            let mut m = obj.clone();
            m.shift_remove("type");
            Value::Object(m)
        };
        fn typed<T: serde::de::DeserializeOwned>(
            frame_type: &str,
            body: Value,
        ) -> Result<T, FrameError> {
            T::deserialize(&body).map_err(|source| FrameError::Invalid {
                frame_type: frame_type.to_owned(),
                source,
            })
        }
        Ok(match frame_type {
            "setup" => IncomingFrame::Setup(typed(frame_type, body())?),
            "prompt" => IncomingFrame::Prompt(typed(frame_type, body())?),
            "interrupt" => IncomingFrame::Interrupt(typed(frame_type, body())?),
            "dtmf" => IncomingFrame::Dtmf(typed(frame_type, body())?),
            "info" => IncomingFrame::Info(typed(frame_type, body())?),
            "error" => IncomingFrame::Error(typed(frame_type, body())?),
            other => IncomingFrame::Unknown(UnknownFrame {
                type_: other.to_owned(),
                fields: obj.clone(),
            }),
        })
    }

    /// The wire `type` of this frame.
    pub fn type_name(&self) -> &str {
        match self {
            IncomingFrame::Setup(_) => "setup",
            IncomingFrame::Prompt(_) => "prompt",
            IncomingFrame::Interrupt(_) => "interrupt",
            IncomingFrame::Dtmf(_) => "dtmf",
            IncomingFrame::Info(_) => "info",
            IncomingFrame::Error(_) => "error",
            IncomingFrame::Unknown(u) => &u.type_,
        }
    }
}

impl<'de> Deserialize<'de> for IncomingFrame {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(d)?;
        IncomingFrame::from_value(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize)]
struct Tagged<'a, T: Serialize> {
    #[serde(rename = "type")]
    type_: &'static str,
    #[serde(flatten)]
    frame: &'a T,
}

fn tagged<T: Serialize, S: Serializer>(
    type_: &'static str,
    frame: &T,
    s: S,
) -> Result<S::Ok, S::Error> {
    Tagged { type_, frame }.serialize(s)
}

impl Serialize for IncomingFrame {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            IncomingFrame::Setup(f) => tagged("setup", f, s),
            IncomingFrame::Prompt(f) => tagged("prompt", f, s),
            IncomingFrame::Interrupt(f) => tagged("interrupt", f, s),
            IncomingFrame::Dtmf(f) => tagged("dtmf", f, s),
            IncomingFrame::Info(f) => tagged("info", f, s),
            IncomingFrame::Error(f) => tagged("error", f, s),
            IncomingFrame::Unknown(u) => u.fields.serialize(s),
        }
    }
}
