//! Phase 1 gate: the auth-matrix recordings of `main`, replayed through the `SignatureValidator` adapter.
//!
//! There are no routes yet, so a stub app mounts the real guards (`http::guards`, the kit's signature validator behind the
//! server's port) on the guarded paths and a WebSocket endpoint that checks the upgrade signature. Only the guard's
//! decision is compared with the recording: a webhook rejected with 400 or 403 (and its `text/plain` body), or let through;
//! an upgrade accepted, or closed with `1008 Invalid signature`. What a route does after the guard passes is Phase 2, where
//! `replay.rs` compares the full transcripts (these same scenarios included).
mod support;

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use libtest_mimic::{Arguments, Failed, Trial};
use serde_json::Value;
use simple_conversation_relay::adapters::twilio::signature::{AllowAll, KitSignature};
use simple_conversation_relay::http::guards::{self, Reject};
use simple_conversation_relay::twilio::SignatureValidator;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::runner::{Ctx, Fakes, collect, run_steps};
use support::scenario::Scenario;
use support::{fixtures_dir, runner};

const TOKEN: &str = runner::AUTH_TOKEN;

#[derive(Clone)]
struct Stub {
    validator: Arc<dyn SignatureValidator>,
    validate: bool,
}

fn header_text(h: &HeaderMap, name: &str) -> Option<String> {
    let v: Vec<&str> = h.get_all(name).iter().filter_map(|v| v.to_str().ok()).map(str::trim).collect();
    (!v.is_empty()).then(|| v.join(", "))
}

/// The parsed body as the stub needs it for the signature: form pairs become top-level keys, JSON objects stay as they are.
fn body_value(headers: &HeaderMap, bytes: &[u8]) -> Option<Value> {
    let ct = header_text(headers, "content-type")?.to_ascii_lowercase();
    if ct.starts_with("application/x-www-form-urlencoded") {
        let mut m = serde_json::Map::new();
        for (k, v) in url::form_urlencoded::parse(bytes) {
            match m.get_mut(k.as_ref()) {
                Some(Value::Array(a)) => a.push(Value::String(v.into_owned())),
                Some(existing) => *existing = Value::Array(vec![existing.clone(), Value::String(v.into_owned())]),
                None => {
                    m.insert(k.into_owned(), Value::String(v.into_owned()));
                }
            }
        }
        return Some(Value::Object(m));
    }
    if ct.starts_with("application/json") { serde_json::from_slice(bytes).ok() } else { None }
}

async fn dispatch(State(stub): State<Stub>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    let target = parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
    let path = parts.uri.path().to_ascii_lowercase();
    let is_upgrade = header_text(&parts.headers, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if is_upgrade {
        use axum::extract::FromRequestParts;
        let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else { return StatusCode::BAD_REQUEST.into_response() };
        let valid = !stub.validate
            || guards::is_valid_ws_upgrade(
                stub.validator.as_ref(),
                header_text(&parts.headers, "x-twilio-signature").as_deref(),
                header_text(&parts.headers, "x-forwarded-proto").as_deref(),
                header_text(&parts.headers, "x-forwarded-host").as_deref(),
                header_text(&parts.headers, "host").as_deref(),
                &target,
                TOKEN,
            );
        let on_relay_path = path.trim_end_matches('/') == "/conversation-relay";
        return ws.on_upgrade(move |socket| async move {
            if !on_relay_path {
                finish(socket, Message::Close(None)).await;
            } else if !valid {
                finish(socket, Message::Close(Some(CloseFrame { code: 1008, reason: "Invalid signature".into() }))).await;
            } else {
                finish(socket, Message::Ping(Bytes::new())).await;
            }
        });
    }
    let bytes: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap_or_default();
    let guarded = matches!(path.trim_end_matches('/'), "/connectconversationrelay" | "/handoff" | "/twiliostatuscallback");
    if guarded && parts.method == axum::http::Method::POST {
        let parsed = body_value(&parts.headers, &bytes);
        let sig = header_text(&parts.headers, "x-twilio-signature");
        let verdict = guards::check_webhook(
            stub.validator.as_ref(),
            stub.validate,
            runner::SERVER_BASE_URL,
            &target,
            sig.as_deref(),
            None,
            parsed.as_ref(),
        );
        if let Err(Reject::Text { status, body }) = verdict {
            return (StatusCode::from_u16(status).unwrap(), [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response();
        }
    }
    (StatusCode::OK, "guard passed").into_response()
}

/// Send the closing message (a ping stands in for "keep open") and read until the peer leaves.
async fn finish(mut socket: WebSocket, first: Message) {
    let keep_open = matches!(first, Message::Ping(_));
    if !keep_open {
        let _ = socket.send(first).await;
    }
    while let Some(Ok(m)) = socket.recv().await {
        if matches!(m, Message::Close(_)) {
            break;
        }
    }
}

/// What the guard decided, from a transcript: webhook statuses that were rejections, and each socket's close.
type Decisions = Vec<Option<(u64, String)>>;

fn decisions(t: &Value) -> (Decisions, Decisions) {
    let http = t["http"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    let s = e["status"].as_u64().unwrap_or(0);
                    let ct = e["headers"]["content-type"].as_str().unwrap_or("");
                    (matches!(s, 400 | 403) && ct.starts_with("text/plain")).then(|| (s, e["body"].as_str().unwrap_or("").to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let ws = t["ws"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(_, c)| {
                    c["close"]["code"]
                        .as_u64()
                        .filter(|code| *code == 1008)
                        .map(|code| (code, c["close"]["reason"].as_str().unwrap_or("").to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    (http, ws)
}

fn replay(sc: Scenario) -> Result<(), Failed> {
    let fx = fixtures_dir();
    let recorded: Value =
        serde_json::from_str(&std::fs::read_to_string(fx.join("recordings").join(&sc.family).join(format!("{}.json", sc.id))).unwrap())
            .map(|v: Value| v["transcript"].clone())
            .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let actual = rt.block_on(async {
        let fakes = std::sync::Arc::new(
            Fakes::start(&sc, &std::env::temp_dir().join(format!("scr-auth-{}", sc.id))).await.map_err(|e| format!("{e:#}"))?,
        );
        let validate = sc.env.get("TWILIO_VALIDATE_WEBHOOKS").map(String::as_str) != Some("false");
        let validator: Arc<dyn SignatureValidator> = if validate { Arc::new(KitSignature::new(TOKEN)) } else { Arc::new(AllowAll) };
        let app = Router::new().fallback(dispatch).with_state(Stub { validator, validate });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let mut cx = Ctx {
            port,
            client,
            fakes: fakes.clone(),
            conns: Default::default(),
            failed_upgrades: vec![],
            started: Instant::now(),
            http: vec![],
            vars: Default::default(),
        };
        let result = run_steps(&sc, &mut cx).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let t = collect(&sc, &cx, serde_json::json!({}));
        server.abort();
        result.map_err(|e| format!("{e:#}"))?;
        Ok::<Value, String>(t)
    });
    let actual = actual.map_err(Failed::from)?;
    let (rec_http, rec_ws) = decisions(&recorded);
    let (act_http, act_ws) = decisions(&actual);
    if rec_http != act_http {
        return Err(format!("webhook decisions differ: recorded {rec_http:?}, actual {act_http:?}").into());
    }
    let mut rec_ws = rec_ws;
    let mut act_ws = act_ws;
    rec_ws.sort();
    act_ws.sort();
    if rec_ws != act_ws {
        return Err(format!("upgrade decisions differ: recorded {rec_ws:?}, actual {act_ws:?}").into());
    }
    Ok(())
}

fn main() {
    let args = Arguments::from_args();
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(fixtures_dir().join("scenarios").join("auth")).unwrap().flatten().map(|e| e.path()).collect();
    files.sort();
    let trials: Vec<Trial> = files
        .iter()
        .map(|f| {
            let sc: Scenario = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
            Trial::test(sc.id.clone(), move || replay(sc)).with_kind("auth")
        })
        .collect();
    libtest_mimic::run(&args, trials).exit();
}
