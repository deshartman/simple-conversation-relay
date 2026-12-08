//! Phase 8 deviations (plan section 9.1, 9.2, 9.10, 9.11): the bearer guard on `/conversation` and `/updateResponseService`
//! when `OUTBOUND_API_KEY` is set, the 30 minute `/conversation` session TTL, the 20 s LLM idle timeout, the 2 s server
//! retry-delay cap. Recorded fixtures are untouched; see `tests/fixtures/recordings/DEVIATIONS.md`.
use futures_util::StreamExt;
use serde_json::{Value, json};
use simple_conversation_relay::adapters::{anthropic::AnthropicProvider, openai::OpenAiProvider};
use simple_conversation_relay::config::{ResponseServiceKind, ServerConfig};
use simple_conversation_relay::http::conversation::chat;
use simple_conversation_relay::server;
use simple_conversation_relay::service::provider::{LlmError, LlmProvider, ToolChoice, TurnEvent, TurnRequest};
use simple_conversation_relay::state::{AppState, CONVERSATION_SESSION_TTL, Overrides};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const KEY: &str = "sk-test-outbound-key";

async fn state(key: Option<&str>) -> AppState {
    let mut config = ServerConfig::for_testing();
    config.response_service = ResponseServiceKind::Http;
    config.http_bot_url = Some("http://127.0.0.1:9/bot".into());
    config.twilio_account_sid = "AC00000000000000000000000000000001".into();
    config.validate_twilio_webhooks = false;
    config.outbound_api_key = key.map(String::from);
    config.assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    AppState::initialize(config, Overrides::default()).await.unwrap()
}

async fn post(port: u16, path: &str, bearer: Option<&str>, body: Value) -> (u16, Value) {
    let mut req = reqwest::Client::new().post(format!("http://127.0.0.1:{port}{path}")).json(&body);
    if let Some(b) = bearer {
        req = req.header("authorization", b);
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

// ---- the bearer guard ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn with_a_key_set_both_routes_answer_401_without_or_with_a_wrong_bearer_like_outbound_call() {
    let server = server::start(state(Some(KEY)).await, 0).unwrap();
    let denied = json!({"success": false, "error": "Unauthorized"});
    for path in ["/conversation", "/updateResponseService"] {
        let body = json!({"message": "hi", "callSid": "CA1", "contextKey": "x"});
        assert_eq!(post(server.port, path, None, body.clone()).await, (401, denied.clone()), "{path} without a bearer");
        assert_eq!(post(server.port, path, Some("Bearer nope"), body.clone()).await, (401, denied.clone()), "{path} wrong bearer");
    }
    // The same status and body as the route that always had the guard.
    assert_eq!(post(server.port, "/outboundCall", None, json!({})).await, (401, denied));
}

#[tokio::test]
async fn with_a_key_set_the_correct_bearer_gets_past_the_guard() {
    let server = server::start(state(Some(KEY)).await, 0).unwrap();
    let bearer = format!("Bearer {KEY}");
    let (status, body) = post(server.port, "/updateResponseService", Some(&bearer), json!({})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("callSid and contextKey are required")));
    let (status, body) = post(server.port, "/conversation", Some(&bearer), json!({})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("Message is required")));
}

#[tokio::test]
async fn with_no_key_both_routes_behave_as_before() {
    let server = server::start(state(None).await, 0).unwrap();
    let (status, body) = post(server.port, "/updateResponseService", None, json!({})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("callSid and contextKey are required")));
    let (status, body) = post(server.port, "/conversation", None, json!({})).await;
    assert_eq!((status, body["error"].as_str()), (400, Some("Message is required")));
}

// ---- the session TTL ------------------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_conversation_session_is_dropped_after_30_idle_minutes_and_every_use_refreshes_it() {
    let state = state(None).await;
    let message = json!("hi");
    let (id, _) = chat(&state, None, &message).await.unwrap();
    let ttl = CONVERSATION_SESSION_TTL;
    assert_eq!(ttl, Duration::from_secs(30 * 60));

    tokio::time::advance(ttl - Duration::from_secs(60)).await;
    assert_eq!(chat(&state, Some(&json!(id)), &message).await.unwrap().0, id, "29 minutes idle: kept, and refreshed");
    tokio::time::advance(ttl - Duration::from_secs(60)).await;
    assert_eq!(chat(&state, Some(&json!(id)), &message).await.unwrap().0, id, "58 minutes since creation, 29 since use: kept");

    tokio::time::advance(ttl + Duration::from_secs(1)).await;
    let (fresh, _) = chat(&state, Some(&json!(id)), &message).await.unwrap();
    assert_ne!(fresh, id, "idle past the TTL: a new session");
    assert_eq!(state.conversation_sessions.lock().unwrap().len(), 1, "the idle one is gone, not just ignored");
}

// ---- LLM idle timeout, retry-delay cap ---------------------------------------------------------------------------

/// What a fake answers one connection with: a status, the raw SSE (or error) body, extra headers, and whether it then keeps
/// the connection open without sending anything (a stalled stream) or closes it.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: &'static str,
    body: String,
    stall: bool,
}

fn sse_ok(body: String, stall: bool) -> Reply {
    Reply { status: 200, headers: "", body, stall }
}

/// One reply per connection, in order. Returns the base URL and the number of requests seen.
async fn fake(replies: Vec<Reply>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        for reply in replies {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let mut buf = vec![];
            let mut chunk = [0u8; 8192];
            // The request is small and sent in one go; read until the head and the whole body have arrived.
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let length = text[..i]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= i + 4 + length {
                        break;
                    }
                }
            }
            *count.lock().unwrap() += 1;
            let kind = if reply.status == 200 { "text/event-stream" } else { "application/json" };
            let head = format!(
                "HTTP/1.1 {} X\r\ncontent-type: {kind}\r\n{}transfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                reply.status, reply.headers
            );
            let chunked = format!("{head}{:x}\r\n{}\r\n", reply.body.len(), reply.body);
            let _ = socket.write_all(chunked.as_bytes()).await;
            if reply.stall {
                // Hold the connection open and silent for the rest of the test.
                tokio::spawn(async move {
                    let _keep = socket;
                    std::future::pending::<()>().await
                });
            } else {
                let _ = socket.write_all(b"0\r\n\r\n").await;
            }
        }
    });
    (base, seen)
}

fn request() -> TurnRequest {
    TurnRequest {
        history: vec![json!({"role": "user", "content": "hi"})],
        instructions: json!("be brief"),
        tools: vec![],
        tool_choice: ToolChoice::Auto,
        effort: None,
    }
}

fn openai(base: &str) -> OpenAiProvider {
    let mut config = ServerConfig::for_testing();
    config.openai_base_url = base.to_string();
    OpenAiProvider::new(&config).unwrap()
}

fn anthropic(base: &str) -> AnthropicProvider {
    let mut config = ServerConfig::for_testing();
    config.anthropic_base_url = base.to_string();
    config.anthropic_api_key = Some("sk-test".into());
    AnthropicProvider::new(&config).unwrap()
}

fn oa_sse(frames: &[Value]) -> String {
    frames.iter().map(|f| format!("event: {}\ndata: {f}\n\n", f["type"].as_str().unwrap())).collect()
}

fn oa_delta(text: &str) -> Value {
    json!({"type": "response.output_text.delta", "item_id": "m", "delta": text})
}

fn oa_completed() -> Value {
    json!({"type": "response.completed", "response": {"id": "r", "status": "completed"}})
}

fn oa_call() -> Vec<Value> {
    vec![
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "end-call", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{}"}),
        json!({"type": "response.function_call_arguments.done", "item_id": "fc_1", "arguments": "{}"}),
    ]
}

fn an_sse(frames: &[Value]) -> String {
    oa_sse(frames)
}

fn an_text_start() -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [], "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}),
    ]
}

/// Read the next event, which must be an error, and how long (on the paused clock) the wait took.
async fn idle_error(stream: &mut simple_conversation_relay::service::provider::TurnStream) -> (LlmError, Duration) {
    tokio::time::pause();
    let t0 = tokio::time::Instant::now();
    let item = stream.next().await.expect("the stalled stream reports an error rather than ending quietly");
    (item.expect_err("an idle timeout is an error"), t0.elapsed())
}

#[tokio::test]
async fn openai_stream_that_goes_quiet_fails_after_about_20_seconds() {
    let (base, _) = fake(vec![sse_ok(oa_sse(&[oa_delta("Hel")]), true)]).await;
    let mut stream = openai(&base).start_turn(request(), CancellationToken::new()).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), TurnEvent::TextDelta("Hel".into()));
    let (error, waited) = idle_error(&mut stream).await;
    assert_eq!(error.to_string(), "Connection error.");
    assert!(waited >= Duration::from_millis(19_500) && waited <= Duration::from_millis(21_000), "waited {waited:?}");
}

#[tokio::test]
async fn anthropic_stream_that_goes_quiet_fails_after_about_20_seconds() {
    let (base, _) = fake(vec![sse_ok(an_sse(&an_text_start()), true)]).await;
    let mut stream = anthropic(&base).start_turn(request(), CancellationToken::new()).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), TurnEvent::TextDelta("Hel".into()));
    let (error, waited) = idle_error(&mut stream).await;
    assert_eq!(error.to_string(), "Connection error.");
    assert!(waited >= Duration::from_millis(19_500) && waited <= Duration::from_millis(21_000), "waited {waited:?}");
}

/// During a tool follow-up the turn loop does not poll the outer stream. The crate checks its idle deadline only when it is
/// polled and measures from the last chunk, so a stream the server has already finished (here: everything including
/// `completed` was sent, then the body closed) is read in full afterwards with no error, however long it sat parked.
#[tokio::test]
async fn openai_outer_stream_parked_through_a_slow_tool_follow_up_does_not_time_out() {
    let mut frames = vec![oa_delta("Let me check.")];
    frames.extend(oa_call());
    frames.push(oa_completed());
    let (base, _) = fake(vec![sse_ok(oa_sse(&frames), false)]).await;
    let mut stream = openai(&base).start_turn(request(), CancellationToken::new()).await.unwrap();
    let mut seen = vec![];
    while let Some(item) = stream.next().await {
        let event = item.unwrap();
        let tool_done = matches!(event, TurnEvent::ToolCallDone { .. });
        seen.push(event);
        if tool_done {
            // The tool and its follow-up take a minute on a paused clock; the outer stream is not polled meanwhile.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(60)).await;
        }
    }
    assert!(matches!(seen.last(), Some(TurnEvent::Completed { .. })), "{seen:?}");
}

#[tokio::test]
async fn openai_server_delay_above_the_cap_is_ignored_and_the_backoff_used() {
    let too_long =
        Reply { status: 429, headers: "retry-after: 3600\r\n", body: r#"{"error":{"message":"slow down"}}"#.into(), stall: false };
    let (base, seen) = fake(vec![too_long, sse_ok(oa_sse(&[oa_delta("ok"), oa_completed()]), false)]).await;
    let started = std::time::Instant::now();
    let mut stream = tokio::time::timeout(Duration::from_secs(30), openai(&base).start_turn(request(), CancellationToken::new()))
        .await
        .expect("retried after the computed backoff, not after an hour")
        .unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), TurnEvent::TextDelta("ok".into()));
    assert_eq!(*seen.lock().unwrap(), 2);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn anthropic_server_delay_above_the_cap_is_ignored_and_the_backoff_used() {
    let too_long = Reply {
        status: 429,
        headers: "retry-after: 3600\r\n",
        body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#.into(),
        stall: false,
    };
    let mut ok = an_text_start();
    ok.extend([
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}}),
        json!({"type": "message_stop"}),
    ]);
    let (base, seen) = fake(vec![too_long, sse_ok(an_sse(&ok), false)]).await;
    let started = std::time::Instant::now();
    let mut stream = tokio::time::timeout(Duration::from_secs(30), anthropic(&base).start_turn(request(), CancellationToken::new()))
        .await
        .expect("retried after the computed backoff, not after an hour")
        .unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), TurnEvent::TextDelta("Hel".into()));
    assert_eq!(*seen.lock().unwrap(), 2);
    assert!(started.elapsed() < Duration::from_secs(5));
}
