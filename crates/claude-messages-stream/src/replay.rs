//! Feature `replay`: run recorded `.sse` bytes through the real parser,
//! event decoder and accumulator, with no network.
//!
//! ```
//! # futures_util::FutureExt::now_or_never(async {
//! use claude_messages_stream::MessageStream;
//! use futures_util::StreamExt;
//!
//! let sse = b"event: message_start\n\
//! data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"role\":\"assistant\",\"model\":\"x\",\"content\":[],\"usage\":{\"output_tokens\":1}}}\n\n\
//! event: message_stop\n\
//! data: {\"type\":\"message_stop\"}\n\n";
//! let mut stream = MessageStream::from_sse_bytes(futures_util::stream::iter([bytes::Bytes::from_static(sse)]));
//! while let Some(event) = stream.next().await {
//!     event.unwrap();
//! }
//! assert_eq!(stream.final_message().unwrap().id, "m");
//! # });
//! ```

use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt;
use http::HeaderMap;

use crate::error::Error;
use crate::event::{StreamEvent, parse_frame};
use crate::sse::{DEFAULT_MAX_FRAME_SIZE, SseParser};
use crate::stream::MessageStream;

impl MessageStream {
    /// A stream over recorded SSE bytes (no HTTP, no idle timeout, empty
    /// response headers).
    pub fn from_sse_bytes<S>(chunks: S) -> MessageStream
    where
        S: Stream<Item = Bytes> + Send + 'static,
    {
        MessageStream::from_parts(
            Box::pin(chunks.map(Ok)),
            HeaderMap::new(),
            None,
            DEFAULT_MAX_FRAME_SIZE,
            None,
            false,
        )
    }
}

/// Decode a whole recorded `.sse` byte string into events (no accumulation).
pub fn decode_sse_bytes(bytes: &[u8]) -> Result<Vec<StreamEvent>, Error> {
    let mut parser = SseParser::new();
    let mut frames = parser.push(bytes)?;
    frames.extend(parser.finish()?);
    let mut events = Vec::new();
    for frame in &frames {
        if let Some(event) = parse_frame(frame)? {
            events.push(event);
        }
    }
    Ok(events)
}
