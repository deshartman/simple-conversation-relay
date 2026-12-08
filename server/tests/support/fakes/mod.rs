//! Deterministic fakes: LLM (OpenAI Responses, Anthropic Messages), HTTP bot, Twilio REST over a CONNECT proxy.
pub mod bot;
pub mod llm;
pub mod twilio;

use axum::http::HeaderMap;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Gates make barge-in deterministic: a stream or bot reply blocks on `hold(name)` until the scenario releases it.
#[derive(Default)]
pub struct Gates {
    map: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl Gates {
    fn sender(&self, name: &str) -> watch::Sender<bool> {
        self.map.lock().unwrap().entry(name.to_string()).or_insert_with(|| watch::channel(false).0).clone()
    }
    pub fn release(&self, name: &str) {
        self.sender(name).send_replace(true);
    }
    pub async fn wait(&self, name: &str) {
        let mut rx = self.sender(name).subscribe();
        let _ = rx.wait_for(|open| *open).await;
    }
}

/// Header names whose values never enter a fixture (only the name and that it was present).
pub const SECRET_HEADERS: &[&str] = &["authorization", "x-api-key", "api-key", "openai-api-key", "proxy-authorization"];

/// All headers, lower-cased and sorted, secrets reduced to a marker, repeated names joined with ", ".
pub fn sanitise_headers(headers: &HeaderMap, extra_secret: &[&str]) -> Value {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in headers {
        let name = name.as_str().to_ascii_lowercase();
        let secret = SECRET_HEADERS.contains(&name.as_str()) || extra_secret.iter().any(|s| s.eq_ignore_ascii_case(&name));
        let text = if secret { "<redacted>".to_string() } else { String::from_utf8_lossy(value.as_bytes()).into_owned() };
        out.entry(name).and_modify(|e| *e = format!("{e}, {text}")).or_insert(text);
    }
    json!(out)
}

/// A request body as JSON when it parses, otherwise the raw text.
pub fn body_value(bytes: &[u8]) -> Value {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => v,
        Err(_) => json!({"_raw": String::from_utf8_lossy(bytes)}),
    }
}

pub type Captures = Arc<Mutex<Vec<Value>>>;
