//! Section 7.2 tests: events and the accumulator, driven by `.sse` fixtures.

mod common;

use claude_messages_stream::{
    Accumulator, Delta, Error, Message, RawFrame, StreamEvent, parse_frame,
};
use common::{expected, fixture, run, run_bytes};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

/// Final message equals the expected JSON, for every chunking of the input.
fn assert_fixture(name: &str) -> Message {
    let want = expected(name);
    let bytes = fixture(&format!("{name}.sse"));
    for chunk in [usize::MAX, 1, 3, 7, 64] {
        let r = run_bytes(&bytes, chunk);
        assert!(r.apply_error.is_none(), "{name}: {:?}", r.apply_error);
        assert_eq!(r.acc.snapshot().unwrap(), &want, "{name} chunk {chunk}");
        r.finish().unwrap();
    }
    run(name).finish().unwrap()
}

#[test]
fn text_basic() {
    let m = assert_fixture("text_basic");
    assert_eq!(m.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        m.content,
        vec![json!({"type":"text","text":"Hello, world! caf\u{e9} \u{20ac} \u{1f600}"})]
    );
    // ping is yielded as an event and ignored by the accumulator
    let r = run("text_basic");
    assert!(
        r.events
            .iter()
            .any(|e| matches!(e, StreamEvent::Ping { .. }))
    );
}

#[test]
fn multiple_text_blocks() {
    let m = assert_fixture("text_multi_blocks");
    assert_eq!(m.content.len(), 2);
}

#[test]
fn citations_delta_is_appended() {
    let m = assert_fixture("citations");
    assert_eq!(m.content[0]["citations"].as_array().unwrap().len(), 2);
}

#[test]
fn input_json_fragments_two_tools_interleaved_and_empty_input() {
    let m = assert_fixture("tool_use_interleaved");
    assert_eq!(m.content[1]["input"]["location"], "Sydney, AU");
    assert_eq!(m.content[2]["input"]["opts"]["tags"], json!(["a", "b"]));
    assert_eq!(m.content[3]["input"], json!({}), "tool with no deltas");
    assert_eq!(
        m.content[4]["input"],
        json!({}),
        "tool with an empty partial_json"
    );
    assert_eq!(m.stop_reason.as_deref(), Some("tool_use"));
}

#[test]
fn tool_input_is_only_parsed_at_stop() {
    let r = run("tool_use_interleaved");
    // Replay until just after the first fragment of tool A; its input is still `{}`.
    let mut acc = Accumulator::new();
    for ev in &r.events {
        acc.apply(ev).unwrap();
        if matches!(
            ev,
            StreamEvent::ContentBlockDelta {
                index: 1,
                delta: Delta::InputJson(_),
                ..
            }
        ) {
            break;
        }
    }
    assert_eq!(acc.snapshot().unwrap()["content"][1]["input"], json!({}));
}

#[test]
fn server_tool_use_block() {
    let m = assert_fixture("server_tool_use");
    assert_eq!(m.content[0]["input"], json!({"query": "rust sse parser"}));
    assert_eq!(
        m.usage["server_tool_use"],
        json!({"web_search_requests": 1})
    );
}

#[test]
fn thinking_and_signature() {
    let m = assert_fixture("thinking");
    assert_eq!(m.content[0]["signature"], "EqQBCkYI-FAKE-SIG==");
    assert_eq!(m.content[0]["thinking"], "Let me think \u{2028} carefully.");
}

#[test]
fn signature_second_delta_replaces_first() {
    let m = assert_fixture("signature_replace");
    assert_eq!(
        m.content[0]["signature"], "BBBB-SECOND",
        "replaced, never appended"
    );
}

#[test]
fn redacted_thinking_is_preserved() {
    let m = assert_fixture("redacted_thinking");
    assert_eq!(m.content[0]["data"], "EmwKAhgB-FAKE-REDACTED==");
}

#[test]
fn unknown_block_delta_and_event_are_preserved_and_ignored() {
    let m = assert_fixture("unknown_block");
    assert_eq!(
        m.content[0],
        json!({"type": "future_block", "x": 1, "nested": {"k": [1, 2, 3]}})
    );
    let r = run("unknown_block");
    let unknown_events: Vec<_> = r
        .events
        .iter()
        .filter(|e| matches!(e, StreamEvent::Unknown(_)))
        .collect();
    assert_eq!(unknown_events.len(), 1);
    assert_eq!(
        unknown_events[0].raw(),
        &json!({"type": "future_event", "z": 3})
    );
    assert!(r.events.iter().any(|e| matches!(
        e,
        StreamEvent::ContentBlockDelta { delta: Delta::Unknown(v), .. } if v["type"] == "future_delta"
    )));
}

#[test]
fn message_delta_usage_and_stop_rules() {
    let m = assert_fixture("usage_rules");
    assert_eq!(m.usage["output_tokens"], 42, "always overwritten");
    assert_eq!(m.usage["input_tokens"], 30, "overwritten when present");
    assert_eq!(m.usage["cache_creation_input_tokens"], 5, "absent: kept");
    assert_eq!(m.usage["cache_read_input_tokens"], 7, "null: kept");
    assert_eq!(
        m.usage["server_tool_use"],
        json!({"web_search_requests": 0})
    );
    assert_eq!(m.usage["service_tier"], "standard");
    assert_eq!(
        m.usage["output_tokens_details"],
        json!({"thinking_tokens": 10})
    );
    assert_eq!(
        m.usage["future_counter"], 9,
        "unknown usage keys follow overwrite-if-present"
    );
    assert_eq!(m.stop_reason.as_deref(), Some("refusal"));
    assert_eq!(m.stop_sequence, None);
    assert_eq!(
        m.stop_details.as_ref().unwrap()["category"],
        "fake_category"
    );
    assert_eq!(m.extra["container"]["id"], "container_fake");
}

fn ev(v: Value) -> StreamEvent {
    StreamEvent::from_value(v, None)
}

#[test]
fn message_delta_assigns_stop_fields_unconditionally() {
    // SDK `snapshot.stop_reason = event.delta.stop_reason`: absent in the event
    // means absent in the snapshot.
    let mut acc = Accumulator::new();
    acc.apply(&ev(json!({"type":"message_start","message":{"id":"m","role":"assistant","model":"x","content":[],
        "stop_reason":null,"stop_sequence":"old","stop_details":{"a":1},"usage":{"input_tokens":3,"output_tokens":1}}}))).unwrap();
    acc.apply(&ev(json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":9}}))).unwrap();
    let s = acc.snapshot().unwrap();
    assert_eq!(s["stop_reason"], "max_tokens");
    assert!(s.get("stop_sequence").is_none());
    assert!(s.get("stop_details").is_none());
    assert_eq!(s["usage"], json!({"input_tokens": 3, "output_tokens": 9}));
    // output_tokens missing from the event is removed too (SDK assigns undefined)
    acc.apply(&ev(json!({"type":"message_delta","delta":{},"usage":{}})))
        .unwrap();
    assert!(
        acc.snapshot().unwrap()["usage"]
            .get("output_tokens")
            .is_none()
    );
}

#[test]
fn events_before_message_start_are_ignored() {
    let mut acc = Accumulator::new();
    acc.apply(&ev(
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
    ))
    .unwrap();
    acc.apply(&ev(json!({"type":"message_stop"}))).unwrap();
    assert!(acc.snapshot().is_none());
    assert!(matches!(acc.finish(), Err(Error::StreamEnded)));
}

#[test]
fn duplicate_message_start_is_a_protocol_error() {
    let r = run("duplicate_message_start");
    assert!(
        matches!(r.apply_error, Some(Error::Protocol(_))),
        "{:?}",
        r.apply_error
    );
}

#[test]
fn error_event_mid_stream() {
    let r = run("error_mid_stream");
    assert!(r.apply_error.is_none());
    match r.events.last().unwrap() {
        StreamEvent::Error { error, raw } => {
            assert_eq!(error.kind(), "overloaded_error");
            assert_eq!(error.message, "Overloaded");
            assert_eq!(raw["type"], "error");
        }
        other => panic!("expected Error event, got {other:?}"),
    }
    // the partial message stays inspectable
    assert_eq!(r.acc.snapshot().unwrap()["content"][0]["text"], "Partial ");
    match r.finish() {
        Err(Error::Api { error, .. }) => assert_eq!(error.r#type, "overloaded_error"),
        other => panic!("expected Api error, got {other:?}"),
    }
}

#[test]
fn stream_ending_without_message_stop() {
    let r = run("truncated");
    assert_eq!(r.acc.snapshot().unwrap()["content"][0]["text"], "Cut off");
    assert!(matches!(r.finish(), Err(Error::StreamEnded)));
}

#[test]
fn invalid_tool_json_is_a_decode_error_with_the_raw_buffer() {
    let r = run("invalid_tool_json");
    match r.apply_error {
        Some(Error::Decode { raw_frame, .. }) => assert_eq!(raw_frame, "{\"a\": "),
        other => panic!("expected Decode, got {other:?}"),
    }
}

fn frame(event: Option<&str>, data: &str) -> RawFrame {
    RawFrame {
        event: event.map(str::to_owned),
        data: data.to_owned(),
        raw: Default::default(),
    }
}

#[test]
fn parse_frame_rules() {
    // empty data is skipped
    assert!(parse_frame(&frame(Some("ping"), "")).unwrap().is_none());
    // data.type is authoritative over the event name
    let e = parse_frame(&frame(
        Some("content_block_stop"),
        r#"{"type":"message_stop"}"#,
    ))
    .unwrap()
    .unwrap();
    assert!(matches!(e, StreamEvent::MessageStop { .. }));
    // no event name: data.type is used
    let e = parse_frame(&frame(None, r#"{"type":"content_block_stop","index":2}"#))
        .unwrap()
        .unwrap();
    assert!(matches!(e, StreamEvent::ContentBlockStop { index: 2, .. }));
    // unknown type and unusable shape both become Unknown, never an error
    let e = parse_frame(&frame(Some("zzz"), r#"{"type":"zzz"}"#))
        .unwrap()
        .unwrap();
    assert!(matches!(e, StreamEvent::Unknown(_)));
    let e = parse_frame(&frame(
        Some("content_block_delta"),
        r#"{"type":"content_block_delta"}"#,
    ))
    .unwrap()
    .unwrap();
    assert!(matches!(e, StreamEvent::Unknown(_)));
    // non-JSON data is a decode error, except for ping
    assert!(matches!(
        parse_frame(&frame(Some("message_start"), "{nope")),
        Err(Error::Decode { .. })
    ));
    let e = parse_frame(&frame(Some("ping"), "pong")).unwrap().unwrap();
    assert!(matches!(e, StreamEvent::Ping { .. }));
    // the raw JSON is kept on every event
    let e = parse_frame(&frame(
        Some("message_stop"),
        r#"{"type":"message_stop","extra":1}"#,
    ))
    .unwrap()
    .unwrap();
    assert_eq!(e.raw()["extra"], 1);
}

#[test]
fn delta_kinds() {
    let d = |v: Value| Delta::from_value(&v);
    assert_eq!(
        d(json!({"type":"text_delta","text":"a"})),
        Delta::Text("a".into())
    );
    assert_eq!(
        d(json!({"type":"input_json_delta","partial_json":"{"})),
        Delta::InputJson("{".into())
    );
    assert_eq!(
        d(json!({"type":"thinking_delta","thinking":"t"})),
        Delta::Thinking("t".into())
    );
    assert_eq!(
        d(json!({"type":"signature_delta","signature":"s"})),
        Delta::Signature("s".into())
    );
    assert_eq!(
        d(json!({"type":"citations_delta","citation":{"k":1}})),
        Delta::Citation(json!({"k":1}))
    );
    assert!(matches!(d(json!({"type":"text_delta"})), Delta::Unknown(_)));
    assert!(matches!(d(json!({"type":"new_delta"})), Delta::Unknown(_)));
}
