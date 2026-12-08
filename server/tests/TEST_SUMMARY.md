# Test Suite Summary

A snapshot of `cargo test` (from `server/`) at the Phase 8d tree. Counts drift as tests are added; `tests/README.md` explains the suites and how to run them.

```
unittests src/lib.rs        329 passed
unittests src/main.rs         0
tests/boundaries.rs           2 passed
tests/deviations.rs           9 passed
tests/fuzz.rs                 2 passed
tests/harness_unit.rs        12 passed
tests/replay.rs             450 passed, 3 ignored (453 recorded scenarios)
tests/sessions.rs             1 passed
tests/soak.rs                 1 passed
tests/startup.rs             13 passed
examples/capture_llm.rs       4 passed
doc-tests                     0
```

Checks run before a change is committed:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Coverage by area

### Unit tests in `src/` (329)
- **Config** (`config/`): every environment variable, defaults, required variables per response service, `PORT` range, `NODE_ENV` to env-file selection (`.env.prod`, `.env.dev`, `.env`), and the env-file parser against goldens made by real Node `dotenv` (`tests/fixtures/dotenv/`).
- **Tools** (`tools/`): registration rules (which tools exist for which contexts and settings), the JSON each tool returns (key order matters to the model), the call actions, and the tool definitions byte-compared with a recorded Anthropic request.
- **Session and silence** (`relay/`): frame parsing, the per-call actor, silence reminders and unresponsive hang-up, listen mode, language handling.
- **Response services** (`service/`): OpenAI, Anthropic and HTTP bot turns, interruption, tool loops, history, the farewell before a transfer.
- **Adapters** (`adapters/`): the thin layer over `conversation-relay-kit`, `responses-stream` and `claude-messages-stream` (stream parsing, error text, retries).
- **Assets** (`assets/`): server-config cache, context store, the initial-context rule.
- **HTTP guards** (`http/`): Twilio signature checks, outbound bearer auth and rate limit, WebSocket upgrade validation.

### Replay scenarios (453, 450 run)
| Family | Recordings | What it covers |
|---|---|---|
| `anthropic` | 71 | Anthropic turns, errors and retries, caching, tools, interruption, base URL handling |
| `auth` | 56 | Signature validation on `/connectConversationRelay`, `/handoff`, `/twilioStatusCallback` and the WebSocket |
| `http_bot` | 37 | HTTP chatbot service, timeouts, error message, `ask-chatbot` |
| `openai` | 117 | OpenAI turns, tool calls (parallel included), errors, reasoning effort, interruption |
| `outbound` | 33 | `POST /outboundCall`: auth, rate limit, validation, Twilio errors, edge and region |
| `routes` | 41 | Every HTTP route, trailing slash and case rules, malformed bodies, `/conversation`, `/updateResponseService` |
| `startup` | 27 | Environment validation, port retry, missing or malformed assets |
| `twiml` | 31 | The `<ConversationRelay>` TwiML for each configuration shape |
| `ws` | 40 | The Conversation Relay WebSocket: setup, prompts, DTMF, interruption, silence, languages, close |

The 3 ignored scenarios have recordings containing V8 error text that Rust can't reproduce (listed in `EXPECTED_DIFFERENCES` in `tests/replay.rs`).

### Integration suites
- `startup`: initialisation order, next-port retry, a missing initial context.
- `sessions`: sockets opening and closing leave no tasks behind.
- `boundaries`: only `src/adapters/` imports the three API crates.
- `harness_unit`: fixtures consistent and secret-free, fakes behave as scripted.

### Soak and fuzz
- `tests/soak.rs` (1): 100 concurrent calls against a fake HTTP bot, two rounds. Every turn gets exactly one `last:true`; afterwards the session registry, `callReference` map and per-call tasks are back to where they started.
- `tests/fuzz.rs` (2): the frame parser never panics on random text, and a live `/conversation-relay` socket fed random junk before and after `setup` stays open and still answers a valid `prompt`. Longer run: `PROPTEST_CASES=2000 cargo test --test fuzz`.

### Deviations
- `tests/deviations.rs` (9): the bearer guard on `/conversation` and `/updateResponseService` when `OUTBOUND_API_KEY` is set, the 30 min `/conversation` TTL, the 20 s LLM idle timeout and the 2 s retry-delay cap. No recording was edited; the replay runner adds a fake bearer header (`fixtures/recordings/DEVIATIONS.md`).

## Not covered by `cargo test`
- Calls to the real Twilio, OpenAI or Anthropic APIs. Everything uses loopback fakes. Real behaviour is checked by a manual test call.
- The three crates' own tests: run `cargo test` in each of `crates/*` (the CI workflow does).
