//! Parity hooks: exact outgoing request, exact incoming frames.

mod common;

use std::sync::{Arc, Mutex};

use claude_messages_stream::hooks::{RawFrame, RequestInfo};
use claude_messages_stream::{Client, MessagesRequest};
use common::mock::{MockServer, full};
use common::{fixture, ok_script};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})]).system_text("s")
}

#[tokio::test]
async fn on_request_sees_exact_bytes_and_redacts_the_key_by_default() {
    let server = MockServer::start(vec![ok_script("text_basic")]).await;
    let seen: Arc<Mutex<Vec<RequestInfo>>> = Arc::default();
    let sink = seen.clone();
    let c = Client::builder()
        .api_key("sk-ant-fake")
        .base_url(server.url())
        .on_request(Arc::new(move |info| {
            sink.lock().unwrap().push(info.clone())
        }))
        .build()
        .unwrap();
    c.stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let info = &seen[0];
    assert_eq!(info.method, "POST");
    assert_eq!(info.url, format!("{}/v1/messages", server.url()));
    assert_eq!(info.body, c.build_request_body(&req()).unwrap());
    assert_eq!(info.body.to_vec(), server.request(0).body);
    assert_eq!(info.headers["x-api-key"], "[redacted]");
    assert_eq!(info.headers["anthropic-version"], "2026-10-21");
}

#[tokio::test]
async fn redaction_can_be_switched_off_and_hook_runs_per_attempt() {
    let body = r#"{"type":"error","error":{"type":"x","message":"y"}}"#;
    let server = MockServer::start(vec![
        vec![full(503, &[("retry-after-ms", "1")], body)],
        ok_script("text_basic"),
    ])
    .await;
    let seen: Arc<Mutex<Vec<RequestInfo>>> = Arc::default();
    let sink = seen.clone();
    let c = Client::builder()
        .api_key("sk-ant-fake")
        .base_url(server.url())
        .redact_secrets(false)
        .on_request(Arc::new(move |info| {
            sink.lock().unwrap().push(info.clone())
        }))
        .build()
        .unwrap();
    c.stream(&req()).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "once per attempt");
    assert_eq!(seen[0].headers["x-api-key"], "sk-ant-fake");
    assert_eq!(seen[0].body, seen[1].body);
}

#[tokio::test]
async fn on_raw_frame_sees_every_frame_byte_for_byte() {
    let server = MockServer::start(vec![ok_script("text_basic")]).await;
    let frames: Arc<Mutex<Vec<RawFrame>>> = Arc::default();
    let sink = frames.clone();
    let c = Client::builder()
        .api_key("k")
        .base_url(server.url())
        .on_raw_frame(Arc::new(move |f| sink.lock().unwrap().push(f.clone())))
        .build()
        .unwrap();
    let mut stream = c.stream(&req()).await.unwrap();
    let mut raws: Vec<Value> = Vec::new();
    while let Some(ev) = futures_util::StreamExt::next(&mut stream).await {
        raws.push(ev.unwrap().raw().clone());
    }
    let frames = frames.lock().unwrap();
    let all: Vec<u8> = frames.iter().flat_map(|f| f.raw.to_vec()).collect();
    assert_eq!(all, fixture("text_basic.sse"));
    assert_eq!(frames[0].event.as_deref(), Some("message_start"));
    // event.raw() is the parsed data of the frame
    let data: Vec<Value> = frames
        .iter()
        .map(|f| serde_json::from_str(&f.data).unwrap())
        .collect();
    assert_eq!(raws, data);
}
