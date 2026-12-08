//! Fake HTTP bot for the `http` response service and the `ask-chatbot` tool. With no scripted reply left it echoes
//! like `examples/echo_bot.rs`: `{"text": "You said: <text>"}`.
use super::{Captures, Gates, body_value, sanitise_headers};
use crate::support::scenario::BotResponse;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::Notify;

struct St {
    script: Mutex<VecDeque<BotResponse>>,
    captures: Captures,
    gates: Arc<Gates>,
    arrived: Notify,
    record_aborts: bool,
    auth_header: String,
}

pub struct BotFake {
    pub port: u16,
    state: Arc<St>,
    task: tokio::task::JoinHandle<()>,
}

/// Marks the capture as aborted if the handler future is dropped before it finishes (the client went away).
struct AbortGuard {
    st: Arc<St>,
    index: usize,
    done: bool,
}
impl Drop for AbortGuard {
    fn drop(&mut self) {
        if self.st.record_aborts
            && let Some(c) = self.st.captures.lock().unwrap().get_mut(self.index)
        {
            c["client_aborted"] = json!(!self.done);
        }
    }
}

impl BotFake {
    pub async fn start(script: Vec<BotResponse>, gates: Arc<Gates>, record_aborts: bool, auth_header: &str) -> anyhow::Result<Self> {
        let state = Arc::new(St {
            script: Mutex::new(script.into()),
            captures: Captures::default(),
            gates,
            arrived: Notify::new(),
            record_aborts,
            auth_header: auth_header.to_string(),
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
}
impl Drop for BotFake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(State(st): State<Arc<St>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 4 * 1024 * 1024).await.unwrap_or_default();
    let body = body_value(&bytes);
    let index;
    {
        let mut caps = st.captures.lock().unwrap();
        index = caps.len();
        caps.push(json!({
            "index": index,
            "method": parts.method.as_str(),
            "path": parts.uri.path(),
            "query": parts.uri.query(),
            "headers": sanitise_headers(&parts.headers, &[st.auth_header.as_str()]),
            "body": body,
        }));
    }
    st.arrived.notify_waiters();
    let mut guard = AbortGuard { st: st.clone(), index, done: false };
    let script = st.script.lock().unwrap().pop_front();
    let Some(r) = script else {
        let text = body.get("text").and_then(Value::as_str).unwrap_or("");
        guard.done = true;
        return Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"text": format!("You said: {text}")}).to_string()))
            .unwrap();
    };
    if let Some(ms) = r.delay_ms {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    if let Some(g) = &r.hold {
        st.gates.wait(g).await;
    }
    if r.hang {
        std::future::pending::<()>().await;
    }
    let payload: Bytes = match (r.body_len, &r.body) {
        (Some(n), _) => Bytes::from(vec![b'a'; n]),
        (None, Some(b)) => Bytes::from(b.clone()),
        (None, None) => Bytes::new(),
    };
    let mut b = Response::builder().status(StatusCode::from_u16(r.status).unwrap());
    if let Some(ct) = &r.content_type {
        b = b.header(header::CONTENT_TYPE, ct.as_str());
    }
    let body = if r.chunked {
        let chunks: Vec<Result<Bytes, std::io::Error>> = payload.chunks(8192).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        Body::from_stream(futures_util::stream::iter(chunks))
    } else {
        Body::from(payload)
    };
    guard.done = true;
    b.body(body).unwrap()
}
