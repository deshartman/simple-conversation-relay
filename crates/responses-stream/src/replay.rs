//! Offline decoding helpers for parity tests: raw SSE bytes in, events out, no HTTP.

use crate::error::{DecodeSource, Error};
use crate::event::{Decoded, Event, decode_frame};
use crate::sse::{SseDecoder, SseError};

/// Decode a complete SSE byte stream. Decode errors are returned in place and do not
/// stop decoding; `data: [DONE]` ends the output. Terminal-event rules that need the
/// live stream (`Error::Api`, `Error::StreamEnded`) are not applied here.
pub fn decode_sse_bytes(bytes: &[u8]) -> Vec<Result<Event, Error>> {
    let mut decoder = SseDecoder::new();
    let mut frames = Vec::new();
    decoder.push(bytes, &mut frames);
    decoder.finish(&mut frames);
    let mut out = Vec::new();
    for frame in frames {
        match frame {
            Ok(frame) => match decode_frame(frame) {
                Ok(Decoded::Event(e)) => out.push(Ok(*e)),
                Ok(Decoded::Done) => break,
                Ok(Decoded::Skip) => {}
                Err(e) => out.push(Err(e)),
            },
            Err(SseError::InvalidUtf8 { lossy }) => out.push(Err(Error::Decode {
                raw_frame: lossy,
                source: DecodeSource::Utf8,
            })),
            Err(SseError::FrameTooLarge) => out.push(Err(Error::FrameTooLarge)),
        }
    }
    out
}
