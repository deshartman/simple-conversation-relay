//! Parity hooks: observe the exact outgoing request and the exact incoming
//! SSE frames, for golden-fixture comparisons.

use std::sync::Arc;

use bytes::Bytes;
use http::HeaderMap;

pub use crate::sse::RawFrame;

/// What is about to be sent (called once per attempt, retries included).
#[derive(Debug, Clone)]
pub struct RequestInfo {
    /// HTTP method (`POST`).
    pub method: String,
    /// Full URL.
    pub url: String,
    /// Headers as sent. `x-api-key` and `authorization` read `[redacted]`
    /// unless the client was built with `redact_secrets(false)`.
    pub headers: HeaderMap,
    /// The exact JSON body bytes.
    pub body: Bytes,
}

/// Callback for [`RequestInfo`].
pub type RequestHook = Arc<dyn Fn(&RequestInfo) + Send + Sync>;
/// Callback for every [`RawFrame`], called before the frame is parsed.
pub type RawFrameHook = Arc<dyn Fn(&RawFrame) + Send + Sync>;
