---
name: add-tool
description: Add or change a tool the LLM can call during a Conversation Relay call (server/src/tools/). Use when the user asks for a new tool, function or capability for the voice agent ("let it look up an order", "add a tool that…"), or to change an existing tool's inputs or behaviour. Handles the code, registration, config, tests and docs so the user only describes what the tool should do.
---

# Add or change a tool

The user describes what the tool should do. You handle the mechanics: code, schema, registration, config, tests, docs and verification. Don't make the user edit code or JSON.

The server is Rust, so **a new tool means recompiling and restarting the server** (`cargo run` does both). Tools are not loaded from files at runtime.

Tools are only used when `RESPONSE_SERVICE_TYPE` is `openai` or `anthropic`. In `http` mode SCR's tools are not offered; say so if that's the mode the user runs.

## 1. Pin down the tool (ask only what you can't infer)

- **What it does**, and **when the model should use it**. This becomes the description, and the "when" may also belong in the context (step 6).
- **Inputs**: name, type and meaning of each, and which are required.
- **Does it act on the call?** (end it, transfer, send digits, play audio, change language, listen mode, silence timer, speak a fixed reply). If yes it's a call-control tool; if it only fetches or does something off the call, it's an LLM tool.
- **Does it need settings or secrets** (an API URL, a key)? Which env var names?
- **What it returns to the model** (the data the model should talk about).
- **Should it be always on, or only when a setting is present?** This matters for the tests (step 4).

## 2. Write the tool

Tools live in two files, one function per tool, not one file per tool:
- Call-control tools: `server/src/tools/cr.rs`. They are plain functions `fn name(args: &Value) -> ToolOutput` wrapped by `FnTool` in `tools()`. Copy `send_dtmf`.
- Everything else: `server/src/tools/llm.rs`. A struct implementing the `Tool` trait plus a constructor returning `Arc<dyn Tool>`. Copy `send_sms` (needs config and a client) or `ask_chatbot` (HTTP with a timeout).

Rules:
- **`name()`**: kebab-case, `^[a-zA-Z0-9_-]{1,64}$` (Anthropic rejects anything else), unique; `ToolRegistry::register` panics on a duplicate.
- **`description()`**: written for the model. Say what it does, when to use it and when not to. It's the main lever on whether the model calls it correctly.
- **`parameters()`**: a hand-written schema with `serde_json::json!`, never derived from a struct (the model sees this JSON, so key order matters and is pinned by tests). `type: "object"`, a `description` on every property, `required` listed, `enum` for closed sets. Leave `strict()` at its default (`false`) unless asked; if strict, every property must be in `required` and `additionalProperties` must be `false`.
- **`call(args, ctx)`**: `args` is the model's arguments as a `serde_json::Value`; read what you need and don't assume a key exists. Return `Ok(ToolOutput::new(map, action))`. The map must hold `success` and `message`; other keys are passed back to the model, so keep them small and relevant. Build it with the `obj(vec![...])` helper in the file (it skips `None`s, keeping key order).
  - **Don't return `Err` for an expected failure.** Return `success: false` with a `message` the model can tell the caller. `Err` means "the handler blew up" and the turn goes on with no result.
  - The caller waits in silence while it runs. Give any network call a timeout from a config setting (`HttpBotService`, used by `ask_chatbot`, is the example).
  - Log with `tracing::info!(target: "<ToolName>", …)` / `tracing::error!`. Never log secrets or keys.
  - `ctx` gives `session_id` (the call SID) and `host.change_context(context, summary)`. Tools never see the session or build WebSocket frames.
- **Settings**: never read `std::env` in a tool. Add a field to `ServerConfig` in `server/src/config/server_config.rs` in three places: the struct, `from_lookup` (use `parse_positive_int` for integers, `or(key, default)` for defaults) and `for_testing()`. Pass what the tool needs into its constructor (`send_sms(config, twilio)` is the model). Document the env var in `server/.env.example`. Never read or print `.env`, `.env.dev` or `.env.prod`.

### Acting on the call

Return a `CallAction` as the second argument of `ToolOutput::new` (type in `server/src/relay/action.rs`). The transport applies it and reports an `ActionOutcome` to the model. Put the same action in the map's `"action"` key (as `send_dtmf` does), because that is what the model reads back. Available actions:

| action | effect |
|---|---|
| `EndCall { handoff_data }` | Ends the call / hands off (`handoff_data` is a JSON string sent to the `/handoff` action URL). **Terminal**: the `end` is sent after the model's goodbye; if the model said nothing first, SCR generates a goodbye with tools disabled. |
| `SendDigits { digits }` | DTMF |
| `Play { source, loop_, interruptible, preemptible }` | Play audio from a URL |
| `Language { tts_language, transcription_language }` | Switch language (must be declared in `serverConfig.json` `languages`) |
| `ListenMode { enabled }` | Stop/resume speaking |
| `Silence { enabled }` | Silence reminder timer |
| `Say { text }` | Speak `text` word for word; **no LLM follow-up** (see `ask_chatbot`) |

If the tool needs something not in this list, **stop and tell the user**. A new action is transport work (`server/src/relay/`), not a tool change.

## 3. Register it

In `server/src/tools/mod.rs`, add it to `build_default_registry`: `.register(llm::my_tool(...))`, or add it to the `vec![...]` in `cr::tools()`. If it depends on an optional setting, register it conditionally, the way `ask_chatbot` checks `config.http_bot_url`. Update the doc comment on `build_default_registry`.

## 4. Test it, and know what the recordings pin

Add `#[tokio::test]`s to the `tests` module of `server/src/tools/llm.rs` (LLM tools) or `server/src/tools/mod.rs` (call-control tools, via `call(&registry, name, args)`). There is no separate tests directory for tools:
- Call `tool.call(json!({...}), &ctx(&host(None))).await` directly. Build config with `ServerConfig::for_testing()`; fake Twilio and HTTP the way the existing tests do (`FakeTwilio`, a loopback `TcpListener`).
- Cover the happy path (the JSON text via `text(&out)`, and `out.result.action` for call-control tools), a failure returning `success: false` without `Err`, and the schema (name, required).

**The recorded fixtures pin the shipped tool set.** The OpenAI and Anthropic recordings in `server/tests/fixtures/recordings/` (about 185 of them) include the `tools` array of each LLM request body, taken from the Node server on `main`. So:
- A tool registered **only when its setting is present** (the way `ask-chatbot` needs `HTTP_BOT_URL`) changes nothing in `cargo test`, because the tests run without the setting. **Prefer this** when the user's tool needs a setting anyway, and say so.
- A tool registered **unconditionally** fails, deliberately: three unit tests in `server/src/tools/mod.rs` (`registers_the_seven_call_tools_and_send_sms_always`, `offers_change_context_only_with_…`, `serialises_the_tools_byte_equal_to_the_anthropic_recording`) and the `[openai]` / `[anthropic]` replay scenarios. Tell the user this before you start. Update the three unit tests by hand. For the recordings, **ask first**, then extend every recorded request body's `tools` array with the new tool's `to_openai()` / `to_anthropic()` JSON at the position it registers, with a short script, and add a line to `CHANGELOG.md`. Never re-record from `main` for this: `main` doesn't have the tool, and re-recording is a deliberate act with `server/examples/record.rs` (see `server/tests/README.md`).

## 5. Docs

- `README.md`, the tools section: add it to the tool list.
- New env vars go in `server/.env.example` with a one-line comment, and in the README env table.

## 6. Tell the model when to use it (context)

Every registered tool is offered in every context; there are no per-context tool lists. The description says what the tool does. Business rules about when to use it ("confirm the order number before calling `lookup-order`") go in the context. If there are any, use the **add-context** skill to add them, naming the tool exactly.

## 7. Verify

From `server/`:
```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
All three must pass (with the unconditional-tool exceptions above handled). `cargo test` runs the unit tests in `src/`, the replay suite (`--test replay`) and the integration suites; `cargo test tools::` runs just the tool tests. Then restart the server (`cargo run`): a tool shows up in the next call's request to the LLM, and in the log as `Tool result: <name>` after the model uses it. Offer the user a test call.

## Branches

Make the change in a worktree under `.claude/worktrees/`. Ask before pushing.
