//! Frames the server sends to Twilio.

use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::FrameError;

/// `text`: speak a token (or the whole reply).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TextFrame {
    /// The text to speak; may be empty.
    pub token: String,
    /// True on the final token of a reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<bool>,
    /// Language of the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Whether the caller may interrupt this speech.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interruptible: Option<bool>,
    /// Whether later speech may pre-empt this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preemptible: Option<bool>,
}

impl TextFrame {
    /// A text frame with only the token set.
    pub fn new(token: impl Into<String>) -> Self {
        TextFrame {
            token: token.into(),
            last: None,
            lang: None,
            interruptible: None,
            preemptible: None,
        }
    }
    /// Set `last`.
    pub fn last(mut self, last: bool) -> Self {
        self.last = Some(last);
        self
    }
    /// Set `lang`.
    pub fn lang(mut self, lang: impl Into<String>) -> Self {
        self.lang = Some(lang.into());
        self
    }
    /// Set `interruptible`.
    pub fn interruptible(mut self, v: bool) -> Self {
        self.interruptible = Some(v);
        self
    }
    /// Set `preemptible`.
    pub fn preemptible(mut self, v: bool) -> Self {
        self.preemptible = Some(v);
        self
    }
}

/// `play`: play an audio file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PlayFrame {
    /// URL of the audio.
    pub source: String,
    /// Repeat count (wire name `loop`).
    #[serde(rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_: Option<u32>,
    /// Whether the caller may interrupt the audio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interruptible: Option<bool>,
    /// Whether later speech may pre-empt the audio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preemptible: Option<bool>,
}

impl PlayFrame {
    /// A play frame with only the source set.
    pub fn new(source: impl Into<String>) -> Self {
        PlayFrame {
            source: source.into(),
            loop_: None,
            interruptible: None,
            preemptible: None,
        }
    }
    /// Set the repeat count.
    pub fn loop_(mut self, n: u32) -> Self {
        self.loop_ = Some(n);
        self
    }
    /// Set `interruptible`.
    pub fn interruptible(mut self, v: bool) -> Self {
        self.interruptible = Some(v);
        self
    }
    /// Set `preemptible`.
    pub fn preemptible(mut self, v: bool) -> Self {
        self.preemptible = Some(v);
        self
    }
}

/// `sendDigits`: send DTMF tones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SendDigitsFrame {
    /// Non-empty, only `0-9 w * #` (`w` is a half-second pause).
    pub digits: String,
}

impl SendDigitsFrame {
    /// Validate like Twilio does (`^[0-9w*#]+$`) and build the frame.
    pub fn new(digits: impl Into<String>) -> Result<Self, FrameError> {
        let digits = digits.into();
        if digits.is_empty()
            || !digits
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'w' | '*' | '#'))
        {
            return Err(FrameError::InvalidDigits(digits));
        }
        Ok(SendDigitsFrame { digits })
    }
}

/// `language`: switch the text-to-speech and/or transcription language mid-call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LanguageFrame {
    /// Text-to-speech language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tts_language: Option<String>,
    /// Speech-to-text language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcription_language: Option<String>,
}

impl LanguageFrame {
    /// At least one language is required.
    pub fn new(
        tts_language: Option<&str>,
        transcription_language: Option<&str>,
    ) -> Result<Self, FrameError> {
        if tts_language.is_none() && transcription_language.is_none() {
            return Err(FrameError::NoLanguage);
        }
        Ok(LanguageFrame {
            tts_language: tts_language.map(str::to_owned),
            transcription_language: transcription_language.map(str::to_owned),
        })
    }
}

/// `end`: end the session, optionally handing data back to the call flow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct EndFrame {
    /// JSON text delivered to the action URL as `HandoffData`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_data: Option<String>,
}

impl EndFrame {
    /// End without handoff data.
    pub fn new() -> Self {
        EndFrame::default()
    }
    /// End with handoff data; the value is stringified to the JSON text the wire expects.
    pub fn with_handoff<T: Serialize + ?Sized>(data: &T) -> Result<Self, FrameError> {
        Ok(EndFrame {
            handoff_data: Some(serde_json::to_string(data).map_err(FrameError::Handoff)?),
        })
    }
}

/// A frame to send to Twilio.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum OutgoingFrame {
    /// `text`
    Text(TextFrame),
    /// `play`
    Play(PlayFrame),
    /// `sendDigits`
    SendDigits(SendDigitsFrame),
    /// `language`
    Language(LanguageFrame),
    /// `end`
    End(EndFrame),
    /// Any other message (for example `config` or `hints`), sent exactly as given, so a new
    /// Twilio message needs no crate release. Include the `type` key yourself.
    Custom(Map<String, Value>),
}

macro_rules! from_frame {
    ($($ty:ident => $variant:ident),*) => {$(
        impl From<$ty> for OutgoingFrame {
            fn from(f: $ty) -> Self { OutgoingFrame::$variant(f) }
        }
    )*};
}
from_frame!(TextFrame => Text, PlayFrame => Play, SendDigitsFrame => SendDigits, LanguageFrame => Language, EndFrame => End);

impl OutgoingFrame {
    /// The frame as compact JSON text.
    pub fn to_json(&self) -> String {
        // Strings, bools and integers only: serialisation cannot fail.
        serde_json::to_string(self).expect("frames always serialise")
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

impl Serialize for OutgoingFrame {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            OutgoingFrame::Text(f) => tagged("text", f, s),
            OutgoingFrame::Play(f) => tagged("play", f, s),
            OutgoingFrame::SendDigits(f) => tagged("sendDigits", f, s),
            OutgoingFrame::Language(f) => tagged("language", f, s),
            OutgoingFrame::End(f) => tagged("end", f, s),
            OutgoingFrame::Custom(m) => m.serialize(s),
        }
    }
}
