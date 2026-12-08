//! Offline decoding helpers for parity tests: raw SSE bytes in, events out, no HTTP.

use crate::error::Error;
use crate::event::Event;
use crate::pipeline::EventPipeline;

/// Decode a complete SSE byte stream with the same rules as the live stream: decode
/// errors are returned in place and do not stop decoding; an `error` or
/// `response.failed` event is followed by `Err(Error::Api)` and ends the output;
/// `data: [DONE]` ends the output; running out of input before a terminal event
/// yields `Err(Error::StreamEnded)`.
pub fn decode_sse_bytes(bytes: &[u8]) -> Vec<Result<Event, Error>> {
    let mut pipeline = EventPipeline::new(None);
    pipeline.push(bytes);
    pipeline.finish_eof();
    std::iter::from_fn(|| pipeline.next_item()).collect()
}
