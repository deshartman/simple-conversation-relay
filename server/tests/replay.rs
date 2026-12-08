//! Replays the Phase 0 recordings of `main` against the Rust server (plan 5.4).
//!
//! One trial per scenario. Each phase gate names the families that must be green; a scenario that needs a later phase is
//! reported as ignored with that phase as its kind (`[phase3]`), never deleted. Expected differences (Node/V8 text Rust
//! cannot and must not fake, plan 9.13a) are ignored the same way with the kind `[expected-difference]`; the reason is in
//! `EXPECTED_DIFFERENCES` and in section 9 of the plan. Nothing here edits a recording.
//!
//!   cargo test --test replay                         the families that are due
//!   cargo test --test replay -- --include-ignored    everything (later phases fail until they are built)
//!   cargo test --test replay -- routes_connect       filter by scenario id
mod support;

use libtest_mimic::{Arguments, Failed, Trial};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use support::scenario::Scenario;
use support::{compare, fixtures_dir, rust};

/// Scenarios whose recording contains Node/V8 error text. The status codes still match; the message text cannot.
const EXPECTED_DIFFERENCES: &[(&str, &str)] = &[
    ("routes_conversation_empty_body", "body carries V8's \"Cannot destructure property 'sessionId' of 'req.body' as it is undefined.\""),
    ("routes_update_empty_body", "body carries V8's \"Cannot destructure property 'callSid' of 'requestData' as it is undefined.\""),
    (
        "startup_serverconfig_malformed",
        "fatal line carries V8's JSON.parse message (\"Expected property name or '}' in JSON at position 2\")",
    ),
];

/// The phase that makes a scenario pass, for those that need a phase after the one being gated (None: due now).
fn later_phase(sc: &Scenario) -> Option<&'static str> {
    match sc.family.as_str() {
        "anthropic" => Some("phase7"),
        _ => None,
    }
}

fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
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

fn read_json(p: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

/// Serialise the scenarios that look for a run of free ports (startup family): parallel trials would steal each other's.
static PORT_SEARCH: Mutex<()> = Mutex::new(());

/// Scenarios where one prompt legitimately ends in more than one `last: true`: OpenAI runs each parallel function call at its
/// own `arguments.done` and gives each a follow-up stream (plan 9.13i; Anthropic batches the results into one).
const SEVERAL_LASTS_PER_TURN: &[&str] = &["openai_tool_parallel_calls"];

/// Phase 5 gate: a turn sends at most one `last: true` (none when it errors, is interrupted or superseded), on every
/// connection of every scenario. Checked on what the Rust server did, not only on the recording it equals.
fn assert_one_last_per_turn(sc: &Scenario, actual: &Value) -> Result<(), Failed> {
    if sc.family != "openai" || SEVERAL_LASTS_PER_TURN.contains(&sc.id.as_str()) {
        return Ok(());
    }
    for (conn, ws) in actual["ws"].as_object().into_iter().flatten() {
        let count =
            |frames: &str, test: &dyn Fn(&Value) -> bool| ws[frames].as_array().into_iter().flatten().filter(|f| test(&f["frame"])).count();
        let prompts = count("frames_in", &|f| f["type"] == "prompt");
        let lasts = count("frames_out", &|f| f["type"] == "text" && f["last"] == true);
        if lasts > prompts {
            return Err(Failed::from(format!("connection {conn}: {lasts} `last: true` frames for {prompts} prompts")));
        }
    }
    Ok(())
}

fn replay(sc: Scenario) -> Result<(), Failed> {
    let fx = fixtures_dir();
    let policies = compare::Policies::load(&read_json(&fx.join("header_policy.json")));
    let recorded = read_json(&fx.join("recordings").join(&sc.family).join(format!("{}.json", sc.id)))["transcript"].clone();
    let run = rust::RustRun {
        scratch_root: std::env::temp_dir().join("scr-replay"),
        fixtures: fx,
        repo_root: support::crate_root().parent().unwrap().to_path_buf(),
        binary: PathBuf::from(env!("CARGO_BIN_EXE_simple-conversation-relay")),
    };
    let _guard = (sc.family == "startup").then(|| PORT_SEARCH.lock().unwrap_or_else(|e| e.into_inner()));
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let actual = rt.block_on(rust::run_on_rust(&run, &sc, "replay")).map_err(|e| Failed::from(format!("{e:#}")))?;
    compare::equal(&recorded, &actual, &policies).map_err(|d| Failed::from(format!("differs from the recording of main: {d}")))?;
    assert_one_last_per_turn(&sc, &actual)
}

fn main() {
    let args = Arguments::from_args();
    let mut files = vec![];
    walk(&fixtures_dir().join("scenarios"), &mut files);
    files.sort();
    let trials: Vec<Trial> = files
        .iter()
        .map(|f| {
            let sc: Scenario = serde_json::from_value(read_json(f)).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            let (kind, ignored) = match (EXPECTED_DIFFERENCES.iter().any(|(id, _)| *id == sc.id), later_phase(&sc)) {
                (true, _) => ("expected-difference".to_string(), true),
                (false, Some(phase)) => (phase.to_string(), true),
                (false, None) => (sc.family.clone(), false),
            };
            Trial::test(sc.id.clone(), move || replay(sc)).with_kind(kind).with_ignored_flag(ignored)
        })
        .collect();
    libtest_mimic::run(&args, trials).exit();
}
