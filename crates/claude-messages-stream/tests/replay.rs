#![cfg(feature = "replay")]

mod common;

use bytes::Bytes;
use claude_messages_stream::replay::decode_sse_bytes;
use claude_messages_stream::{Error, MessageStream, StreamEvent};
use common::{expected, fixture, run};
use futures_util::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::Value;

const FIXTURES: &[&str] = &[
    "text_basic",
    "text_multi_blocks",
    "citations",
    "tool_use_interleaved",
    "server_tool_use",
    "thinking",
    "signature_replace",
    "redacted_thinking",
    "unknown_block",
    "usage_rules",
];

#[tokio::test]
async fn replayed_streams_match_the_expected_messages_for_any_chunking() {
    for name in FIXTURES {
        for piece in [1, 3, 64, usize::MAX] {
            let bytes = fixture(&format!("{name}.sse"));
            let chunks: Vec<Bytes> = bytes.chunks(piece).map(Bytes::copy_from_slice).collect();
            let msg = MessageStream::from_sse_bytes(futures_util::stream::iter(chunks))
                .collect_final()
                .await
                .unwrap();
            let want = expected(name);
            assert_eq!(Value::Array(msg.content.clone()), want["content"], "{name}");
            assert_eq!(msg, run(name).finish().unwrap(), "{name} {piece}");
        }
    }
}

#[tokio::test]
async fn replay_reports_truncation_and_in_stream_errors() {
    let mut s = MessageStream::from_sse_bytes(futures_util::stream::iter([Bytes::from(fixture(
        "truncated.sse",
    ))]));
    let mut last = None;
    while let Some(i) = s.next().await {
        last = Some(i);
    }
    assert!(matches!(last, Some(Err(Error::StreamEnded))));
    assert!(s.response_headers().is_empty());
    assert!(s.request_id().is_none());

    let s = MessageStream::from_sse_bytes(futures_util::stream::iter([Bytes::from(fixture(
        "error_mid_stream.sse",
    ))]));
    assert!(matches!(s.collect_final().await, Err(Error::Api { .. })));
}

#[test]
fn decode_sse_bytes_returns_events_without_accumulating() {
    let events = decode_sse_bytes(&fixture("text_basic.sse")).unwrap();
    assert!(matches!(
        events.first(),
        Some(StreamEvent::MessageStart { .. })
    ));
    assert!(matches!(
        events.last(),
        Some(StreamEvent::MessageStop { .. })
    ));
    assert!(events.iter().any(|e| matches!(e, StreamEvent::Ping { .. })));
}
