//! Fake LLM server: `POST .../responses` (OpenAI) or `POST .../messages` (Anthropic), answering from a script.
use super::{Captures, Gates, body_value, sanitise_headers};
use crate::support::scenario::{Item, LlmResponse};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Provider {
    OpenAi,
    Anthropic,
}

struct State_ {
    provider: Provider,
    script: Mutex<VecDeque<LlmResponse>>,
    captures: Captures,
    gates: Arc<Gates>,
    arrived: Notify,
    record_aborts: bool,
}

pub struct LlmFake {
    pub port: u16,
    state: Arc<State_>,
    task: tokio::task::JoinHandle<()>,
}

impl LlmFake {
    pub async fn start(provider: Provider, script: Vec<LlmResponse>, gates: Arc<Gates>, record_aborts: bool) -> anyhow::Result<Self> {
        let state = Arc::new(State_ {
            provider,
            script: Mutex::new(script.into()),
            captures: Captures::default(),
            gates,
            arrived: Notify::new(),
            record_aborts,
        });
        let app = Router::new().fallback(handle).with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { port, state, task })
    }

    pub fn request_count(&self) -> usize {
        self.state.captures.lock().unwrap().len()
    }

    pub async fn wait_for_requests(&self, count: usize) {
        loop {
            let notified = self.state.arrived.notified();
            if self.request_count() >= count {
                return;
            }
            notified.await;
        }
    }

    pub fn captures(&self) -> Vec<Value> {
        self.state.captures.lock().unwrap().clone()
    }

    pub fn unused_script(&self) -> usize {
        self.state.script.lock().unwrap().len()
    }
}

impl Drop for LlmFake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn endpoint_matches(provider: Provider, path: &str) -> bool {
    match provider {
        Provider::OpenAi => path.ends_with("/responses"),
        Provider::Anthropic => path.ends_with("/messages"),
    }
}

async fn handle(State(st): State<Arc<State_>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 16 * 1024 * 1024).await.unwrap_or_default();
    let path = parts.uri.path().to_string();
    let matched = parts.method == axum::http::Method::POST && endpoint_matches(st.provider, &path);
    let index;
    {
        let mut caps = st.captures.lock().unwrap();
        index = caps.len();
        let mut cap = json!({
            "index": index,
            "method": parts.method.as_str(),
            "path": path,
            "query": parts.uri.query(),
            "headers": sanitise_headers(&parts.headers, &[]),
            "body": body_value(&bytes),
        });
        if !matched {
            cap["unmatched"] = json!(true);
        }
        caps.push(cap);
    }
    st.arrived.notify_waiters();
    if !matched {
        return json_response(404, &json!({"error": "fake: unexpected path or method"}), &[]);
    }
    let Some(script) = st.script.lock().unwrap().pop_front() else {
        return json_response(500, &json!({"error": "fake: no scripted response left"}), &[]);
    };
    if let Some(body) = &script.body {
        return json_response(script.status, body, &script.headers);
    }
    stream_response(st.clone(), script, index)
}

fn json_response(status: u16, body: &Value, headers: &[(String, String)]) -> Response {
    let mut b = Response::builder().status(StatusCode::from_u16(status).unwrap()).header(header::CONTENT_TYPE, "application/json");
    for (k, v) in headers {
        b = b.header(HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn item_bytes(it: &Item) -> Option<Bytes> {
    if let Some(r) = &it.raw {
        return Some(Bytes::from(r.clone()));
    }
    if let Some(c) = &it.comment {
        return Some(Bytes::from(format!(": {c}\n\n")));
    }
    let data = it.data.as_ref()?;
    let mut s = String::new();
    if let Some(e) = &it.event {
        s.push_str(&format!("event: {e}\n"));
    }
    match data {
        Value::String(t) => s.push_str(&format!("data: {t}\n\n")),
        other => s.push_str(&format!("data: {other}\n\n")),
    }
    Some(Bytes::from(s))
}

fn stream_response(st: Arc<State_>, script: LlmResponse, index: usize) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(16);
    let end = script.end.clone().unwrap_or_else(|| "close".into());
    tokio::spawn(async move {
        let mut aborted = false;
        'items: for it in &script.items {
            if let Some(ms) = it.delay_ms {
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            }
            if let Some(gate) = &it.hold {
                tokio::select! {
                    _ = st.gates.wait(gate) => {}
                    _ = tx.closed() => { aborted = true; break 'items; }
                }
            }
            if let Some(b) = item_bytes(it)
                && tx.send(Ok(b)).await.is_err()
            {
                aborted = true;
                break 'items;
            }
        }
        if !aborted {
            match end.as_str() {
                "hang" => {
                    tx.closed().await;
                    aborted = true;
                }
                "reset" => {
                    let _ = tx.send(Err(io::Error::new(io::ErrorKind::ConnectionReset, "fake reset"))).await;
                    return;
                }
                _ => {}
            }
        }
        if st.record_aborts
            && let Some(c) = st.captures.lock().unwrap().get_mut(index)
        {
            c["client_aborted"] = json!(aborted);
        }
    });
    let mut b = Response::builder()
        .status(StatusCode::from_u16(script.status).unwrap())
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache");
    for (k, v) in &script.headers {
        b = b.header(HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
    }
    b.body(Body::from_stream(ReceiverStream::new(rx))).unwrap()
}
