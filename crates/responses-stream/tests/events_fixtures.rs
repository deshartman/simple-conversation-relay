use responses_stream::replay;
use responses_stream::{Error, Event, EventKind, FunctionCallAccumulator, OutputItem};
use serde_json::{Value, json};

const OPENAI_TEXT: &str = include_str!("fixtures/openai_text.sse");
const OPENAI_TOOLCALL: &str = include_str!("fixtures/openai_toolcall.sse");
const LITELLM: &str = include_str!("fixtures/litellm_missing_fields.sse");
const UNKNOWN: &str = include_str!("fixtures/unknown_events.sse");
const FAILED: &str = include_str!("fixtures/failed.sse");
const CRLF: &str = include_str!("fixtures/crlf.sse");

/// These tests exercise frame decoding. `decode_sse_bytes` also applies the terminal
/// rules (`Error::Api` after a failure event, `Error::StreamEnded` at EOF without a
/// terminal event), which `tests/terminal_rules.rs` covers; they are dropped here.
fn decode_sse_bytes(bytes: &[u8]) -> Vec<Result<Event, Error>> {
    replay::decode_sse_bytes(bytes)
        .into_iter()
        .filter(|r| !matches!(r, Err(Error::Api { .. } | Error::StreamEnded)))
        .collect()
}

fn events(text: &str) -> Vec<Event> {
    decode_sse_bytes(text.as_bytes())
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("unexpected error {e:?}")))
        .collect()
}

fn text_of(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|e| match e.kind() {
            EventKind::OutputTextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn openai_text_stream() {
    let ev = events(OPENAI_TEXT);
    assert_eq!(ev.len(), 12);
    assert_eq!(text_of(&ev), "Hello, world! \u{e9}\u{1F600}");
    let EventKind::OutputTextDelta {
        item_id,
        output_index,
        content_index,
        sequence_number,
        ..
    } = ev[4].kind()
    else {
        panic!("expected delta, got {:?}", ev[4].kind());
    };
    assert_eq!(item_id.as_deref(), Some("msg_fake001"));
    assert_eq!(
        (*output_index, *content_index, *sequence_number),
        (Some(0), Some(0), Some(4))
    );
    assert_eq!(ev[4].sse_event(), Some("response.output_text.delta"));
    assert!(matches!(
        ev[2].kind(),
        EventKind::OutputItemAdded { item: OutputItem::Message { id }, .. } if id.as_deref() == Some("msg_fake001")
    ));
    let EventKind::Completed { response } = ev.last().unwrap().kind() else {
        panic!("last should be completed");
    };
    assert_eq!(response.status.as_deref(), Some("completed"));
    let u = response.usage.as_ref().unwrap();
    assert_eq!(
        (
            u.input_tokens,
            u.output_tokens,
            u.total_tokens,
            u.cached_tokens,
            u.reasoning_tokens
        ),
        (Some(12), Some(5), Some(17), Some(0), Some(0))
    );
}

#[test]
fn raw_and_raw_frame_round_trip() {
    let expected: Vec<&str> = OPENAI_TEXT
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .collect();
    let ev = events(OPENAI_TEXT);
    assert_eq!(ev.len(), expected.len());
    for (e, text) in ev.iter().zip(expected) {
        assert_eq!(e.raw_frame(), text);
        assert_eq!(e.raw(), &serde_json::from_str::<Value>(text).unwrap());
    }
}

#[test]
fn litellm_missing_fields_decode_cleanly() {
    let ev = events(LITELLM);
    assert_eq!(ev.len(), 9, "[DONE] is not an event");
    assert_eq!(text_of(&ev), "OK then");
    for e in &ev {
        if let EventKind::OutputTextDelta {
            sequence_number, ..
        } = e.kind()
        {
            assert_eq!(*sequence_number, None);
        }
        assert_eq!(e.sse_event(), None, "no event: lines in this stream");
    }
    // Second delta has no item_id / output_index / content_index at all.
    assert!(matches!(
        ev[3].kind(),
        EventKind::OutputTextDelta {
            item_id: None,
            output_index: None,
            content_index: None,
            ..
        }
    ));
    let EventKind::Completed { response } = ev.last().unwrap().kind() else {
        panic!()
    };
    let u = response.usage.as_ref().unwrap();
    assert_eq!(
        (u.input_tokens, u.cached_tokens, u.reasoning_tokens),
        (Some(3), None, None)
    );
}

#[test]
fn litellm_tool_call_keyed_by_output_index() {
    let mut acc = FunctionCallAccumulator::new();
    for e in &events(LITELLM) {
        acc.push(e);
    }
    let calls = acc.take_completed();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call_id, "call_fake_c");
    assert_eq!(calls[0].name, "lookup");
    assert_eq!(calls[0].arguments, r#"{"q":1}"#);
    assert_eq!(calls[0].arguments_json().unwrap(), json!({"q": 1}));
    assert!(acc.pending().is_empty());
}

#[test]
fn completed_flushes_calls_whose_done_event_is_missing() {
    let sse = "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"f\",\"arguments\":\"\"}}\n\n\
               data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"delta\":\"{}\"}\n\n";
    let mut acc = FunctionCallAccumulator::new();
    for e in &events(sse) {
        acc.push(e);
    }
    assert_eq!(acc.pending().len(), 1);
    assert!(acc.take_completed().is_empty());
    for e in &events("data: {\"type\":\"response.completed\",\"response\":{}}\n\n") {
        acc.push(e);
    }
    let calls = acc.take_completed();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments, "{}");
}

#[test]
fn parallel_tool_calls_interleaved() {
    let ev = events(OPENAI_TOOLCALL);
    let mut acc = FunctionCallAccumulator::new();
    for e in &ev[..8] {
        acc.push(e);
    }
    // After the five deltas: both calls pending with partial arguments.
    let pending = acc.pending();
    assert_eq!(pending.len(), 2);
    assert_eq!(
        (pending[0].call_id.as_str(), pending[0].arguments.as_str()),
        ("call_fake_a", "{\"city\":\"Paris\"}")
    );
    assert_eq!(
        (pending[1].call_id.as_str(), pending[1].arguments.as_str()),
        ("call_fake_b", "{\"tz\":\"UTC\"}")
    );
    for e in &ev[8..] {
        acc.push(e);
    }
    let calls = acc.take_completed();
    let got: Vec<_> = calls
        .iter()
        .map(|c| (c.call_id.as_str(), c.name.as_str(), c.arguments.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("call_fake_b", "get_time", r#"{"tz":"UTC"}"#),
            ("call_fake_a", "get_weather", r#"{"city":"Paris"}"#),
        ],
        "completion order is done-event order"
    );
    assert!(acc.take_completed().is_empty());
    assert!(acc.pending().is_empty());
}

#[test]
fn partial_arguments_before_done() {
    let ev = events(OPENAI_TOOLCALL);
    let mut acc = FunctionCallAccumulator::new();
    for e in &ev[..5] {
        acc.push(e); // created, 2x added, 2 deltas
    }
    let p = acc.pending();
    assert_eq!(p[0].arguments, r#"{"city":"#);
    assert_eq!(p[1].arguments, r#"{"tz":"#);
}

#[test]
fn empty_arguments_parse_as_empty_object() {
    let call = responses_stream::FunctionCall {
        call_id: "c".into(),
        name: "n".into(),
        arguments: String::new(),
    };
    assert_eq!(call.arguments_json().unwrap(), json!({}));
}

#[test]
fn unknown_events_never_error_and_keep_raw() {
    let results = decode_sse_bytes(UNKNOWN.as_bytes());
    assert_eq!(results.len(), 5);
    assert!(results.iter().all(Result::is_ok));
    let ev: Vec<Event> = results.into_iter().map(Result::unwrap).collect();
    assert!(
        matches!(ev[1].kind(), EventKind::Unknown { event_type } if event_type == "response.reasoning_summary_text.delta")
    );
    assert!(
        matches!(ev[2].kind(), EventKind::Unknown { event_type } if event_type == "response.future_thing")
    );
    assert_eq!(ev[2].raw()["payload"]["a"], json!([1, 2, 3]));
    assert_eq!(ev[1].raw()["delta"], "thinking");
    // Unknown extra fields on a known event are ignored.
    assert_eq!(text_of(&ev), "hi");
}

#[test]
fn unknown_with_odd_shapes_never_errors() {
    let datas = [
        r#"{"type":"response.brand_new"}"#,
        r#"{}"#,
        r#"{"type":5}"#,
        r#"{"type":null,"delta":1}"#,
        r#"{"type":"response.in_progress","response":"not-an-object"}"#,
        r#"{"type":"response.created"}"#,
        r#"{"type":"response.incomplete","response":{"status":"incomplete"}}"#,
        r#"{"type":"response.output_item.done","item":{"type":"function_call"}}"#,
        r#"{"type":"response.content_part.added","part":null}"#,
    ];
    for d in datas {
        let sse = format!("data: {d}\n\n");
        let r = decode_sse_bytes(sse.as_bytes());
        assert_eq!(r.len(), 1, "{d}");
        let e = r
            .into_iter()
            .next()
            .unwrap()
            .unwrap_or_else(|e| panic!("{d}: {e:?}"));
        assert!(matches!(e.kind(), EventKind::Unknown { .. }), "{d}");
    }
}

#[test]
fn type_falls_back_to_sse_event_name() {
    let sse = "event: response.output_text.delta\ndata: {\"delta\":\"x\"}\n\n";
    let ev = events(sse);
    assert!(matches!(ev[0].kind(), EventKind::OutputTextDelta { delta, .. } if delta == "x"));
    let ev = events("event: response.shiny_new\ndata: {\"a\":1}\n\n");
    assert!(
        matches!(ev[0].kind(), EventKind::Unknown { event_type } if event_type == "response.shiny_new")
    );
}

#[test]
fn failed_and_error_events() {
    // The fixture holds a `response.failed` frame followed by an `error` frame. The
    // live pipeline ends after the first failure (see terminal_rules.rs), so decode
    // the last frame on its own to cover both event shapes.
    let (head, last) = FAILED.trim_end().rsplit_once("\n\n").unwrap();
    let mut ev = events(head);
    ev.extend(events(last));
    assert_eq!(ev.len(), 3);
    let EventKind::Failed { response, error } = ev[1].kind() else {
        panic!()
    };
    assert_eq!(response.status.as_deref(), Some("failed"));
    let err = error.as_ref().unwrap();
    assert_eq!(err.code.as_deref(), Some("server_error"));
    assert_eq!(
        err.message.as_deref(),
        Some("The model failed to generate a response.")
    );
    assert_eq!(
        ev[1].as_error().unwrap().code.as_deref(),
        Some("server_error")
    );
    let EventKind::Error {
        code,
        message,
        param,
    } = ev[2].kind()
    else {
        panic!()
    };
    assert_eq!(code.as_deref(), Some("rate_limit_exceeded"));
    assert_eq!(message, "Rate limit reached");
    assert_eq!(*param, None);
    assert_eq!(
        ev[2].as_error().unwrap().message.as_deref(),
        Some("Rate limit reached")
    );
    assert!(ev[0].as_error().is_none());
}

#[test]
fn nested_error_object_is_understood() {
    let ev = events(
        "data: {\"type\":\"error\",\"error\":{\"code\":\"x\",\"message\":\"boom\",\"type\":\"server_error\"}}\n\n",
    );
    let EventKind::Error { code, message, .. } = ev[0].kind() else {
        panic!()
    };
    assert_eq!((code.as_deref(), message.as_str()), (Some("x"), "boom"));
    assert_eq!(
        ev[0].as_error().unwrap().error_type.as_deref(),
        Some("server_error")
    );
}

#[test]
fn failed_without_error_object() {
    let ev = events(
        "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":null}}\n\n",
    );
    assert!(matches!(
        ev[0].kind(),
        EventKind::Failed { error: None, .. }
    ));
    assert!(ev[0].as_error().is_none());
}

#[test]
fn missing_essential_field_is_a_decode_error_and_stream_continues() {
    let bad_frames = [
        r#"{"type":"response.output_text.delta","item_id":"a"}"#,
        r#"{"type":"response.output_text.delta","delta":5}"#,
        r#"{"type":"response.function_call_arguments.delta","output_index":0}"#,
        r#"{"type":"response.function_call_arguments.done","output_index":0}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call","name":"f"}}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"c"}}"#,
        r#"{"type":"response.output_item.added"}"#,
        "not json at all",
        "[1,2]",
    ];
    for bad in bad_frames {
        let sse = format!(
            "data: {bad}\n\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}}\n\n"
        );
        let r = decode_sse_bytes(sse.as_bytes());
        assert_eq!(r.len(), 2, "{bad}");
        match &r[0] {
            Err(e @ Error::Decode { raw_frame, .. }) => {
                assert_eq!(raw_frame, bad);
                assert_eq!(e.raw_frame(), Some(bad));
            }
            other => panic!("{bad}: {other:?}"),
        }
        assert!(
            matches!(&r[1], Ok(e) if matches!(e.kind(), EventKind::OutputTextDelta { delta, .. } if delta == "ok"))
        );
    }
}

#[test]
fn done_sentinel_stops_decoding_and_empty_data_is_skipped() {
    let ev = events(
        "data:\n\ndata: {\"type\":\"response.created\"}\n\ndata: [DONE]\n\ndata: {\"type\":\"response.late\"}\n\n",
    );
    assert_eq!(ev.len(), 1);
}

#[test]
fn non_object_output_item_and_other_items() {
    let ev = events(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":2,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\"}}\n\n",
    );
    assert!(
        matches!(ev[0].kind(), EventKind::OutputItemAdded { output_index: Some(2), item: OutputItem::Other(v), .. } if v["id"] == "rs_1")
    );
}

#[test]
fn crlf_fixture_decodes() {
    let ev = events(CRLF);
    assert_eq!(text_of(&ev), "onetwothree");
}

#[test]
fn invalid_utf8_frame_is_decode_error() {
    let r = decode_sse_bytes(b"data: \xff\n\ndata: {\"type\":\"x\"}\n\n");
    assert!(matches!(&r[0], Err(Error::Decode { .. })));
    assert!(r[1].is_ok());
}

#[test]
fn accumulator_ignores_unmatched_events() {
    let mut acc = FunctionCallAccumulator::new();
    for e in &events(
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"zz\",\"delta\":\"x\"}\n\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"zz\",\"arguments\":\"{}\"}\n\n",
    ) {
        acc.push(e);
    }
    assert!(acc.take_completed().is_empty() && acc.pending().is_empty());
}
