//! Error type. Variants are added as the transport layers land.

/// Why a frame could not be decoded.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeSource {
    /// The frame data was not valid JSON.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The frame data was not valid UTF-8.
    #[error("invalid UTF-8")]
    Utf8,
    /// The JSON was valid but not an object.
    #[error("JSON value is not an object")]
    NotAnObject,
    /// A field this crate depends on for the event type is missing or has the wrong type.
    #[error("missing or invalid field `{0}`")]
    Field(&'static str),
}

/// Errors returned by this crate. `#[non_exhaustive]`: more variants arrive with the client.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Invalid configuration or request (including `extra` collisions).
    #[error("invalid configuration or request: {0}")]
    Config(String),
    /// A frame could not be decoded. The stream is not poisoned; callers may keep polling.
    #[error("failed to decode stream frame: {source}")]
    Decode {
        /// The frame's `data` text (lossy for invalid UTF-8).
        raw_frame: String,
        /// The cause.
        source: DecodeSource,
    },
    /// A frame exceeded the size limit and was discarded.
    #[error("stream frame exceeds the size limit")]
    FrameTooLarge,
}

impl Error {
    /// The raw frame text for decode errors.
    pub fn raw_frame(&self) -> Option<&str> {
        match self {
            Error::Decode { raw_frame, .. } => Some(raw_frame),
            _ => None,
        }
    }
}
