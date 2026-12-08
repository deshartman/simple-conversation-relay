//! Runs a scenario against the Rust server and returns its transcript, the counterpart of `runner::run_on_node`.
//!
//! The `startup` family spawns the real binary (exit codes, fatal lines and port retry are process behaviour) with an
//! empty environment and a scratch assets directory. Every other family runs the server in-process, with the Twilio
//! REST adapter's HTTP client pointed at the fake Twilio proxy (so edge and region hosts are visible to the fake).
use super::fakes::twilio::TwilioFake;
use super::runner::{Ctx, Fakes, build_spec, collect, run_steps};
use super::scenario::Scenario;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use simple_conversation_relay::adapters::twilio::rest::KitRest;
use simple_conversation_relay::config::ServerConfig;
use simple_conversation_relay::server;
use simple_conversation_relay::state::{AppState, Overrides};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};

pub struct RustRun {
    pub scratch_root: PathBuf,
    pub fixtures: PathBuf,
    /// The repository root, whose `server/assets` holds the shipped `serverConfig.json` and `defaultContext.md`.
    pub repo_root: PathBuf,
    /// The server binary (`env!("CARGO_BIN_EXE_simple-conversation-relay")`).
    pub binary: PathBuf,
}

enum Running {
    InProcess(server::ServerHandle),
    Process { child: Child, port: u16 },
}

impl Running {
    fn port(&self) -> u16 {
        match self {
            Running::InProcess(h) => h.port,
            Running::Process { port, .. } => *port,
        }
    }
    async fn stop(self) {
        match self {
            Running::InProcess(h) => h.stop(),
            Running::Process { mut child, .. } => {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
    }
}

struct Exit {
    code: Option<i32>,
    fatal: Option<String>,
}

fn twilio_http_client(twilio: &TwilioFake) -> Result<reqwest::Client> {
    let ca = reqwest::Certificate::from_pem(&std::fs::read(&twilio.ca_path)?)?;
    Ok(reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(format!("http://127.0.0.1:{}", twilio.proxy_port))?)
        .add_root_certificate(ca)
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

async fn start_in_process(
    cfg: &RustRun,
    sc: &Scenario,
    fakes: &Fakes,
    spec_env: &HashMap<String, String>,
    assets_dir: &std::path::Path,
) -> Result<Result<Running, Exit>> {
    let mut env = spec_env.clone();
    env.insert("ASSETS_DIR".into(), assets_dir.display().to_string());
    let config = match ServerConfig::from_lookup(&|k| env.get(k).cloned()) {
        Ok(c) => c,
        Err(e) => return Ok(Err(Exit { code: Some(1), fatal: Some(format!("Fatal error during startup: {e}")) })),
    };
    let rest = Arc::new(KitRest::new(&config, Some(twilio_http_client(&fakes.twilio)?)).map_err(anyhow::Error::msg)?);
    let port = config.port;
    let state = match AppState::initialize(config, Overrides { twilio_rest: Some(rest) }).await {
        Ok(s) => s,
        Err(e) => return Ok(Err(Exit { code: Some(1), fatal: Some(format!("Fatal error during startup: {e}")) })),
    };
    let _ = (cfg, sc);
    Ok(Ok(Running::InProcess(server::start(state, port).map_err(anyhow::Error::msg)?)))
}

async fn start_binary(
    cfg: &RustRun,
    scratch: &std::path::Path,
    spec_env: &HashMap<String, String>,
    assets_dir: &std::path::Path,
) -> Result<Result<Running, Exit>> {
    let cwd = scratch.join("cwd");
    std::fs::create_dir_all(&cwd)?;
    std::fs::create_dir_all(scratch.join("logs"))?;
    let out = std::fs::File::create(scratch.join("logs").join("stdout.log"))?;
    let err = std::fs::File::create(scratch.join("logs").join("stderr.log"))?;
    let mut child = Command::new(&cfg.binary)
        .current_dir(&cwd)
        .env_clear()
        .envs(spec_env)
        .env("ASSETS_DIR", assets_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .kill_on_drop(true)
        .spawn()
        .context("spawn the server binary")?;
    let started = regex::Regex::new(r"Server started on port (\d+)")?;
    let fatal_re = regex::Regex::new(r"Fatal error during startup: ([^\x1b\n]*)")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let log = std::fs::read_to_string(scratch.join("logs").join("stdout.log")).unwrap_or_default();
        if let Some(c) = started.captures(&log) {
            return Ok(Ok(Running::Process { child, port: c[1].parse()? }));
        }
        if let Some(status) = child.try_wait()? {
            let all = format!("{log}\n{}", std::fs::read_to_string(scratch.join("logs").join("stderr.log")).unwrap_or_default());
            let fatal = fatal_re.captures(&all).map(|c| format!("Fatal error during startup: {}", &c[1]));
            return Ok(Err(Exit { code: status.code(), fatal }));
        }
        if Instant::now() > deadline {
            let _ = child.kill().await;
            bail!("the server did not start within 20 s; see {}", scratch.join("logs").display());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A run of `count + 1` consecutive free ports for one scenario's server, below the OS ephemeral range (macOS and Linux
/// hand out ephemeral ports from 32768 or 49152 up), so a parallel scenario's fakes can never be given one of them.
fn free_port_run(count: u16) -> u16 {
    // Ranges are handed out disjoint (count + 2 apart: the occupied ones plus the one the server lands on), so two
    // scenarios running in parallel never share a port even before either has bound it.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    loop {
        let step = NEXT.fetch_add(u32::from(count) + 2, std::sync::atomic::Ordering::SeqCst);
        let p = 12_000 + ((std::process::id() % 40) * 400 + step % 400) as u16;
        let free = (0..=count + 1)
            .all(|i| std::net::TcpListener::bind(("127.0.0.1", p + i)).is_ok() && std::net::TcpListener::bind(("::", p + i)).is_ok());
        if free {
            return p;
        }
    }
}

/// Run `sc` against a fresh Rust server and return the transcript.
pub async fn run_on_rust(cfg: &RustRun, sc: &Scenario, tag: &str) -> Result<Value> {
    let scratch = cfg.scratch_root.join(format!("{}-{tag}", sc.id.replace('/', "_")));
    let _ = std::fs::remove_dir_all(&scratch);
    let fakes = Arc::new(Fakes::start(sc, &cfg.scratch_root.join(format!("{}-{tag}.fakes", sc.id))).await?);
    let occupy = sc.occupy_ports.unwrap_or(0);
    let port = free_port_run(occupy);
    let mut held = vec![];
    for i in 0..occupy {
        held.push(std::net::TcpListener::bind(("::", port + i)).context("occupy port")?);
    }
    let spec = build_spec(sc, &fakes, port, &cfg.repo_root, &cfg.fixtures)?;
    let assets_dir = scratch.join("server").join("assets");
    std::fs::create_dir_all(&assets_dir)?;
    for (name, text) in &spec.assets {
        std::fs::write(assets_dir.join(name), text)?;
    }
    let env: HashMap<String, String> = spec.env.clone().into_iter().collect();
    let started = if sc.family == "startup" {
        start_binary(cfg, &scratch, &env, &assets_dir).await?
    } else {
        start_in_process(cfg, sc, &fakes, &env, &assets_dir).await?
    };
    let running = match started {
        Ok(r) => r,
        Err(exit) => {
            if !sc.expect_startup_failure {
                bail!("{}: server exited during startup: {:?} {:?}", sc.id, exit.code, exit.fatal);
            }
            let startup = json!({"started": false, "exit_code": exit.code, "fatal": exit.fatal});
            let cx = new_ctx(0, &fakes, reqwest::Client::new());
            return Ok(collect(sc, &cx, startup));
        }
    };
    if sc.expect_startup_failure {
        running.stop().await;
        bail!("{}: expected a startup failure but the server started", sc.id);
    }
    let client =
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(60)).build()?;
    let mut cx = new_ctx(running.port(), &fakes, client);
    let result = run_steps(sc, &mut cx).await;
    tokio::time::sleep(Duration::from_millis(sc.settle_ms.unwrap_or(300))).await;
    if sc.record_aborts {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let startup = json!({"started": true, "port_offset": running.port() - port});
    let transcript = collect(sc, &cx, startup);
    drop(held);
    running.stop().await;
    result?;
    Ok(transcript)
}

fn new_ctx(port: u16, fakes: &Arc<Fakes>, client: reqwest::Client) -> Ctx {
    Ctx {
        port,
        client,
        fakes: fakes.clone(),
        conns: HashMap::new(),
        failed_upgrades: vec![],
        started: Instant::now(),
        http: vec![],
        vars: HashMap::new(),
    }
}
