//! The verbs a Conversation Relay server emits. Everything lowers to [`Node`]; use [`Node`]
//! directly for any verb not modelled here.
use std::fmt;

use super::node::{AttrValue, Node, TwimlError};
use super::writer::write_document;

/// The `<Response>` root.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VoiceResponse {
    children: Vec<Node>,
}

impl VoiceResponse {
    /// An empty response, which renders as `<Response/>`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `<Connect>`.
    #[must_use]
    pub fn connect(self, connect: Connect) -> Self {
        self.push(connect)
    }

    /// Appends `<Play>`.
    #[must_use]
    pub fn play(self, play: Play) -> Self {
        self.push(play)
    }

    /// Appends any element (the escape hatch for verbs not modelled here).
    #[must_use]
    pub fn push(mut self, node: impl Into<Node>) -> Self {
        self.children.push(node.into());
        self
    }

    /// Renders the document. Fails where xmlbuilder throws (bad names, illegal text characters).
    pub fn to_xml(&self) -> Result<String, TwimlError> {
        write_document(&Node {
            name: "Response".to_owned(),
            attrs: Vec::new(),
            children: self.children.clone(),
            text: None,
        })
    }
}

impl fmt::Display for VoiceResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xml().map_err(|_| fmt::Error)?)
    }
}

/// `<Connect action="...">`.
#[derive(Debug, Clone, PartialEq)]
pub struct Connect(Node);

impl Connect {
    /// A bare `<Connect>`.
    pub fn new() -> Self {
        Self(Node::new("Connect"))
    }

    /// Sets the `action` URL.
    #[must_use]
    pub fn action(self, url: impl Into<String>) -> Self {
        Self(self.0.attr("action", url.into()))
    }

    /// Appends `<ConversationRelay>`.
    #[must_use]
    pub fn conversation_relay(self, relay: ConversationRelay) -> Self {
        Self(self.0.child(relay))
    }
}

impl Default for Connect {
    fn default() -> Self {
        Self::new()
    }
}

/// `<ConversationRelay url="...">` with any attributes and `Language` / `Parameter` children.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRelay(Node);

impl ConversationRelay {
    /// `url` is always the first attribute.
    pub fn new(url: impl Into<String>) -> Self {
        Self(Node::new("ConversationRelay").attr("url", url.into()))
    }

    /// Sets any attribute (`ttsProvider`, `interruptible`, ...), in call order; last write wins
    /// and keeps the first position.
    #[must_use]
    pub fn attr(self, name: impl Into<String>, value: impl Into<AttrValue>) -> Self {
        Self(self.0.attr(name, value))
    }

    /// Copies a JSON object's entries as attributes, in map order (the server's pass-through).
    /// `null` entries are omitted; object values are an error.
    #[cfg(feature = "json")]
    pub fn attrs_from_json(
        self,
        map: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, TwimlError> {
        Ok(Self(self.0.attrs_from_json(map)?))
    }

    /// Appends a `<Language>` child.
    #[must_use]
    pub fn language(self, language: Language) -> Self {
        Self(self.0.child(language))
    }

    /// Appends `<Parameter name="..." value="..."/>`.
    #[must_use]
    pub fn parameter(self, name: impl Into<String>, value: impl Into<String>) -> Self {
        Self(self.0.child(Parameter::new(name, value)))
    }

    /// Appends any child element, keeping call order with `Language` and `Parameter`.
    #[must_use]
    pub fn push(self, node: impl Into<Node>) -> Self {
        Self(self.0.child(node))
    }
}

/// `<Language code="...">`.
#[derive(Debug, Clone, PartialEq)]
pub struct Language(Node);

impl Language {
    /// A language entry with its `code`.
    pub fn new(code: impl Into<String>) -> Self {
        Self(Node::new("Language").attr("code", code.into()))
    }

    /// Sets any attribute.
    #[must_use]
    pub fn attr(self, name: impl Into<String>, value: impl Into<AttrValue>) -> Self {
        Self(self.0.attr(name, value))
    }

    /// Sets `ttsProvider`.
    #[must_use]
    pub fn tts_provider(self, v: impl Into<String>) -> Self {
        self.attr("ttsProvider", v.into())
    }

    /// Sets `voice`.
    #[must_use]
    pub fn voice(self, v: impl Into<String>) -> Self {
        self.attr("voice", v.into())
    }

    /// Sets `transcriptionProvider`.
    #[must_use]
    pub fn transcription_provider(self, v: impl Into<String>) -> Self {
        self.attr("transcriptionProvider", v.into())
    }

    /// Sets `speechModel`.
    #[must_use]
    pub fn speech_model(self, v: impl Into<String>) -> Self {
        self.attr("speechModel", v.into())
    }
}

/// `<Parameter name="..." value="..."/>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Parameter(Node);

impl Parameter {
    /// A parameter with a value.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self(
            Node::new("Parameter")
                .attr("name", name.into())
                .attr("value", value.into()),
        )
    }

    /// A parameter with no `value` attribute at all (not an empty one).
    pub fn without_value(name: impl Into<String>) -> Self {
        Self(Node::new("Parameter").attr("name", name.into()))
    }
}

/// `<Play loop="n">url</Play>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Play(Node);

impl Play {
    /// The URL is the text node; an empty URL renders `<Play/>`.
    pub fn new(url: impl Into<String>) -> Self {
        Self(Node::new("Play").text(url.into()))
    }

    /// Sets `loop`.
    #[must_use]
    pub fn loop_(self, times: u32) -> Self {
        Self(self.0.attr("loop", times))
    }
}

/// The values of the `interruptible` attribute: a boolean or one of the enum strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Interruptible {
    /// `true` or `false`.
    Bool(bool),
    /// `"none"`.
    None,
    /// `"dtmf"`.
    Dtmf,
    /// `"speech"`.
    Speech,
    /// `"any"`.
    Any,
}

impl From<Interruptible> for AttrValue {
    fn from(v: Interruptible) -> Self {
        match v {
            Interruptible::Bool(b) => Self::Bool(b),
            Interruptible::None => Self::Str("none".to_owned()),
            Interruptible::Dtmf => Self::Str("dtmf".to_owned()),
            Interruptible::Speech => Self::Str("speech".to_owned()),
            Interruptible::Any => Self::Str("any".to_owned()),
        }
    }
}

macro_rules! into_node {
    ($($t:ty),*) => {$(
        impl From<$t> for Node {
            fn from(v: $t) -> Node {
                v.0
            }
        }
    )*};
}
into_node!(Connect, ConversationRelay, Language, Parameter, Play);
