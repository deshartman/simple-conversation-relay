//! Session lifecycle against a real server on a loopback port: many sockets opening and closing leave nothing behind
//! (Phase 3 gate: a 50-socket soak with no task leaks).
use futures_util::{SinkExt, StreamExt};
use simple_conversation_relay::config::{ResponseServiceKind, ServerConfig};
use simple_conversation_relay::server;
use simple_conversation_relay::state::{AppState, Overrides};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

async fn start() -> (AppState, server::ServerHandle) {
    let mut config = ServerConfig::for_testing();
    config.response_service = ResponseServiceKind::Http;
    config.http_bot_url = Some("http://127.0.0.1:9/bot".into());
    config.twilio_account_sid = "AC00000000000000000000000000000001".into();
    config.validate_twilio_webhooks = false;
    config.assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let state = AppState::initialize(config, Overrides::default()).await.unwrap();
    let handle = server::start(state.clone(), 0).unwrap();
    (state, handle)
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never became true: {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_sockets_open_and_close_without_leaking_sessions_or_tasks() {
    let (state, handle) = start().await;
    let metrics = tokio::runtime::Handle::current().metrics();
    let baseline = metrics.num_alive_tasks();

    let mut sockets = vec![];
    for i in 0..50 {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}/conversation-relay", handle.port)).await.unwrap();
        let setup = format!(r#"{{"type":"setup","callSid":"CA{i:04}","customParameters":{{"callReference":"ref{i}"}}}}"#);
        ws.send(Message::text(setup)).await.unwrap();
        sockets.push(ws);
    }
    eventually("50 sessions registered", || state.ws_sessions.len() == 50).await;

    for mut ws in sockets {
        ws.close(None).await.unwrap();
        while ws.next().await.is_some() {}
    }
    eventually("sessions forgotten", || state.ws_sessions.is_empty()).await;
    // The per-socket reader, writer and actor tasks and every silence timer are gone.
    eventually("tasks back to the baseline", || metrics.num_alive_tasks() <= baseline).await;
}
