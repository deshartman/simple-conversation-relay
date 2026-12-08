//! Errors from the REST client.

use serde_json::Value;

/// The reply Twilio sent for a non-2xx status.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ApiError {
    /// The HTTP status of the response (taken from HTTP, never from the body).
    pub http_status: u16,
    /// Twilio's error code (for example `21211`), when the body has one.
    pub code: Option<u32>,
    /// Twilio's message, or `[HTTP {status}] Failed to execute request` when the body has none.
    pub message: String,
    /// The `more_info` link, when present.
    pub more_info: Option<String>,
    /// The `details` object, when present.
    pub details: Option<Value>,
    /// The response body as received (never the request).
    pub body: String,
}

impl ApiError {
    pub(crate) fn from_response(http_status: u16, body: String) -> Self {
        let parsed: Option<Value> = serde_json::from_str(&body).ok();
        let field = |name: &str| parsed.as_ref().and_then(|v| v.get(name));
        let message = field("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("[HTTP {http_status}] Failed to execute request"));
        ApiError {
            http_status,
            code: field("code")
                .and_then(Value::as_u64)
                .and_then(|c| u32::try_from(c).ok()),
            message,
            more_info: field("more_info")
                .and_then(Value::as_str)
                .map(str::to_owned),
            details: field("details").filter(|d| !d.is_null()).cloned(),
            body,
        }
    }

    /// True for HTTP 429.
    pub fn is_rate_limited(&self) -> bool {
        self.http_status == 429
    }

    /// True when a retry policy that retries rate limits would retry this error (HTTP 429).
    pub fn is_retryable(&self) -> bool {
        self.is_rate_limited()
    }
}

/// Everything that can go wrong in a REST call. Messages never contain credentials or the
/// request body.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Twilio answered with a non-2xx status.
    #[error("twilio api error (HTTP {}{}): {}", .0.http_status, code_suffix(.0), .0.message)]
    Api(Box<ApiError>),
    /// The request could not be sent or the response not read.
    #[error("http error: {0}")]
    Http(#[source] reqwest::Error),
    /// The request exceeded the configured timeout.
    #[error("request timed out")]
    Timeout,
    /// A 2xx response whose body could not be decoded.
    #[error("could not decode response body: {source} (body starts: {body_prefix:?})")]
    Decode {
        /// The JSON error.
        #[source]
        source: serde_json::Error,
        /// The first bytes of the body, bounded.
        body_prefix: String,
    },
    /// Invalid client configuration.
    #[error("invalid configuration: {0}")]
    Config(String),
}

fn code_suffix(e: &ApiError) -> String {
    e.code.map(|c| format!(", code {c}")).unwrap_or_default()
}

impl Error {
    /// The API error, when this is one.
    pub fn as_api(&self) -> Option<&ApiError> {
        match self {
            Error::Api(a) => Some(a.as_ref()),
            _ => None,
        }
    }

    /// True when Twilio answered 429.
    pub fn is_rate_limited(&self) -> bool {
        self.as_api().is_some_and(|a| a.is_rate_limited())
    }

    /// True when a retry policy that retries rate limits would retry this error.
    pub fn is_retryable(&self) -> bool {
        self.as_api().is_some_and(|a| a.is_retryable())
    }
}

pub(crate) fn body_prefix(body: &str) -> String {
    const MAX: usize = 200;
    let mut end = body.len().min(MAX);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body[..end].to_owned()
}
