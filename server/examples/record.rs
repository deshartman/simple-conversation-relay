//! The recorder: runs every scenario against `main`'s Node server (child process from the recording checkout),
//! twice, refuses to save unless the normalised transcripts are identical, and writes `tests/fixtures/recordings/`.
//!
//!   cargo run --example record -- --node-dir ../../scr-main-recording              record (all, or --only <substr>)
//!   cargo run --example record -- --node-dir ... --ids-file <file>                  record only these exact ids (one per line, # comments)
//!   cargo run --example record -- --node-dir ... --replay-node                      replay against Node itself (comparator check)
//!   cargo run --example record -- --node-dir ... --print <id>                       run once, print the transcript
//!
//! Recording is a deliberate act: it overwrites fixtures. Replaying never writes.
#[path = "../tests/support/mod.rs"]
mod support;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use support::{compare, fixtures_dir, runner, scenario::Scenario};

struct Args {
    node_dir: PathBuf,
    only: Option<String>,
    ids_file: Option<PathBuf>,
    replay: bool,
    print: Option<String>,
    scratch: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut a =
        Args { node_dir: PathBuf::new(), only: None, ids_file: None, replay: false, print: None, scratch: std::env::temp_dir().join("scr-recorder") };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        match k.as_str() {
            "--node-dir" => a.node_dir = it.next().context("--node-dir needs a path")?.into(),
            "--only" => a.only = it.next(),
            "--ids-file" => a.ids_file = Some(it.next().context("--ids-file needs a path")?.into()),
            "--replay-node" => a.replay = true,
            "--print" => a.print = it.next(),
            "--scratch" => a.scratch = it.next().context("--scratch needs a path")?.into(),
            other => bail!("unknown argument {other}"),
        }
    }
    if a.node_dir.as_os_str().is_empty() {
        bail!("--node-dir <recording checkout> is required");
    }
    a.node_dir = a.node_dir.canonicalize().context("node dir")?;
    Ok(a)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "json") {
            out.push(p);
        }
    }
}

pub fn load_scenarios() -> Result<Vec<Scenario>> {
    let mut files = vec![];
    walk(&fixtures_dir().join("scenarios"), &mut files);
    files.sort();
    files.iter().map(|f| serde_json::from_str(&std::fs::read_to_string(f)?).with_context(|| f.display().to_string())).collect()
}

fn recording_path(sc: &Scenario) -> PathBuf {
    fixtures_dir().join("recordings").join(&sc.family).join(format!("{}.json", sc.id))
}

fn read_json(p: &Path) -> Result<Value> {
    Ok(serde_json::from_str(&std::fs::read_to_string(p).with_context(|| p.display().to_string())?)?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let policies = compare::Policies::load(&read_json(&fixtures_dir().join("header_policy.json"))?);
    let run = runner::NodeRun { node_dir: args.node_dir.clone(), scratch_root: args.scratch.clone(), fixtures: fixtures_dir() };
    let mut scenarios = load_scenarios()?;
    if let Some(o) = &args.only {
        scenarios.retain(|s| s.id.contains(o.as_str()));
    }
    if let Some(f) = &args.ids_file {
        let text = std::fs::read_to_string(f).with_context(|| f.display().to_string())?;
        let ids: std::collections::HashSet<&str> =
            text.lines().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        for id in &ids {
            if !scenarios.iter().any(|s| s.id == *id) {
                bail!("--ids-file names an unknown scenario: {id}");
            }
        }
        scenarios.retain(|s| ids.contains(s.id.as_str()));
    }
    if let Some(id) = &args.print {
        let sc = scenarios.iter().find(|s| &s.id == id).context("no such scenario")?;
        println!("{}", serde_json::to_string_pretty(&runner::run_on_node(&run, sc, "print").await?)?);
        return Ok(());
    }
    let meta = read_json(&fixtures_dir().join("recording_meta.json")).unwrap_or(json!({}));
    let total = scenarios.len();
    let (mut ok, mut failed) = (0, vec![]);
    for (n, sc) in scenarios.iter().enumerate() {
        let result: Result<()> = async {
            if args.replay {
                let recorded = read_json(&recording_path(sc))?["transcript"].clone();
                let actual = runner::run_on_node(&run, sc, "replay").await?;
                compare::equal(&recorded, &actual, &policies).map_err(|d| anyhow::anyhow!("replay differs: {d}"))
            } else {
                let first = runner::run_on_node(&run, sc, "a").await?;
                let second = runner::run_on_node(&run, sc, "b").await?;
                compare::equal(&first, &second, &policies).map_err(|d| anyhow::anyhow!("NOT STABLE (two runs differ): {d}"))?;
                let path = recording_path(sc);
                std::fs::create_dir_all(path.parent().unwrap())?;
                let rec = json!({"scenario": sc.id, "recorded_with": meta["recorded_with"], "transcript": first});
                std::fs::write(&path, serde_json::to_string_pretty(&rec)? + "\n")?;
                Ok(())
            }
        }
        .await;
        match result {
            Ok(()) => ok += 1,
            Err(e) => {
                eprintln!("FAIL {}: {e:#}", sc.id);
                failed.push(sc.id.clone());
            }
        }
        if (n + 1) % 10 == 0 {
            eprintln!("... {}/{} done ({} failed)", n + 1, total, failed.len());
        }
    }
    println!(
        "{} {}: {ok} ok, {} failed of {total}",
        if args.replay { "replay" } else { "record" },
        if failed.is_empty() { "PASS" } else { "FAIL" },
        failed.len()
    );
    if !failed.is_empty() {
        println!("failed: {}", failed.join(", "));
        std::process::exit(1);
    }
    Ok(())
}
