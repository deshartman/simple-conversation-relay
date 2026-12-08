//! Starts `main`'s Node server (Phase 0 only) from the recording checkout, in a scratch copy so each scenario
//! controls its own `assets/`, with a scrubbed environment and an egress guard that refuses any non-loopback connect.
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

/// What a server under test needs: env vars (already substituted) and the files of its assets directory.
pub struct ServerSpec {
    pub env: BTreeMap<String, String>,
    pub assets: BTreeMap<String, String>,
}

pub struct Exit {
    pub code: Option<i32>,
    pub fatal: Option<String>,
}

pub struct RunningNode {
    pub port: u16,
    child: Child,
    scratch: PathBuf,
}

const GUARD: &str = r#"'use strict';
// Egress guard (recorder only): the recorded server may talk to loopback and nothing else.
const net = require('net');
const ok = h => h === undefined || h === null || h === '' || h === 'localhost' || h === '127.0.0.1' || h === '::1' || h === '[::1]' || h === '::ffff:127.0.0.1';
const orig = net.Socket.prototype.connect;
net.Socket.prototype.connect = function (...args) {
  const o = Array.isArray(args[0]) ? args[0][0] : args[0];
  let host;
  if (o && typeof o === 'object') { if (o.path) return orig.apply(this, args); host = o.host; }
  else if (typeof args[1] === 'string') host = args[1];
  if (!ok(host)) { process.stderr.write('EGRESS-BLOCKED ' + host + '\n'); throw new Error('egress blocked: ' + host); }
  return orig.apply(this, args);
};
"#;

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

fn find_node() -> Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).map(|d| d.join("node")).find(|p| p.is_file()).context("node not found on PATH")
}

/// Shipped assets of the recording checkout (`server/assets`).
pub fn shipped_asset(node_dir: &Path, name: &str) -> Result<String> {
    std::fs::read_to_string(node_dir.join("server").join("assets").join(name)).with_context(|| format!("shipped asset {name}"))
}

impl RunningNode {
    /// Start the server and wait until it logs `Server started on port N` (or exits).
    /// Returns the running server, or the exit info when it died during startup.
    pub async fn start(node_dir: &Path, spec: &ServerSpec, scratch: &Path) -> Result<std::result::Result<Self, Exit>> {
        let _ = std::fs::remove_dir_all(scratch);
        let server = scratch.join("server");
        std::fs::create_dir_all(server.join("assets"))?;
        std::fs::create_dir_all(scratch.join("cwd"))?;
        std::fs::create_dir_all(scratch.join("logs"))?;
        copy_dir(&node_dir.join("server").join("dist"), &server.join("dist"))?;
        std::fs::copy(node_dir.join("server").join("package.json"), server.join("package.json"))?;
        std::os::unix::fs::symlink(node_dir.join("server").join("node_modules"), server.join("node_modules"))?;
        for (name, text) in &spec.assets {
            std::fs::write(server.join("assets").join(name), text)?;
        }
        std::fs::write(scratch.join("guard.cjs"), GUARD)?;

        let out = std::fs::File::create(scratch.join("logs").join("stdout.log"))?;
        let err = std::fs::File::create(scratch.join("logs").join("stderr.log"))?;
        let mut cmd = Command::new(find_node()?);
        cmd.arg("dist/server.js")
            .current_dir(&server)
            .env_clear()
            .envs(&spec.env)
            .env("NODE_OPTIONS", format!("--require {}", scratch.join("guard.cjs").display()))
            .env("NODE_NO_WARNINGS", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .kill_on_drop(true);
        // cwd is `server/` only so `dist/server.js` resolves; dotenv reads `.env*` from the cwd, so there must be none.
        for f in std::fs::read_dir(&server)? {
            let n = f?.file_name().to_string_lossy().into_owned();
            if n.starts_with(".env") {
                bail!("refusing to start: {n} exists in the scratch server dir");
            }
        }
        let mut child = cmd.spawn().context("spawn node")?;

        let started = regex::Regex::new(r"Server started on port (\d+)")?;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let log = std::fs::read_to_string(scratch.join("logs").join("stdout.log")).unwrap_or_default();
            if let Some(c) = started.captures(&log) {
                let port: u16 = c[1].parse()?;
                return Ok(Ok(Self { port, child, scratch: scratch.to_path_buf() }));
            }
            if let Some(status) = child.try_wait()? {
                let all = format!("{}\n{}", log, std::fs::read_to_string(scratch.join("logs").join("stderr.log")).unwrap_or_default());
                let fatal =
                    regex::Regex::new(r"\[Server\] (Fatal error during startup: [^\x1b\n]*)")?.captures(&all).map(|c| c[1].to_string());
                return Ok(Err(Exit { code: status.code(), fatal }));
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill().await;
                bail!("node server did not start within 20 s; see {}", scratch.join("logs").display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn logs(&self) -> (String, String) {
        let r = |n: &str| std::fs::read_to_string(self.scratch.join("logs").join(n)).unwrap_or_default();
        (r("stdout.log"), r("stderr.log"))
    }

    /// True when the egress guard blocked a connection (the recording must be discarded and the cause found).
    pub fn egress_blocked(&self) -> Option<String> {
        let (_, err) = self.logs();
        err.lines().find(|l| l.contains("EGRESS-BLOCKED")).map(str::to_string)
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}
