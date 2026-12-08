# Tests

The Rust server is checked against the Node server it replaces. The Node server (`main`, v4.16.4) was run once against a fixed set of scenarios with fake Twilio, fake LLMs and a fake chatbot, and what it did was saved as **recordings**. The Rust server must do the same thing for each scenario. Around that sit ordinary unit and integration tests.

Run everything from `server/`:

```bash
cargo test                       # all suites below
cargo test --lib                 # unit tests in src/ only (fast, a second or two)
cargo test --test replay         # the recorded scenarios (about 25 s)
cargo test --test startup        # one integration suite
cargo test tools::               # unit tests whose path starts with tools::
```

There is no `cargo nextest` setup; plain `cargo test` is what the project uses. A full run is about 800 tests and takes under a minute once built. The tests use loopback ports only and never read your `.env*` files.

## Suites

| Suite | Where | What it checks |
|---|---|---|
| Unit tests | `#[cfg(test)]` modules in `src/` (329) | Config parsing, env-file parsing (against real Node `dotenv` goldens), tools, the session, silence handling, both LLM services, the adapters over the three crates, the asset cache and context store. |
| `replay` | `tests/replay.rs` (453 scenarios) | The recorded scenarios, one test each. See below. |
| `startup` | `tests/startup.rs` (13) | Service initialisation order, next-port retry, a missing initial context stopping the process. |
| `sessions` | `tests/sessions.rs` (1) | Many WebSockets opening and closing against a real loopback server leave nothing behind. |
| `boundaries` | `tests/boundaries.rs` (2) | Architecture rule: only `src/adapters/` imports the three API crates (`conversation-relay-kit`, `responses-stream`, `claude-messages-stream`), with one sanctioned re-export in `src/relay/frames.rs`. |
| `harness_unit` | `tests/harness_unit.rs` (12) | The harness itself: fixtures are consistent and free of secrets, the fakes behave as scripted. |
| `capture_llm` | `examples/capture_llm.rs` (4, run as a test target) | The helper that captures real LLM streams into `fixtures/sse/`. |

| `deviations` | `tests/deviations.rs` (9) | The v5 deviations from v4.16.4: bearer guard on `/conversation` and `/updateResponseService` when `OUTBOUND_API_KEY` is set, the 30 min `/conversation` session TTL, the 20 s LLM idle timeout, the 2 s cap on server retry delays. No recording was edited; see `tests/fixtures/recordings/DEVIATIONS.md`. |
| `soak` | `tests/soak.rs` (1) | 100 concurrent calls against a fake HTTP bot, two rounds: every turn gets exactly one `last:true`, and after hang-up the session registry, `callReference` map and per-call tasks are back to where they started. |
| `fuzz` | `tests/fuzz.rs` (2) | Random frames: the frame parser never panics, and a live `/conversation-relay` socket fed junk before and after `setup` stays open and still answers a valid `prompt`. For a longer run: `PROPTEST_CASES=2000 cargo test --test fuzz`. |

The counts are from the Phase 8c tree and will drift. Trust `cargo test`.

## The replay harness

`tests/replay.rs` loads every scenario in `tests/fixtures/scenarios/` and its recording in `tests/fixtures/recordings/`, runs the scenario against the Rust server, normalises both transcripts and compares them.

- A **scenario** (`tests/fixtures/scenarios/<family>/<id>.json`) is the input: env vars, the assets directory contents, the fakes' scripts, and the steps (HTTP requests, WebSocket frames, signed or not).
- A **recording** (`tests/fixtures/recordings/<family>/<id>.json`) is what the Node server did: HTTP responses, WebSocket frames both ways, requests the fakes received (Twilio REST, LLM, chatbot), log lines, exit codes. Each was recorded twice and saved only if both runs agreed.
- The **comparator** (`tests/support/compare.rs`) replaces timestamps, SIDs and UUIDs with placeholders and compares order, not wall-clock time.
- Families: `anthropic`, `auth`, `http_bot`, `openai`, `outbound`, `routes`, `startup`, `twiml`, `ws`. The test name is `[family] <id>`, so `cargo test --test replay -- twiml` runs the TwiML family and `cargo test --test replay -- openai_tool_parallel_calls` runs one scenario.
- Three scenarios are ignored on purpose (`EXPECTED_DIFFERENCES` in `replay.rs`): their recordings contain V8 error text ("Cannot destructure property...", a `JSON.parse` message) that Rust can't and mustn't fake. `-- --include-ignored` runs them and they fail.
- A few scenarios carry extra assertions on the Rust side (for example, at most one `last: true` per turn).

### Support code

`tests/support/` is shared by the replay tests and the recorder:

- `fakes/`: loopback fakes for Twilio REST, the OpenAI and Anthropic streams (replayed from `fixtures/sse/`) and the HTTP chatbot.
- `runner.rs`, `rust.rs`: run a scenario against the Rust server (in-process, except the `startup` family, which spawns the real binary with an empty environment).
- `node.rs`: starts the Node server from a recording checkout. Only the recorder uses it.
- `signer.rs`: signs requests the way Twilio does.

## Fixtures

```
tests/fixtures/
  scenarios/<family>/*.json    inputs
  recordings/<family>/*.json   what Node did (453 files)
  configs/*.json               serverConfig.json variants some scenarios use
  sse/{openai,anthropic}/      captured LLM streams the fakes replay
  dotenv/                      env-file parsing goldens made by real Node dotenv
  header_policy.json           which request headers are compared
  recording_meta.json          which commit, Node and library versions made the recordings
```

Fixtures contain no real credentials; `harness_unit` checks that.

**Never edit a recording by hand to make a test pass.** If a recording is wrong, or a deliberate behaviour change makes it stale, change it deliberately: an explicit edit (or a re-record of just that scenario), a note in the commit and a line in `CHANGELOG.md`.

### What the fixtures pin (so you know why a test failed)

The recordings were made with the shipped `server/assets/serverConfig.json`, `server/assets/defaultContext.md` and the shipped tool set. So:

- Changing a value in `serverConfig.json` fails the scenarios that print it (TwiML, `auth_connect_*`, `outbound_*`, `routes_connect_*`; a greeting edit alone fails about 40).
- Editing `defaultContext.md` fails `openai_shipped_instructions` and `anthropic_shipped_system`. A new `<key>.md` fails nothing.
- Registering a tool unconditionally fails three tool-set unit tests in `src/tools/mod.rs` and every OpenAI and Anthropic scenario (about 185), because each recorded request carries the `tools` array. A tool registered only when an optional setting is present fails nothing.

These failures are the parity check doing its job on a fork that deliberately diverges. Decide per change whether to update the expectations (deliberately) or to treat the replay suite as covering the shipped files only.

## Re-recording from `main`

Re-recording overwrites fixtures. It needs Node and a checkout of `main` at the version being matched (v4.16.4, `0f3ae67`) with `npm install` done in its `server/`. It is a deliberate act, not part of normal development.

```bash
# from server/; --node-dir is the root of the main checkout
cargo run --example record -- --node-dir ../../scr-main-recording                   # all scenarios, twice each
cargo run --example record -- --node-dir ../../scr-main-recording --only openai_    # ids containing a substring
cargo run --example record -- --node-dir ../../scr-main-recording --print <id>      # run once, print the transcript, write nothing
cargo run --example record -- --node-dir ../../scr-main-recording --replay-node     # replay against Node itself (checks the comparator)
```

`--scratch <dir>` changes the scratch directory (default: a temp dir). The recorder refuses to save a scenario whose two runs differ. After re-recording, update `tests/fixtures/recording_meta.json`, run `cargo test`, and review the diff of the recordings before committing.

The scenario inputs are generated by `cargo run --example gen_scenarios` (committed, deterministic). Edit the generator in `examples/gen_scenarios/`, not the generated files.

Real LLM streams (`fixtures/sse/`) are captured with `examples/capture_llm.rs`, which proxies a real upstream, refuses any non-loopback upstream unless `CAPTURE_LLM_GO_AHEAD=yes` is set, and needs a real key. Nothing in `cargo test` does that.
