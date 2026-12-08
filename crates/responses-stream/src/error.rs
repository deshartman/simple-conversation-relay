//! Error type.

use std::time::Duration;

use reqwest::header::HeaderMap;

use crate::event::ApiErrorBody;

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

/// Which timeout fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimeoutKind {
    /// Establishing the connection took longer than `connect_timeout`.
    Connect,
    /// Waiting for response headers took longer than `response_headers_timeout`.
    Headers,
    /// No body chunk arrived within `idle_timeout`.
    Idle,
}

/// Errors returned by this crate.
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
    /// Connection, DNS, TLS or read failure. `retryable` reflects whether retrying the
    /// same request is plausible (true only before the first body byte).
    #[error("transport error: {source}")]
    Transport {
        /// The underlying error.
        source: Box<dyn std::error::Error + Send + Sync>,
        /// Whether retrying is plausible.
        retryable: bool,
    },
    /// A non-2xx HTTP response.
    #[error("HTTP {status}{}", .body.as_ref().map(|b| format!(": {b}")).unwrap_or_default())]
    Http {
        /// Status code.
        status: u16,
        /// Parsed error body, when the response was a JSON error object.
        body: Option<Box<ApiErrorBody>>,
        /// The body text (at most 64 KiB, lossy UTF-8).
        raw_body: String,
        /// Response headers.
        headers: Box<HeaderMap>,
        /// `x-request-id`, when present.
        request_id: Option<String>,
        /// A usable server-requested retry delay, when present.
        retry_after: Option<Duration>,
        /// Whether retrying is plausible (`x-should-retry`, then status).
        retryable: bool,
    },
    /// A timeout fired.
    #[error("timeout: {0:?}")]
    Timeout(TimeoutKind),
    /// An in-stream `error` or `response.failed` event. Yielded after the event itself.
    #[error("API error: {error}")]
    Api {
        /// The parsed error.
        error: Box<ApiErrorBody>,
        /// The raw frame text.
        raw: String,
    },
    /// The stream ended without a terminal event.
    #[error("stream ended without a terminal event")]
    StreamEnded,
    /// The operation was cancelled. Reserved for callers that wrap this crate's futures
    /// (for example to report a cancelled turn); this crate itself never returns it,
    /// because cancelling is dropping and nobody is left to receive an error.
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    /// Whether retrying the same request is plausible. `Timeout(Idle)` is false: idle
    /// timeouts before the first body byte are retried internally, after it never.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Transport { retryable, .. } | Error::Http { retryable, .. } => *retryable,
            Error::Timeout(kind) => matches!(kind, TimeoutKind::Connect | TimeoutKind::Headers),
            _ => false,
        }
    }

    /// The HTTP status for [`Error::Http`].
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// The raw frame text for decode errors.
    pub fn raw_frame(&self) -> Option<&str> {
        match self {
            Error::Decode { raw_frame, .. } => Some(raw_frame),
            Error::Api { raw, .. } => Some(raw),
            _ => None,
        }
    }
}
