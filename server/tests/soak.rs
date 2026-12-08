//! Phase 8 soak: 100 concurrent calls against a fake HTTP bot, two rounds, then everything is gone.
//! Every turn gets exactly one `last:true`; once all hang up the session registry, the `callReference` map and the
//! per-call tasks (reader, writer, actor, silence timers, in-flight requests) are back to where they started.
use axum::{Json, Router, routing::post};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use simple_conversation_relay::config::{ResponseServiceKind, ServerConfig};
use simple_conversation_relay::server;
use simple_conversation_relay::state::{AppState, Overrides};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const CALLS: usize = 100;

async fn bot() -> u16 {
    async fn reply(Json(body): Json<Value>) -> Json<Value> {
        Json(json!({"text": format!("You said: {}", body["text"].as_str().unwrap_or(""))}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(post(reply))).await.unwrap() });
    port
}

async fn start(bot_port: u16) -> (AppState, server::ServerHandle) {
    let mut config = ServerConfig::for_testing();
    config.response_service = ResponseServiceKind::Http;
    config.http_bot_url = Some(format!("http://127.0.0.1:{bot_port}/bot"));
    config.twilio_account_sid = "AC00000000000000000000000000000001".into();
    config.validate_twilio_webhooks = false;
    config.assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let state = AppState::initialize(config, Overrides::default()).await.unwrap();
    let handle = server::start(state.clone(), 0).unwrap();
    (state, handle)
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..400 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never became true: {what}");
}

/// One call: setup, `turns` prompts, each answered by exactly one `last:true`, then hang up. Returns the `last:true`
/// count seen over the whole call (including anything that arrived after the last turn completed).
async fn call(port: u16, round: usize, i: usize, turns: usize) -> usize {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/conversation-relay")).await.unwrap();
    let sid = format!("CA{round}{i:04}");
    let setup = json!({"type": "setup", "callSid": sid, "customParameters": {"callReference": format!("ref{round}-{i}")}});
    ws.send(Message::text(setup.to_string())).await.unwrap();
    let mut lasts = 0;
    for turn in 0..turns {
        let prompt = format!("hello {i} turn {turn}");
        ws.send(Message::text(json!({"type": "prompt", "voicePrompt": prompt, "lang": "en-US", "last": true}).to_string())).await.unwrap();
        let mut spoken = String::new();
        loop {
            let m = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.expect("reply in time").expect("socket open").unwrap();
            let Message::Text(t) = m else { continue };
            let frame: Value = serde_json::from_str(t.as_str()).unwrap();
            if frame["type"] != "text" {
                continue;
            }
            spoken.push_str(frame["token"].as_str().unwrap_or(""));
            if frame["last"] == true {
                lasts += 1;
                break;
            }
        }
        assert_eq!(spoken, format!("You said: {prompt}"));
    }
    ws.close(None).await.unwrap();
    // Anything still in flight after the last reply would show up here.
    while let Some(Ok(m)) = ws.next().await {
        if let Message::Text(t) = m {
            let frame: Value = serde_json::from_str(t.as_str()).unwrap();
            assert!(!(frame["type"] == "text" && frame["last"] == true), "extra last:true after the final turn");
        }
    }
    lasts
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hundred_concurrent_calls_twice_leave_no_session_or_task_behind() {
    let bot_port = bot().await;
    let (state, handle) = start(bot_port).await;
    let metrics = tokio::runtime::Handle::current().metrics();
    let baseline = metrics.num_alive_tasks();

    for round in 0..2 {
        let calls: Vec<_> = (0..CALLS)
            .map(|i| {
                let port = handle.port;
                let turns = 1 + i % 2;
                tokio::spawn(async move { (turns, call(port, round, i, turns).await) })
            })
            .collect();
        for c in calls {
            let (turns, lasts) = c.await.unwrap();
            assert_eq!(lasts, turns, "exactly one last:true per turn");
        }
        eventually("sessions forgotten", || state.ws_sessions.is_empty()).await;
        eventually("callReference entries forgotten", || state.param_data.lock().unwrap().is_empty()).await;
        eventually("tasks back to the baseline", || metrics.num_alive_tasks() <= baseline).await;
        assert!(state.conversation_sessions.lock().unwrap().is_empty());
    }
}
