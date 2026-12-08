//! Error types shared by every layer of the crate.

use std::time::Duration;

use http::HeaderMap;
use serde_json::Value;

/// Which timeout fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimeoutKind {
    /// Connecting (DNS, TCP, TLS).
    Connect,
    /// Waiting for the response headers.
    Headers,
    /// Gap between body chunks exceeded the idle timeout.
    Idle,
}

/// The `{"type": ..., "message": ...}` object of an Anthropic error.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiErrorBody {
    /// Error type, for example `overloaded_error`.
    pub r#type: String,
    /// Human readable message.
    pub message: String,
    /// The whole error JSON as received.
    pub raw: Value,
}

impl ApiErrorBody {
    /// The error type string (for example `overloaded_error`).
    pub fn kind(&self) -> &str {
        &self.r#type
    }
}

/// Every failure this crate can report.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum Error {
    /// Non-2xx HTTP response.
    #[error("HTTP {status}{}", .body.as_ref().map(|b| format!(": {}: {}", b.r#type, b.message)).unwrap_or_default())]
    Http {
        /// Status code.
        status: u16,
        /// Parsed error body, if it was JSON in the expected shape.
        body: Option<ApiErrorBody>,
        /// Raw body (truncated to 64 KiB).
        raw_body: String,
        /// Response headers.
        headers: HeaderMap,
        /// Value of the `request-id` header.
        request_id: Option<String>,
        /// Parsed `retry-after(-ms)` header.
        retry_after: Option<Duration>,
        /// Whether the retry rules classify this response as retryable.
        retryable: bool,
    },
    /// In-stream `error` event.
    #[error("API error {}: {}", .error.r#type, .error.message)]
    Api {
        /// Parsed error.
        error: ApiErrorBody,
        /// Raw frame data.
        raw: String,
    },
    /// A frame (or buffered tool input) was not valid JSON.
    #[error("decode error: {source}")]
    Decode {
        /// JSON error.
        source: serde_json::Error,
        /// The text that failed to parse.
        raw_frame: String,
    },
    /// Connection level failure.
    #[error("transport error: {source}")]
    Transport {
        /// Underlying reqwest error.
        source: reqwest::Error,
        /// Whether this happened before the first byte and may be retried.
        retryable: bool,
    },
    /// A timeout fired.
    #[error("timeout: {0:?}")]
    Timeout(TimeoutKind),
    /// The stream ended without `message_stop`.
    #[error("stream ended without message_stop")]
    StreamEnded,
    /// A line or frame exceeded the size guard.
    #[error("SSE frame too large")]
    FrameTooLarge,
    /// The caller cancelled.
    #[error("cancelled")]
    Cancelled,
    /// Event order violation seen by the accumulator (this crate only).
    #[error("protocol error: {0}")]
    Protocol(String),
    /// Invalid configuration.
    #[error("configuration error: {0}")]
    Config(String),
}

impl Error {
    /// Whether a fresh attempt of the same request may succeed. Idle timeouts
    /// are reported `false` here; the stream layer decides when one happened
    /// before the first body byte.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Http { retryable, .. } | Error::Transport { retryable, .. } => *retryable,
            Error::Timeout(kind) => matches!(kind, TimeoutKind::Connect | TimeoutKind::Headers),
            _ => false,
        }
    }
}
