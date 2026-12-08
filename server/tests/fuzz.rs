//! Phase 8 random-frame fuzz of the reader (plan 3.4 and 7.6): bad frames are dropped, never fatal.
//!
//! 1. The frame parser never panics, whatever the text.
//! 2. A live `/conversation-relay` socket fed random junk (random bytes, truncated JSON, wrong types, unknown `type`,
//!    known types with missing, extra or `null` fields, large strings) before and after `setup` stays open, and a valid
//!    `setup` then a valid `prompt` still get their answer.
//!
//! Defaults run in a couple of seconds. For a longer run: `PROPTEST_CASES=2000 cargo test --test fuzz`.
use axum::{Json, Router, routing::post};
use futures_util::{SinkExt, StreamExt};
use proptest::prelude::*;
use serde_json::{Value, json};
use simple_conversation_relay::config::{ResponseServiceKind, ServerConfig};
use simple_conversation_relay::relay::frames::IncomingFrame;
use simple_conversation_relay::server;
use simple_conversation_relay::state::{AppState, Overrides};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES").ok().and_then(|c| c.parse().ok()).unwrap_or(150)
}

// ---- generators ------------------------------------------------------------------------------------------------------

fn scalar() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_map(|f| json!(f)),
        ".{0,24}".prop_map(Value::from),
        // "huge strings within reason"
        (1usize..40_000).prop_map(|n| Value::from("x".repeat(n))),
        Just(json!([])),
        Just(json!({})),
        Just(json!([1, "a", null, {"k": [true]}])),
    ]
}

const TYPES: [&str; 8] = ["setup", "prompt", "interrupt", "dtmf", "info", "error", "end", "future-type"];
const FIELDS: [&str; 16] = [
    "type",
    "callSid",
    "customParameters",
    "voicePrompt",
    "lang",
    "last",
    "utteranceUntilInterrupt",
    "durationUntilInterruptMs",
    "digit",
    "description",
    "from",
    "to",
    "direction",
    "sessionId",
    "unknownField",
    "zzz",
];

/// An object of a known (or unknown) `type` with random fields of random JSON types: missing, extra, null, wrong type.
fn object() -> impl Strategy<Value = Value> {
    (prop::sample::select(&TYPES[..]), prop::collection::vec((prop::sample::select(&FIELDS[..]), scalar()), 0..8)).prop_map(
        |(ty, fields)| {
            let mut o = serde_json::Map::new();
            o.insert("type".into(), json!(ty));
            for (k, v) in fields {
                o.insert(k.into(), v);
            }
            Value::Object(o)
        },
    )
}

/// One WebSocket message as the junk the reader must survive.
fn junk() -> impl Strategy<Value = Message> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..300).prop_map(Message::binary),
        ".{0,200}".prop_map(Message::text),
        object().prop_map(|v| Message::text(v.to_string())),
        scalar().prop_map(|v| Message::text(v.to_string())),
        // Truncated JSON: a valid object cut anywhere (on a char boundary).
        (object(), 0usize..400).prop_map(|(v, n)| {
            let s = v.to_string();
            let cut = (0..=n.min(s.len())).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
            Message::text(s[..cut].to_string())
        }),
        // Known shapes: valid-looking frames in the wrong place or with a nasty value.
        Just(Message::text(r#"{"type":"prompt","voicePrompt":"junk before setup","last":true}"#)),
        Just(Message::text(r#"{"type":"prompt","voicePrompt":5}"#)),
        Just(Message::text(r#"{"type":"setup","callSid":null}"#)),
        Just(Message::text(r#"{"type":"interrupt"}"#)),
        Just(Message::text("null")),
        Just(Message::text("[]")),
        Just(Message::Ping(vec![1, 2, 3].into())),
    ]
}

// ---- 1. the parser ---------------------------------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig { cases: cases() * 8, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_frame_parser_never_panics(text in ".{0,300}", v in object()) {
        let _ = IncomingFrame::parse(&text);
        let _ = IncomingFrame::parse_with_raw(&v.to_string());
        let _ = IncomingFrame::from_value(&v);
    }
}

// ---- 2. a live socket ------------------------------------------------------------------------------------------------

async fn bot() -> u16 {
    async fn reply(Json(body): Json<Value>) -> Json<Value> {
        Json(json!({"text": format!("You said: {}", body["text"].as_str().unwrap_or(""))}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(post(reply))).await.unwrap() });
    port
}

async fn start() -> (AppState, server::ServerHandle) {
    let mut config = ServerConfig::for_testing();
    config.response_service = ResponseServiceKind::Http;
    config.http_bot_url = Some(format!("http://127.0.0.1:{}/bot", bot().await));
    config.twilio_account_sid = "AC00000000000000000000000000000001".into();
    config.validate_twilio_webhooks = false;
    config.assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let state = AppState::initialize(config, Overrides::default()).await.unwrap();
    let handle = server::start(state.clone(), 0).unwrap();
    (state, handle)
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn send_all(ws: &mut Ws, messages: &[Message]) {
    for m in messages {
        ws.send(m.clone()).await.expect("socket stays open while junk is sent");
    }
}

/// Read until a spoken `last:true` whose text contains `marker`; any socket close or timeout fails.
async fn expect_reply(ws: &mut Ws, marker: &str) {
    let mut spoken = String::new();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("reply in time").expect("socket still open");
        match m.expect("no socket error") {
            Message::Text(t) => {
                let frame: Value = serde_json::from_str(t.as_str()).unwrap();
                if frame["type"] == "text" {
                    spoken.push_str(frame["token"].as_str().unwrap_or(""));
                    if frame["last"] == true && spoken.contains(marker) {
                        return;
                    }
                    if frame["last"] == true {
                        spoken.clear();
                    }
                }
            }
            Message::Close(c) => panic!("server closed the socket: {c:?}"),
            _ => {}
        }
    }
}

static CALL: AtomicUsize = AtomicUsize::new(0);

async fn one_case(port: u16, before: Vec<Message>, after: Vec<Message>) {
    let n = CALL.fetch_add(1, Ordering::Relaxed);
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/conversation-relay")).await.unwrap();
    // Junk before any `setup`: dropped, and the next frame is judged the same way.
    send_all(&mut ws, &before).await;
    let setup = json!({"type": "setup", "callSid": format!("CAFUZZ{n:06}"), "customParameters": {"callReference": format!("fz{n}")}});
    ws.send(Message::text(setup.to_string())).await.unwrap();
    // Junk after `setup`.
    send_all(&mut ws, &after).await;
    let marker = format!("marker-{n}");
    let prompt = json!({"type": "prompt", "voicePrompt": marker, "lang": "en-US", "last": true});
    ws.send(Message::text(prompt.to_string())).await.unwrap();
    expect_reply(&mut ws, &marker).await;
    ws.close(None).await.unwrap();
    while ws.next().await.is_some() {}
}

#[test]
fn junk_frames_never_close_the_socket_and_a_valid_frame_after_them_still_works() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let (state, handle) = rt.block_on(start());
    let mut runner =
        proptest::test_runner::TestRunner::new(ProptestConfig { cases: cases(), failure_persistence: None, ..ProptestConfig::default() });
    let strategy = (prop::collection::vec(junk(), 0..10), prop::collection::vec(junk(), 0..10));
    runner
        .run(&strategy, |(before, after)| {
            rt.block_on(one_case(handle.port, before, after));
            Ok(())
        })
        .unwrap();
    // Whatever junk `setup`s slipped in, every call is forgotten once its socket closed.
    rt.block_on(async {
        for _ in 0..200 {
            if state.ws_sessions.is_empty() && state.param_data.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("sessions left behind: {}", state.ws_sessions.len());
    });
}
