//! Runs one scenario against a server and returns its transcript (what the server did, as JSON).
//! The recorder runs it twice against `main`'s Node server; replay tests run it against the Rust server.
use super::fakes::{
    Gates,
    bot::BotFake,
    llm::{LlmFake, Provider},
    twilio::TwilioFake,
};
use super::node::{RunningNode, ServerSpec, shipped_asset};
use super::scenario::{Body, Scenario, Sign, Step};
use super::signer;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

pub const SERVER_BASE_URL: &str = "scr.example.test";
pub const AUTH_TOKEN: &str = "fake-auth-token-0000";
pub const ACCOUNT_SID: &str = "AC00000000000000000000000000000001";
pub const TEST_CONTEXT: &str = "You are a test voice agent. Reply briefly.";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const SETUP_SETTLE: Duration = Duration::from_millis(150);

pub struct Fakes {
    pub gates: Arc<Gates>,
    pub openai: LlmFake,
    pub anthropic: LlmFake,
    pub bot: BotFake,
    pub twilio: TwilioFake,
}

impl Fakes {
    pub async fn start(sc: &Scenario, dir: &Path) -> Result<Self> {
        let gates = Arc::new(Gates::default());
        let auth_header = sc.env.get("HTTP_BOT_AUTH_HEADER").cloned().unwrap_or_else(|| "Authorization".into());
        Ok(Self {
            openai: LlmFake::start(Provider::OpenAi, sc.llm.openai.clone(), gates.clone(), sc.record_aborts).await?,
            anthropic: LlmFake::start(Provider::Anthropic, sc.llm.anthropic.clone(), gates.clone(), sc.record_aborts).await?,
            bot: BotFake::start(sc.bot.clone(), gates.clone(), sc.record_aborts, &auth_header).await?,
            twilio: TwilioFake::start(sc.twilio.clone(), dir).await?,
            gates,
        })
    }
}

fn base_url(port: u16, shape: &str) -> String {
    match shape {
        "bare" => format!("http://127.0.0.1:{port}"),
        "v1" => format!("http://127.0.0.1:{port}/v1"),
        "v1_slash" => format!("http://127.0.0.1:{port}/v1/"),
        "prefix" => format!("http://127.0.0.1:{port}/litellm/v1"),
        other => panic!("unknown llm_base {other}"),
    }
}

/// Env and assets for the server under test. Everything is fake; nothing is inherited from the parent process.
pub fn build_spec(sc: &Scenario, fakes: &Fakes, port: u16, shipped_dir: &Path, fixtures: &Path) -> Result<ServerSpec> {
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut set = |k: &str, v: &str| {
        env.insert(k.into(), v.into());
    };
    set("NODE_ENV", "production");
    set("PORT", &port.to_string());
    set("SERVER_BASE_URL", SERVER_BASE_URL);
    set("ACCOUNT_SID", ACCOUNT_SID);
    set("AUTH_TOKEN", AUTH_TOKEN);
    set("FROM_NUMBER", "+15555550100");
    set("RESPONSE_SERVICE_TYPE", &sc.service);
    set("OPENAI_API_KEY", "fake-openai-key");
    set("ANTHROPIC_API_KEY", "fake-anthropic-key");
    set("OUTBOUND_API_KEY", "fake-outbound-key");
    set("HTTP_PROXY", &format!("http://127.0.0.1:{}", fakes.twilio.proxy_port));
    // twilio-node ignores TWILIO_CA_BUNDLE once HTTP_PROXY is set (the proxy agent is built without the CA), so the throwaway CA
    // is trusted through Node's own NODE_EXTRA_CA_CERTS instead.
    set("NODE_EXTRA_CA_CERTS", &fakes.twilio.ca_path.display().to_string());
    if sc.service == "http" {
        set("HTTP_BOT_URL", "{BOT_URL}");
    }
    for (k, v) in &sc.env {
        env.insert(k.clone(), v.clone());
    }
    for k in &sc.env_remove {
        env.remove(k);
    }
    let shape = sc.llm_base.clone();
    let subst = |v: &str| {
        v.replace("{OPENAI_BASE}", &base_url(fakes.openai.port, shape.as_deref().unwrap_or("v1")))
            .replace("{ANTHROPIC_BASE}", &base_url(fakes.anthropic.port, shape.as_deref().unwrap_or("bare")))
            .replace("{BOT_URL}", &format!("http://127.0.0.1:{}/bot", fakes.bot.port))
    };
    if !sc.env.contains_key("OPENAI_BASE_URL") && !sc.env_remove.contains(&"OPENAI_BASE_URL".into()) {
        env.insert("OPENAI_BASE_URL".into(), "{OPENAI_BASE}".into());
    }
    if !sc.env.contains_key("ANTHROPIC_BASE_URL") && !sc.env_remove.contains(&"ANTHROPIC_BASE_URL".into()) {
        env.insert("ANTHROPIC_BASE_URL".into(), "{ANTHROPIC_BASE}".into());
    }
    let env = env.into_iter().map(|(k, v)| (k, subst(&v))).collect();

    let mut assets: BTreeMap<String, String> = BTreeMap::new();
    let config = match &sc.config {
        Some(name) => std::fs::read_to_string(fixtures.join("configs").join(format!("{name}.json")))
            .with_context(|| format!("config variant {name}"))?,
        None => shipped_asset(shipped_dir, "serverConfig.json")?,
    };
    assets.insert("serverConfig.json".into(), config);
    let ctx = if sc.shipped_context { shipped_asset(shipped_dir, "defaultContext.md")? } else { TEST_CONTEXT.to_string() };
    assets.insert("defaultContext.md".into(), ctx);
    for (k, v) in &sc.assets {
        assets.insert(k.clone(), v.clone());
    }
    Ok(ServerSpec { env, assets })
}

pub struct Conn {
    out: Mutex<Vec<(Value, u128)>>,
    close: Mutex<Option<(u16, String)>>,
    notify: Notify,
    cursor: Mutex<usize>,
    sink: tokio::sync::Mutex<Option<futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<TcpStream>, Message>>>,
    frames_in: Mutex<Vec<(Value, u128)>>,
    upgrade: Value,
    closed: std::sync::atomic::AtomicBool,
}

pub struct Ctx {
    pub port: u16,
    pub client: reqwest::Client,
    pub fakes: Arc<Fakes>,
    pub conns: HashMap<String, Arc<Conn>>,
    pub failed_upgrades: Vec<(String, Value)>,
    pub started: Instant,
    pub http: Vec<Value>,
    pub vars: HashMap<String, String>,
}

fn subst(cx: &Ctx, s: &str) -> String {
    cx.vars.iter().fold(s.to_string(), |acc, (k, v)| acc.replace(&format!("${{{k}}}"), v))
}

fn pairs_to_form(pairs: &[(String, String)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

fn signature_for(
    sign: &Sign,
    default_host: &str,
    default_scheme: &str,
    path_and_query: &str,
    default_params: &[(String, String)],
) -> (String, String) {
    let scheme = sign.proto.clone().unwrap_or_else(|| default_scheme.to_string());
    let host = sign.host.clone().unwrap_or_else(|| default_host.to_string());
    let pq = sign.path_and_query.clone().unwrap_or_else(|| path_and_query.to_string());
    let url = format!("{scheme}://{host}{pq}");
    let params = sign.params.clone().unwrap_or_else(|| default_params.to_vec());
    let token = sign.token.clone().unwrap_or_else(|| AUTH_TOKEN.to_string());
    let mut sig = signer::signature(&token, &url, &params, sign.naive_duplicates);
    if sign.corrupt {
        sig = signer::corrupt(&sig);
    }
    (sign.header.clone().unwrap_or_else(|| "X-Twilio-Signature".into()), sig)
}

#[allow(clippy::too_many_arguments)] // mirrors the Http step fields one for one
async fn run_http(
    cx: &mut Ctx,
    name: &str,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &Option<Body>,
    sign: &Option<Sign>,
    save: &Option<BTreeMap<String, String>>,
) -> Result<()> {
    let path = &subst(cx, path);
    let body = &body.as_ref().map(|b| match b {
        Body::Raw(s) => Body::Raw(subst(cx, s)),
        Body::Form(p) => Body::Form(p.iter().map(|(k, v)| (k.clone(), subst(cx, v))).collect()),
        Body::Json(v) => Body::Json(serde_json::from_str(&subst(cx, &v.to_string())).unwrap()),
    });
    let url = format!("http://127.0.0.1:{}{}", cx.port, path);
    let mut req = cx.client.request(method.parse()?, &url);
    let mut form_params: Vec<(String, String)> = vec![];
    match body {
        Some(Body::Form(p)) => {
            form_params = p.clone();
            req = req.header("content-type", "application/x-www-form-urlencoded").body(pairs_to_form(p));
        }
        Some(Body::Json(v)) => req = req.header("content-type", "application/json").body(v.to_string()),
        Some(Body::Raw(s)) => req = req.body(s.clone()),
        None => {}
    }
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(s) = sign {
        let (h, sig) = signature_for(s, SERVER_BASE_URL, "https", path, &form_params);
        req = req.header(h, sig);
    }
    let resp = req.send().await.with_context(|| format!("http step {name}"))?;
    let status = resp.status().as_u16();
    let mut hdrs: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in resp.headers() {
        let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
        hdrs.entry(k.as_str().to_string()).and_modify(|e| *e = format!("{e}, {v}")).or_insert(v);
    }
    let bytes = resp.bytes().await?;
    let mut entry = json!({"name": name, "status": status, "headers": hdrs});
    match std::str::from_utf8(&bytes) {
        Ok(t) => entry["body"] = json!(t),
        Err(_) => entry["body_b64"] = json!(format!("{} bytes, not UTF-8", bytes.len())),
    }
    if let (Some(save), Ok(Ok(parsed))) = (save, std::str::from_utf8(&bytes).map(serde_json::from_str::<Value>)) {
        for (var, ptr) in save {
            if let Some(v) = parsed.pointer(ptr) {
                cx.vars.insert(var.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()));
            }
        }
    }
    cx.http.push(entry);
    Ok(())
}

async fn ws_connect(
    cx: &mut Ctx,
    conn: &str,
    path: &str,
    headers: &[(String, String)],
    sign: &Option<Sign>,
    host: &Option<String>,
) -> Result<()> {
    let authority = host.clone().unwrap_or_else(|| format!("127.0.0.1:{}", cx.port));
    let mut req = format!("ws://{authority}{path}").into_client_request()?;
    for (k, v) in headers {
        req.headers_mut().insert(axum::http::HeaderName::from_bytes(k.as_bytes())?, axum::http::HeaderValue::from_str(v)?);
    }
    if let Some(s) = sign {
        // Signed URL: forwarded host when given, else the connect host.
        let fwd_host = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("x-forwarded-host")).map(|(_, v)| v.clone());
        let default_host = fwd_host.unwrap_or_else(|| authority.clone());
        let (h, sig) = signature_for(s, &default_host, "wss", path, &[]);
        req.headers_mut().insert(axum::http::HeaderName::from_bytes(h.as_bytes())?, axum::http::HeaderValue::from_str(&sig)?);
    }
    let tcp = TcpStream::connect(("127.0.0.1", cx.port)).await?;
    match tokio_tungstenite::client_async(req, tcp).await {
        Ok((ws, resp)) => {
            let (sink, mut stream) = ws.split();
            let c = Arc::new(Conn {
                out: Mutex::default(),
                close: Mutex::default(),
                notify: Notify::new(),
                cursor: Mutex::default(),
                sink: tokio::sync::Mutex::new(Some(sink)),
                frames_in: Mutex::default(),
                upgrade: json!({"status": resp.status().as_u16()}),
                closed: Default::default(),
            });
            let c2 = c.clone();
            let started = cx.started;
            tokio::spawn(async move {
                while let Some(m) = stream.next().await {
                    match m {
                        Ok(Message::Text(t)) => {
                            let v = serde_json::from_str::<Value>(t.as_str()).unwrap_or_else(|_| json!({"_raw": t.as_str()}));
                            c2.out.lock().unwrap().push((v, started.elapsed().as_millis()));
                            c2.notify.notify_waiters();
                        }
                        Ok(Message::Close(f)) => {
                            *c2.close.lock().unwrap() =
                                Some(f.map(|f| (u16::from(f.code), f.reason.to_string())).unwrap_or((1005, String::new())));
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                if c2.close.lock().unwrap().is_none() {
                    *c2.close.lock().unwrap() = Some((1006, String::new()));
                }
                // Like Twilio, drop the TCP connection once the closing handshake is over: the server's ws library only
                // emits `close` (and the session cleanup runs) when the socket really ends.
                *c2.sink.lock().await = None;
                c2.closed.store(true, std::sync::atomic::Ordering::SeqCst);
                c2.notify.notify_waiters();
            });
            cx.conns.insert(conn.to_string(), c);
        }
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => {
            let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).into_owned());
            cx.failed_upgrades.push((conn.to_string(), json!({"status": r.status().as_u16(), "body": body})));
        }
        Err(e) => cx.failed_upgrades.push((conn.to_string(), json!({"error": e.to_string()}))),
    }
    Ok(())
}

fn matches(frame: &Value, pattern: &Value) -> bool {
    match (frame, pattern) {
        (Value::Object(f), Value::Object(p)) => p.iter().all(|(k, v)| f.get(k).is_some_and(|fv| matches(fv, v))),
        (a, b) => a == b,
    }
}

async fn ws_expect(c: &Conn, n: Option<usize>, until: &Option<Value>, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let notified = c.notify.notified();
        {
            let out = c.out.lock().unwrap();
            let mut cur = c.cursor.lock().unwrap();
            if let Some(p) = until {
                if let Some(pos) = out[*cur..].iter().position(|(f, _)| matches(f, p)) {
                    *cur += pos + 1;
                    return Ok(());
                }
            } else if out.len() >= *cur + n.unwrap_or(1) {
                *cur += n.unwrap_or(1);
                return Ok(());
            }
            if c.closed.load(std::sync::atomic::Ordering::SeqCst) {
                bail!("socket closed while waiting (have {} frames, cursor {})", out.len(), *cur);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || tokio::time::timeout(left, notified).await.is_err() {
            let out = c.out.lock().unwrap();
            bail!(
                "timed out waiting for frames (have {}, cursor {}, until {:?}): {:?}",
                out.len(),
                *c.cursor.lock().unwrap(),
                until,
                out.iter().map(|(f, _)| f.to_string()).collect::<Vec<_>>()
            );
        }
    }
}

pub async fn run_steps(sc: &Scenario, cx: &mut Ctx) -> Result<()> {
    for (i, step) in sc.steps.iter().enumerate() {
        let ctx = || format!("step {i} of {}", sc.id);
        match step {
            Step::Http { name, method, path, headers, body, sign, save } => {
                // Phase 8 deviation (plan section 9.1/9.2, fixtures/recordings/DEVIATIONS.md): these two routes now need the
                // bearer when the key is set. The recorded requests carry none, so the replay adds it; the recordings stay as is.
                let route = path.split('?').next().unwrap_or("");
                let mut with_auth;
                let headers = if matches!(route, "/conversation" | "/updateResponseService")
                    && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                {
                    with_auth = headers.clone();
                    with_auth.push(("authorization".into(), "Bearer fake-outbound-key".into()));
                    &with_auth
                } else {
                    headers
                };
                run_http(cx, name, method, path, headers, body, sign, save).await.with_context(ctx)?
            }
            Step::WsConnect { conn, path, headers, sign, host } => {
                ws_connect(cx, conn, path, headers, sign, host).await.with_context(ctx)?
            }
            Step::WsSend { conn, frame, text } => {
                let c = cx.conns.get(conn).ok_or_else(|| anyhow!("no connection {conn}")).with_context(ctx)?.clone();
                let (txt, rec) = match (frame, text) {
                    (Some(f), _) => (f.to_string(), f.clone()),
                    (None, Some(t)) => (t.clone(), json!({"_raw": t})),
                    _ => bail!("ws_send needs frame or text"),
                };
                let is_setup = rec["type"] == "setup";
                c.frames_in.lock().unwrap().push((rec, cx.started.elapsed().as_millis()));
                // A server that closes the socket straight away (the 1008 on a bad signature) may do so before the next
                // step runs. The frame is recorded as sent either way and the recorded close code decides the outcome;
                // Node's slower upgrade handling is what let the recording's send win that race.
                let closed_by_peer = |c: &Conn| c.closed.load(std::sync::atomic::Ordering::SeqCst) || c.close.lock().unwrap().is_some();
                match c.sink.lock().await.as_mut() {
                    Some(s) => {
                        if let Err(e) = s.send(Message::text(txt)).await {
                            use tokio_tungstenite::tungstenite::{Error as WsError, error::ProtocolError};
                            let closing = matches!(
                                e,
                                WsError::ConnectionClosed | WsError::AlreadyClosed | WsError::Protocol(ProtocolError::SendAfterClosing)
                            );
                            if !closing && !closed_by_peer(&c) {
                                return Err(e).with_context(ctx);
                            }
                        }
                    }
                    None if closed_by_peer(&c) => {}
                    None => bail!("socket already closed ({})", ctx()),
                }
                // Twilio never follows `setup` with a `prompt` within milliseconds. Node handles frames concurrently, so a
                // prompt sent at once would race the setup handler and miss the setup dump in the instructions (see plan 9).
                if is_setup {
                    tokio::time::sleep(SETUP_SETTLE).await;
                }
            }
            Step::WsExpect { conn, n, until, timeout_ms } => {
                let c = cx.conns.get(conn).ok_or_else(|| anyhow!("no connection {conn}")).with_context(ctx)?.clone();
                ws_expect(&c, *n, until, timeout_ms.map(Duration::from_millis).unwrap_or(DEFAULT_TIMEOUT)).await.with_context(ctx)?;
            }
            Step::WsExpectClose { conn, timeout_ms } => {
                let c = cx.conns.get(conn).ok_or_else(|| anyhow!("no connection {conn}")).with_context(ctx)?.clone();
                let deadline = Instant::now() + timeout_ms.map(Duration::from_millis).unwrap_or(DEFAULT_TIMEOUT);
                while !c.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    let n = c.notify.notified();
                    if c.closed.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    if tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), n).await.is_err() {
                        bail!("socket never closed ({})", ctx());
                    }
                }
            }
            Step::WsClose { conn } => {
                let c = cx.conns.get(conn).ok_or_else(|| anyhow!("no connection {conn}")).with_context(ctx)?.clone();
                if let Some(s) = c.sink.lock().await.as_mut() {
                    let _ = s.send(Message::Close(None)).await;
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                while !c.closed.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
                    let _ = tokio::time::timeout(Duration::from_millis(100), c.notify.notified()).await;
                }
            }
            Step::ReleaseGate { name } => cx.fakes.gates.release(name),
            Step::WaitRequests { target, count, timeout_ms } => {
                let t = timeout_ms.map(Duration::from_millis).unwrap_or(DEFAULT_TIMEOUT);
                let f = cx.fakes.clone();
                let wait = async {
                    match target.as_str() {
                        "openai" => f.openai.wait_for_requests(*count).await,
                        "anthropic" => f.anthropic.wait_for_requests(*count).await,
                        "bot" => f.bot.wait_for_requests(*count).await,
                        "twilio" => f.twilio.wait_for_requests(*count).await,
                        other => panic!("unknown wait target {other}"),
                    }
                };
                tokio::time::timeout(t, wait)
                    .await
                    .map_err(|_| anyhow!("timed out waiting for {count} requests at {target} ({})", ctx()))?;
            }
            Step::WaitIdle { ms } => tokio::time::sleep(Duration::from_millis(*ms)).await,
        }
    }
    Ok(())
}

pub fn collect(sc: &Scenario, cx: &Ctx, startup: Value) -> Value {
    let mut ws = Map::new();
    for (name, c) in &cx.conns {
        let f = |v: &Vec<(Value, u128)>| v.iter().map(|(f, t)| json!({"frame": f, "t_ms": t})).collect::<Vec<_>>();
        ws.insert(
            name.clone(),
            json!({
                "upgrade": c.upgrade,
                "frames_in": f(&c.frames_in.lock().unwrap()),
                "frames_out": f(&c.out.lock().unwrap()),
                "close": c.close.lock().unwrap().as_ref().map(|(code, reason)| json!({"code": code, "reason": reason})),
            }),
        );
    }
    for (name, u) in &cx.failed_upgrades {
        ws.insert(name.clone(), json!({"upgrade_failed": u}));
    }
    let mut t = Map::new();
    t.insert("id".into(), json!(sc.id));
    t.insert("service".into(), json!(sc.service));
    t.insert("startup".into(), startup);
    t.insert("http".into(), json!(cx.http));
    t.insert("ws".into(), Value::Object(ws));
    let mut llm = Map::new();
    if !cx.fakes.openai.captures().is_empty() {
        llm.insert("openai".into(), json!(cx.fakes.openai.captures()));
    }
    if !cx.fakes.anthropic.captures().is_empty() {
        llm.insert("anthropic".into(), json!(cx.fakes.anthropic.captures()));
    }
    t.insert("llm".into(), Value::Object(llm));
    t.insert("bot".into(), json!(cx.fakes.bot.captures()));
    t.insert("twilio".into(), json!({"requests": cx.fakes.twilio.captures(), "refused_connects": cx.fakes.twilio.refused()}));
    Value::Object(t)
}

pub struct NodeRun {
    pub node_dir: PathBuf,
    pub scratch_root: PathBuf,
    pub fixtures: PathBuf,
}

pub fn free_port_run(count: u16) -> u16 {
    loop {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        if p < 60000
            && (0..=count)
                .all(|i| std::net::TcpListener::bind(("127.0.0.1", p + i)).is_ok() && std::net::TcpListener::bind(("::", p + i)).is_ok())
        {
            return p;
        }
    }
}

/// Run `sc` against a fresh Node server and return the transcript.
pub async fn run_on_node(cfg: &NodeRun, sc: &Scenario, tag: &str) -> Result<Value> {
    let scratch = cfg.scratch_root.join(format!("{}-{tag}", sc.id.replace('/', "_")));
    let fakes = Arc::new(Fakes::start(sc, &cfg.scratch_root.join(format!("{}-{tag}.fakes", sc.id))).await?);
    let occupy = sc.occupy_ports.unwrap_or(0);
    let port = free_port_run(occupy);
    let mut held = vec![];
    for i in 0..occupy {
        held.push(std::net::TcpListener::bind(("::", port + i)).context("occupy port")?);
    }
    let spec = build_spec(sc, &fakes, port, &cfg.node_dir, &cfg.fixtures)?;
    let started = RunningNode::start(&cfg.node_dir, &spec, &scratch).await?;
    let node = match started {
        Ok(n) => n,
        Err(exit) => {
            if !sc.expect_startup_failure {
                bail!("{}: server exited during startup: {:?} {:?}", sc.id, exit.code, exit.fatal);
            }
            let startup = json!({"started": false, "exit_code": exit.code, "fatal": exit.fatal});
            let cx = Ctx {
                port,
                client: reqwest::Client::new(),
                fakes,
                conns: HashMap::new(),
                failed_upgrades: vec![],
                started: Instant::now(),
                http: vec![],
                vars: HashMap::new(),
            };
            return Ok(collect(sc, &cx, startup));
        }
    };
    if sc.expect_startup_failure {
        node.stop().await;
        bail!("{}: expected a startup failure but the server started", sc.id);
    }
    let client =
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(60)).build()?;
    let mut cx = Ctx {
        port: node.port,
        client,
        fakes: fakes.clone(),
        conns: HashMap::new(),
        failed_upgrades: vec![],
        started: Instant::now(),
        http: vec![],
        vars: HashMap::new(),
    };
    let result = run_steps(sc, &mut cx).await;
    let settle = sc.settle_ms.unwrap_or(300);
    tokio::time::sleep(Duration::from_millis(settle)).await;
    if sc.record_aborts {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let blocked = node.egress_blocked();
    let startup = json!({"started": true, "port_offset": node.port - port});
    let transcript = collect(sc, &cx, startup);
    // Drop connections first so the server sees the sockets close before it is killed.
    for c in cx.conns.values() {
        if let Some(mut s) = c.sink.lock().await.take() {
            let _ = s.close().await;
        }
    }
    drop(held);
    node.stop().await;
    if let Some(b) = blocked {
        bail!("{}: egress guard fired: {b}", sc.id);
    }
    result?;
    Ok(transcript)
}
