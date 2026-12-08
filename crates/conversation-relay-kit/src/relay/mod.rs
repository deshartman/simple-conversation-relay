//! Conversation Relay WebSocket frames.
//!
//! Incoming frames (Twilio to you) are lenient: unknown fields are kept in `extra`, an unknown
//! `type` becomes [`IncomingFrame::Unknown`], and only a known type whose known fields have the
//! wrong JSON type is an error. Outgoing frames (you to Twilio) are strict structs with
//! validating constructors, plus [`OutgoingFrame::Custom`] for any message this crate does not
//! model (Twilio rejects unknown outgoing fields with error 64107).
//!
//! Field order: typed frames serialise known fields in documented order, then `extra` in wire
//! order. That is not always the wire order; use [`IncomingFrame::parse_with_raw`] to also get
//! the original JSON value with its exact key order.
//!
//! ```
//! use conversation_relay_kit::relay::{IncomingFrame, OutgoingFrame, TextFrame};
//!
//! let frame = IncomingFrame::parse(r#"{"type":"prompt","voicePrompt":"Hello","last":true}"#).unwrap();
//! let IncomingFrame::Prompt(p) = frame else { panic!() };
//! assert_eq!(p.voice_prompt, "Hello");
//!
//! let out = OutgoingFrame::from(TextFrame::new("Hi there").last(true));
//! assert_eq!(out.to_json(), r#"{"type":"text","token":"Hi there","last":true}"#);
//! ```

mod incoming;
mod outgoing;

pub use incoming::{
    CustomParameters, DtmfFrame, ErrorFrame, IncomingFrame, InfoFrame, InterruptFrame, PromptFrame,
    SetupFrame, UnknownFrame,
};
pub use outgoing::{EndFrame, LanguageFrame, OutgoingFrame, PlayFrame, SendDigitsFrame, TextFrame};

/// Why a frame could not be parsed or built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FrameError {
    /// The text is not valid JSON.
    #[error("frame is not valid JSON: {0}")]
    Json(#[source] serde_json::Error),
    /// The JSON is valid but is not an object.
    #[error("frame is not a JSON object")]
    NotAnObject,
    /// The `type` field is present but is not a string.
    #[error("frame `type` is not a string")]
    TypeNotString,
    /// A known frame type has a known field of the wrong JSON type or a missing required field.
    #[error("invalid `{frame_type}` frame: {source}")]
    Invalid {
        /// The frame's `type`.
        frame_type: String,
        /// What serde reported.
        #[source]
        source: serde_json::Error,
    },
    /// `sendDigits` digits must be non-empty and only `0-9 w * #`.
    #[error("digits must be non-empty and only 0-9, w, * or #: {0:?}")]
    InvalidDigits(String),
    /// A `language` frame needs `ttsLanguage` or `transcriptionLanguage`.
    #[error("at least one of ttsLanguage or transcriptionLanguage is required")]
    NoLanguage,
    /// The handoff data could not be serialised to JSON.
    #[error("handoff data is not serialisable: {0}")]
    Handoff(#[source] serde_json::Error),
}
