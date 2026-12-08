//! End-to-end against the scripted mock server: one connection gives live
//! deltas and the final message (P3), including the section 7.3 request-body
//! comparison.

mod common;

use claude_messages_stream::{Client, Delta, Error, MessagesRequest, StreamEvent};
use common::mock::{Act, MockServer, chunk, full, head200};
use common::{expected, fixture, run};
use futures_util::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn client(server: &MockServer) -> Client {
    Client::builder()
        .api_key("sk-ant-fake")
        .base_url(server.url())
        .max_retries(0)
        .build()
        .unwrap()
}

fn req() -> MessagesRequest {
    MessagesRequest::new(
        "claude-fake-model",
        100,
        vec![json!({"role":"user","content":"hi"})],
    )
}

fn script_for(name: &str, piece: usize) -> Vec<Act> {
    let mut script = vec![head200()];
    for c in fixture(&format!("{name}.sse")).chunks(piece) {
        script.push(chunk(c));
    }
    script.push(Act::End);
    script
}

#[tokio::test]
async fn one_connection_gives_live_deltas_and_final_message() {
    let server = MockServer::start(vec![script_for("text_basic", 7)]).await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    assert_eq!(stream.request_id(), Some("req_test"));
    let mut live = String::new();
    while let Some(ev) = stream.next().await {
        let ev = ev.unwrap();
        if let StreamEvent::ContentBlockDelta {
            delta: Delta::Text(t),
            ..
        } = &ev
        {
            live.push_str(t);
            // snapshot reflects the event that was just yielded
            assert_eq!(stream.snapshot().unwrap()["content"][0]["text"], live);
        }
    }
    assert_eq!(live, "Hello, world! café € 😀");
    let msg = stream.final_message().unwrap();
    assert_eq!(msg.content[0]["text"], live);
    assert_eq!(
        Value::Array(msg.content.clone()),
        expected("text_basic")["content"]
    );
    assert_eq!(server.count(), 1, "exactly one request/connection");
    let r = server.request(0);
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("POST", "/v1/messages")
    );
}

#[tokio::test]
async fn final_message_matches_replayed_fixture_for_every_chunking() {
    for piece in [1, 5, 4096] {
        let server = MockServer::start(vec![script_for("tool_use_interleaved", piece)]).await;
        let msg = client(&server)
            .stream(&req())
            .await
            .unwrap()
            .collect_final()
            .await
            .unwrap();
        assert_eq!(
            msg,
            run("tool_use_interleaved").finish().unwrap(),
            "piece {piece}"
        );
    }
}

#[tokio::test]
async fn request_body_and_headers_reach_the_server_verbatim() {
    // Section 7.3: assembled content goes back as history; 2+ tool_result
    // blocks in one user message and an unknown block type are sent verbatim.
    for name in [
        "text_basic",
        "tool_use_interleaved",
        "thinking",
        "redacted_thinking",
        "unknown_block",
        "signature_replace",
    ] {
        let msg = run(name).finish().unwrap();
        let history = vec![
            json!({"role":"user","content":"hi"}),
            msg.to_assistant_param(),
            json!({"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"a"},
                {"type":"tool_result","tool_use_id":"toolu_2","content":"b"},
                {"type":"future_block","x":[1,2,{"y":null}]}
            ]}),
        ];
        let request = MessagesRequest::new("claude-fake-model", 100, history);
        let server = MockServer::start(vec![script_for("text_basic", 4096)]).await;
        let c = client(&server);
        let _ = c
            .stream(&request)
            .await
            .unwrap()
            .collect_final()
            .await
            .unwrap();
        let sent = server.request(0);
        assert_eq!(
            sent.body,
            c.build_request_body(&request).unwrap().to_vec(),
            "{name}"
        );
        let content_bytes = serde_json::to_vec(&msg.content).unwrap();
        assert!(
            sent.body
                .windows(content_bytes.len())
                .any(|w| w == content_bytes.as_slice()),
            "{name}: assistant content bytes verbatim in the body"
        );
        assert_eq!(sent.header("x-api-key"), Some("sk-ant-fake"));
        assert_eq!(sent.header("anthropic-version"), Some("2026-10-21"));
        assert_eq!(sent.header("content-type"), Some("application/json"));
        assert_eq!(sent.header("accept"), Some("application/json"));
    }
}

#[tokio::test]
async fn base_url_join_with_and_without_trailing_slash() {
    for suffix in ["", "/"] {
        let server = MockServer::start(vec![script_for("text_basic", 4096)]).await;
        let c = Client::builder()
            .api_key("k")
            .base_url(format!("{}{suffix}", server.url()))
            .build()
            .unwrap();
        c.stream(&req())
            .await
            .unwrap()
            .collect_final()
            .await
            .unwrap();
        assert_eq!(server.request(0).path, "/v1/messages");
    }
}

#[tokio::test]
async fn in_stream_error_yields_event_then_err_and_keeps_snapshot() {
    let server = MockServer::start(vec![script_for("error_mid_stream", 4096)]).await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    let mut saw_error_event = false;
    let err = loop {
        match stream.next().await.unwrap() {
            Ok(StreamEvent::Error { error, .. }) => {
                saw_error_event = true;
                assert_eq!(error.kind(), "overloaded_error");
            }
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    assert!(saw_error_event);
    assert!(matches!(err, Error::Api { .. }), "{err:?}");
    assert!(stream.next().await.is_none());
    assert!(matches!(stream.final_message(), Err(Error::Api { .. })));
    assert!(stream.snapshot().is_some());
    assert_eq!(server.count(), 1, "no retry once bytes were delivered");
}

#[tokio::test]
async fn stream_without_message_stop_is_stream_ended() {
    let server = MockServer::start(vec![script_for("truncated", 4096)]).await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    let mut last = None;
    while let Some(item) = stream.next().await {
        last = Some(item);
    }
    assert!(matches!(last, Some(Err(Error::StreamEnded))), "{last:?}");
    assert!(matches!(stream.final_message(), Err(Error::StreamEnded)));
}

#[tokio::test]
async fn http_error_is_parsed() {
    let body = r#"{"type":"error","error":{"type":"authentication_error","message":"bad key"},"request_id":"req_body"}"#;
    let server = MockServer::start(vec![vec![full(
        401,
        &[("content-type", "application/json")],
        body,
    )]])
    .await;
    let err = client(&server).stream(&req()).await.unwrap_err();
    let Error::Http {
        status,
        body,
        request_id,
        retryable,
        raw_body,
        ..
    } = &err
    else {
        panic!("{err:?}");
    };
    assert_eq!(*status, 401);
    assert_eq!(body.as_ref().unwrap().kind(), "authentication_error");
    assert_eq!(body.as_ref().unwrap().message, "bad key");
    assert_eq!(request_id.as_deref(), Some("req_body"));
    assert!(!retryable);
    assert!(raw_body.contains("bad key"));
    assert!(!err.is_retryable());
}
