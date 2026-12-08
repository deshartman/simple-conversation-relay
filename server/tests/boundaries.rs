//! Architecture check (plan 3.8): only `src/adapters/` imports the three API crates. The one sanctioned exception is
//! `src/relay/frames.rs`, a one-line re-export of the kit's data-only frame types.
use std::path::{Path, PathBuf};

const CRATES: [&str; 3] = ["conversation_relay_kit", "responses_stream", "claude_messages_stream"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn only_the_adapters_import_the_api_crates() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![];
    rust_files(&src, &mut files);
    assert!(files.len() > 10, "found the sources");
    let mut offenders = vec![];
    for f in files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if rel.starts_with("adapters/") || rel == "relay/frames.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if CRATES.iter().any(|c| code.contains(&format!("{c}::")) || code.contains(&format!("use {c}"))) {
                offenders.push(format!("{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(offenders.is_empty(), "crates imported outside adapters/:\n{}", offenders.join("\n"));
}

#[test]
fn the_server_manifest_declares_the_three_crates_and_publishes_nothing() {
    let manifest = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    for name in ["conversation-relay-kit", "responses-stream", "claude-messages-stream"] {
        assert!(manifest.contains(&format!("{name} = {{ path =")), "{name} is a path dependency");
    }
    assert!(
        manifest.contains("publish = false") && manifest.contains("rust-version = \"1.88\"") && manifest.contains("edition = \"2024\"")
    );
}
