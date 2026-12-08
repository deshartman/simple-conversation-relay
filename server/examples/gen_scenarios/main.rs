//! Generates the scenario inputs (`tests/fixtures/scenarios/`), serverConfig variants (`tests/fixtures/configs/`) and the
//! seeded SSE files (`tests/fixtures/sse/`). The generated JSON is committed and is the source of truth; recordings are
//! made from it by `examples/record.rs`. Re-running this is cheap and deterministic.
#[path = "../../tests/support/mod.rs"]
mod support;

mod anthropic;
mod auth;
mod configs;
mod dsl;
mod http_bot;
mod openai;
mod outbound;
mod routes;
mod startup;
mod twiml;
mod ws;

use dsl::*;

fn main() -> anyhow::Result<()> {
    let fx = support::fixtures_dir();
    let _ = std::fs::remove_dir_all(fx.join("scenarios"));
    let _ = std::fs::remove_dir_all(fx.join("sse"));
    let _ = std::fs::remove_dir_all(fx.join("configs"));
    let mut all: Vec<Scenario> = vec![];
    configs::write_all(&fx)?;
    all.extend(routes::all());
    all.extend(twiml::all());
    all.extend(auth::all());
    all.extend(outbound::all());
    all.extend(startup::all());
    all.extend(ws::all());
    all.extend(http_bot::all());
    all.extend(openai::all());
    all.extend(anthropic::all());
    let mut ids = std::collections::HashSet::new();
    for sc in &mut all {
        sc.id = format!("{}_{}", sc.family, sc.id);
        assert!(ids.insert(sc.id.clone()), "duplicate scenario id {}", sc.id);
        let dir = fx.join("scenarios").join(&sc.family);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{}.json", sc.id)), serde_json::to_string_pretty(sc)? + "\n")?;
    }
    for seed in support::streams::seeds() {
        let dir = fx.join("sse").join(seed.provider);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{}.sse", seed.case)), support::streams::seed_file_text(&seed))?;
    }
    println!("{} scenarios", all.len());
    Ok(())
}
