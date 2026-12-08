//! The WebSocket route `/conversation-relay`. Phase 2 verifies the upgrade signature and accepts frames; the session
//! behind it arrives in Phase 3. Like express-ws, an upgrade for any other path is accepted and then closed without a
//! status code (1005).
use super::guards;
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::response::Response;

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    let v: Vec<&str> = headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).map(str::trim).collect();
    (!v.is_empty()).then(|| v.join(", "))
}

/// Handle a WebSocket upgrade request. `None` means "not an upgrade I can serve; treat it as a plain request".
pub async fn upgrade(state: &AppState, is_relay_path: bool, parts: &mut Parts) -> Option<Response> {
    let headers = parts.headers.clone();
    let raw_target = parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    let ws = WebSocketUpgrade::from_request_parts(parts, &()).await.ok()?;
    if !is_relay_path {
        return Some(ws.on_upgrade(|mut socket| async move {
            let _ = socket.send(Message::Close(None)).await;
            drain(socket).await;
        }));
    }
    let config = &state.config;
    let valid = !config.validate_twilio_webhooks
        || guards::is_valid_ws_upgrade(
            state.signature.as_ref(),
            header(&headers, "x-twilio-signature").as_deref(),
            header(&headers, "x-forwarded-proto").as_deref(),
            header(&headers, "x-forwarded-host").as_deref(),
            header(&headers, "host").as_deref(),
            &raw_target,
            &config.twilio_auth_token,
        );
    if !valid {
        tracing::error!(target: "WS", "Rejected /conversation-relay upgrade: invalid X-Twilio-Signature");
        return Some(ws.on_upgrade(|mut socket| async move {
            let _ = socket.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Invalid signature".into() }))).await;
            drain(socket).await;
        }));
    }
    Some(ws.on_upgrade(|socket| async move {
        // Phase 3 replaces this with the session actor; for now frames are read and ignored until the peer leaves.
        drain(socket).await;
        tracing::info!(target: "WS", "Client ws disconnected");
    }))
}

/// Read until the peer closes, so the closing handshake completes.
async fn drain(mut socket: WebSocket) {
    while let Some(Ok(m)) = socket.recv().await {
        if matches!(m, Message::Close(_)) {
            break;
        }
    }
}
