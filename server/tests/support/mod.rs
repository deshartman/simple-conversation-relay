//! Phase 0 harness shared by the recorder (`examples/record.rs`) and, later, the replay tests.
//!
//! One scenario format, one runner, one comparator: the recorder runs a scenario against `main`'s Node
//! server, the replay tests run the same scenario against the Rust server and compare to the recording.
#![allow(dead_code)]

pub mod compare;
pub mod fakes;
pub mod node;
pub mod runner;
pub mod rust;
pub mod scenario;
pub mod signer;
pub mod streams;

use std::path::PathBuf;

/// `server/` (the crate root); fixtures live under `tests/fixtures/`.
pub fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn fixtures_dir() -> PathBuf {
    crate_root().join("tests").join("fixtures")
}
