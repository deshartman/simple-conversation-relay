//! Shared helpers: push recorded `.sse` fixtures through the real parser,
//! event decoder and accumulator.
#![allow(dead_code, clippy::result_large_err)]

use claude_messages_stream::{Accumulator, Error, Message, SseParser, StreamEvent, parse_frame};
use serde_json::Value;

pub fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

pub fn expected(name: &str) -> Value {
    serde_json::from_slice(&fixture(&format!("{name}.json"))).unwrap()
}

pub struct Run {
    pub events: Vec<StreamEvent>,
    pub acc: Accumulator,
    /// First error hit while applying events (e.g. Protocol, Decode).
    pub apply_error: Option<Error>,
}

impl Run {
    pub fn finish(&self) -> Result<Message, Error> {
        self.acc.finish()
    }
}

/// Decode `bytes` in chunks of `chunk` bytes and apply every event.
pub fn run_bytes(bytes: &[u8], chunk: usize) -> Run {
    let mut parser = SseParser::new();
    let mut frames = Vec::new();
    for c in bytes.chunks(chunk) {
        frames.extend(parser.push(c).unwrap());
    }
    frames.extend(parser.finish().unwrap());
    let mut events = Vec::new();
    let mut acc = Accumulator::new();
    let mut apply_error = None;
    for frame in &frames {
        let Some(event) = parse_frame(frame).unwrap() else {
            continue;
        };
        if apply_error.is_none()
            && let Err(e) = acc.apply(&event)
        {
            apply_error = Some(e);
        }
        events.push(event);
    }
    Run {
        events,
        acc,
        apply_error,
    }
}

pub fn run(name: &str) -> Run {
    run_bytes(&fixture(&format!("{name}.sse")), usize::MAX)
}

pub mod mock;

/// A scripted 200 response that streams the fixture and ends properly.
pub fn ok_script(name: &str) -> Vec<mock::Act> {
    vec![
        mock::head200(),
        mock::chunk(fixture(&format!("{name}.sse"))),
        mock::Act::End,
    ]
}
