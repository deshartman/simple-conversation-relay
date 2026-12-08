//! Dev-only echo bot for trying RESPONSE_SERVICE_TYPE=http without a real chatbot (replaces scripts/echo-bot.mjs).
//!
//!   PORT=4000 cargo run --example echo_bot       (listens on :4000)
//!
//! Replies `{ "text": "You said: <text>" }`. Text containing "slow" waits 15 s (to test the timeout and barge-in).
//! Set BOT_KEY to require that Authorization header value.
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::time::Duration;

async fn reply(State(key): State<Option<String>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(key) = key
        && headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some(key.as_str())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let text = parsed["text"].as_str().unwrap_or("");
    println!("[echo-bot] {}: {}", parsed["sessionId"].as_str().unwrap_or(""), text);
    if text.contains("slow") {
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
    ([(header::CONTENT_TYPE, "application/json")], json!({"text": format!("You said: {text}")}).to_string()).into_response()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::var("PORT").unwrap_or_else(|_| "4000".into());
    let key = std::env::var("BOT_KEY").ok();
    let app = Router::new().fallback(reply).with_state(key);
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    println!("[echo-bot] listening");
    axum::serve(listener, app).await?;
    Ok(())
}
