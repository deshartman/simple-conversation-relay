# Simple Conversation Relay

A reference backend for [Twilio Conversation Relay](https://www.twilio.com/docs/voice/twiml/connect/conversationrelay): Twilio handles the call audio (speech to text, text to speech), and this server receives what the caller said over a WebSocket and answers with text from an LLM or an existing chatbot.

**v5 is a Rust rewrite** of the Node/TypeScript server (v4.16.4). It has the same environment variables, the same `server/assets/` files, the same routes and the same behaviour on the wire. The Node server and its TypeScript tests are gone. See the [CHANGELOG](./CHANGELOG.md) for the full history, and the v3.0 branch for a simpler proof of concept to learn from.

## Prerequisites

- Rust 1.88 or newer (`rustup`), with `rustfmt` and `clippy` for development
- A Twilio account and a phone number
- ngrok (or any public HTTPS tunnel) so Twilio can reach your laptop
- An OpenAI or Anthropic API key (or an HTTP chatbot), depending on `RESPONSE_SERVICE_TYPE`

No Node, npm or pnpm is needed to build, run or test the server. (Node is only used by the optional re-recording step in [Tests](#tests), and by a golden generator inside `crates/`.)

## Quick start

```bash
cd server
cp .env.example .env.dev        # then edit: fill in your own values
NODE_ENV=dev cargo run
```

1. **Pick an env file.** The server reads one file from the directory you start it in (`server/`), chosen by `NODE_ENV`:

   | `NODE_ENV` | File read |
   |---|---|
   | `dev` or `development` (also when unset) | `.env.dev` |
   | `prod` or `production` | `.env.prod` |
   | anything else | `.env` |

   Real environment variables win over the file. A missing file is not an error; the required variables must then come from the environment. The files are git-ignored. Only `.env.example` is committed.

2. **Required settings:** `SERVER_BASE_URL`, `ACCOUNT_SID`, `AUTH_TOKEN`, `FROM_NUMBER`, and the key for your response service (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or `HTTP_BOT_URL`). If any are missing the server stops at startup and lists them all.

3. **Assets.** The server reads `serverConfig.json` and the context `*.md` files from `./assets` (relative to where you start it, so `server/assets/`). Set `ASSETS_DIR` to use another directory. It is optional; the shipped assets work as they are.

4. **Start it** with `cargo run` (the first build takes a few minutes). It logs `Server started on port 3000` (the `PORT` default). If the port is busy it tries the next one up and says so. `Ctrl+C` or SIGTERM stops it.

5. **Check it:**
   ```bash
   curl http://localhost:3000/            # WebSocket Server Running
   ```

6. **Expose it** and set `SERVER_BASE_URL` to the public host (no path):
   ```bash
   ngrok http --domain server-yourdomain.ngrok.dev 3000
   ```
   Then point your Twilio number's voice webhook at `https://server-yourdomain.ngrok.dev/connectConversationRelay` (HTTP POST) and call it.

For a faster, optimised binary: `cargo run --release`, or `cargo build --release` and run `server/target/release/simple-conversation-relay` from `server/`. Log level is `RUST_LOG` (default `info`). Every call's log lines carry a `call_sid` field.

## Layout

```
.
├── server/                       # the server (Cargo package `simple-conversation-relay`)
│   ├── Cargo.toml
│   ├── .env.example              # every setting, with comments
│   ├── assets/
│   │   ├── serverConfig.json     # TwiML attributes, languages, silence detection, listen mode, initial context
│   │   ├── defaultContext.md     # the default LLM system prompt
│   │   └── <key>.md              # your own contexts (git-ignored)
│   ├── src/
│   │   ├── main.rs, server.rs, state.rs, logging.rs
│   │   ├── config/               # env vars, env-file parser, ServerConfig
│   │   ├── http/                 # routes, guards (signatures, outbound auth), /conversation
│   │   ├── relay/                # per-call session: WebSocket frames, actions, silence handling
│   │   ├── service/              # response services: openai, anthropic, http_bot
│   │   ├── tools/                # the LLM tools and their registry
│   │   ├── assets/               # serverConfig cache, context store, file loader
│   │   ├── twilio/               # TwiML, outbound calls, status callbacks
│   │   └── adapters/             # the only code that touches the three crates below
│   ├── examples/                 # echo_bot (a local test chatbot), record, gen_scenarios, capture_llm
│   ├── tests/                    # replay harness, integration tests, fixtures (see tests/README.md)
│   └── docs/                     # extra notes (language detection)
├── crates/                       # in-repo path dependencies of the server
│   ├── conversation-relay-kit/   # Twilio: TwiML, signatures, REST, WebSocket frames
│   ├── responses-stream/         # OpenAI Responses API streaming client
│   └── claude-messages-stream/   # Anthropic Messages API streaming client
├── .claude/skills/               # add-tool, add-context, edit-server-config
└── CHANGELOG.md
```

Only `server/src/adapters/` imports the three crates; `server/tests/boundaries.rs` enforces it. Each crate builds and tests on its own (`cd crates/<name> && cargo test`).

## Configuration

### Environment variables

Set these in the env file (see above) or the environment. `server/.env.example` has the same list with comments.

| Variable | Default | Meaning |
|---|---|---|
| `PORT` | `3000` | Listen port (1 to 65535). A busy port moves up to the next free one. |
| `SERVER_BASE_URL` | required | Public host of this server, for example `server-yourdomain.ngrok.dev`. Used in the TwiML and for signature checks. |
| `NODE_ENV` | `development` | Selects the env file (table above). Also logged. |
| `ASSETS_DIR` | `assets` | Directory holding `serverConfig.json` and the `*.md` contexts, relative to the working directory. |
| `RESPONSE_SERVICE_TYPE` | `openai` | `openai`, `anthropic` or `http`. An unknown value stops the server at startup. |
| `OPENAI_API_KEY` | required for `openai` | |
| `OPENAI_MODEL` | `gpt-4o` | |
| `OPENAI_EFFORT` | unset | `none`, `minimal`, `low`, `medium`, `high` or `xhigh`. Leave empty for non-reasoning models, which reject it. |
| `OPENAI_BASE_URL` | `https://api.openai.com/v1` | For a proxy such as LiteLLM. It must serve `/v1/responses`. |
| `OPENAI_ORG_ID`, `OPENAI_PROJECT_ID` | unset | Sent to OpenAI when set. |
| `ANTHROPIC_API_KEY` | required for `anthropic` | |
| `ANTHROPIC_MODEL` | `claude-sonnet-5-5` | `claude-haiku-5-5` for lower latency and cost. |
| `ANTHROPIC_MAX_TOKENS` | `1024` | Per-reply cap; voice replies are short. |
| `ANTHROPIC_EFFORT` | `low` | `low`, `medium` or `high`. |
| `ANTHROPIC_BASE_URL` | `https://api.anthropic.com` | For a proxy. It must serve `/v1/messages`. |
| `HTTP_BOT_URL` | required for `http` | Your chatbot's endpoint. When set with `openai` or `anthropic`, it also enables the `ask-chatbot` tool. |
| `HTTP_BOT_AUTH_HEADER` | `Authorization` | Header name for the bot key. |
| `HTTP_BOT_API_KEY` | unset | Header value, for example `Bearer abc123`. |
| `HTTP_BOT_TIMEOUT_MS` | `8000` | Per-request timeout. |
| `HTTP_BOT_ERROR_MESSAGE` | `Sorry, I'm having trouble right now. Please try again.` | Spoken when the bot fails. |
| `ACCOUNT_SID`, `AUTH_TOKEN` | required | Twilio credentials. |
| `FROM_NUMBER` | required | Your Twilio number (E.164), used for SMS and outbound calls. |
| `TWILIO_EDGE`, `TWILIO_REGION` | unset | Route Twilio API calls through an edge location (set both). |
| `TWILIO_VALIDATE_WEBHOOKS` | on | `X-Twilio-Signature` is checked on `/connectConversationRelay`, `/handoff`, `/twilioStatusCallback` and the WebSocket upgrade. Only the exact value `false` turns it off. |
| `OUTBOUND_API_KEY` | unset | Bearer token for `POST /outboundCall`. Unset means the route answers 503. Generate one with `openssl rand -hex 32`. |
| `OUTBOUND_RATE_LIMIT_PER_MINUTE` | `30` | Global cap on outbound calls per rolling minute. |
| `ASSET_LOADER_TYPE` | `file` | Only `file` is supported. |

`RUST_LOG` (log filter) is read by the logger, not the config. `API_KEY` and `API_SECRET` appear in older `.env` files; this server does not read them.

### Twilio setup

Point your phone number's voice webhook ("A call comes in", HTTP POST) at `https://<SERVER_BASE_URL>/connectConversationRelay`. The server answers with TwiML generated from `server/assets/serverConfig.json`; Twilio then opens a WebSocket to `wss://<SERVER_BASE_URL>/conversation-relay`, and each call gets its own isolated session.

Your account needs Voice enabled, and Messaging if you want the `send-sms` tool.

**Edge locations (optional).** `TWILIO_EDGE` and `TWILIO_REGION` route Twilio API calls through a specific data center, for example `sydney` with `au1`, `dublin` with `ie1`, `ashburn` with `us1`. Set both or neither.

### `serverConfig.json`

Read once at startup from `ASSETS_DIR`; restart after editing. Sections:

- `ConversationRelay.Configuration`: becomes the `<ConversationRelay>` TwiML. Every key except `languages` and `parameters` is written as an attribute as is (`welcomeGreeting`, `ttsProvider`, `voice`, `transcriptionProvider`, `interruptible`, `dtmfDetection`, ...); empty values are left out. `languages` is one `<Language>` per entry and the allow-list for language switching. `parameters` are `<Parameter>`s added to every call.
- `ConversationRelay.SilenceDetection`: `enabled`, `secondsThreshold` and `messages`. After each `secondsThreshold` seconds of caller silence the next message is spoken; after the last one the call ends (`reasonCode: "unresponsive"`). Silence is counted from when the agent stops speaking (Twilio's `agentSpeaking` `off`), not from the caller's last words: a `prompt` stops the clock while the LLM works, the reply's `last: true` readies it, and the next `off` starts it (the welcome greeting works the same way). An `interrupt` or `dtmf` restarts the count. Detection runs only from these values: no section, or `enabled: true` without a positive `secondsThreshold`, means no reminders (the latter logs an error). While it is on, the TwiML adds `speaker-events` to `events` (keeping other values); with it off, `events` is sent as written. TwiML written by another app must set `events="speaker-events"` itself, or a reply that takes longer than `secondsThreshold` to speak gets a reminder while still playing. The model can toggle it with the `set-silence-detection` tool, for example while a caller reads out a card number.
- `AssetLoader`: `assetLoaderType` (`"file"`) and `initialContext`, the context every call starts on (shipped: `"defaultContext"`; the file must exist or the server won't start).
- `Server.ListenMode.enabled`: when `true`, every call starts in listen mode (the agent hears and runs tools but doesn't speak) until `set-listen-mode` switches it off.

The `edit-server-config` skill (`.claude/skills/`) covers the details.

## Response services

`RESPONSE_SERVICE_TYPE` chooses what produces the replies, for both the voice WebSocket and `/conversation`.

| Value | Backend | Needs |
|---|---|---|
| `openai` (default) | OpenAI Responses API | `OPENAI_API_KEY` |
| `anthropic` | Anthropic Messages API (Claude); the system prompt is prompt-cached | `ANTHROPIC_API_KEY` |
| `http` | An existing chatbot over HTTP, no LLM | `HTTP_BOT_URL` |

`openai` and `anthropic` share the same tools, contexts and call handling.

**HTTP bot.** For each thing the caller says, the server sends `POST HTTP_BOT_URL` with `{ "sessionId": "CA123...", "text": "..." }` and speaks the `{ "text": "..." }` reply (a `text/plain` body also works). On a timeout, non-2xx or unusable reply, `HTTP_BOT_ERROR_MESSAGE` is spoken; there are no retries. If the caller interrupts, a late reply is not spoken. The bot can't end the call. To try it locally, run `PORT=4000 cargo run --example echo_bot` from `server/` (it echoes what the caller said) and set `HTTP_BOT_URL=http://localhost:4000/chat`.

**Chatbot as a tool.** With `openai` or `anthropic`, setting `HTTP_BOT_URL` also gives the model an `ask-chatbot` tool that uses the same settings. The bot's reply is spoken word for word and the model adds only a short filler first. Your context decides when it is used.

## Contexts (prompts)

A context is a markdown file `server/assets/<key>.md` (key: letters, digits, `_`, `-`). `defaultContext.md` ships and is committed; any file you add is git-ignored on purpose, so your own prompts stay local. Files are read at runtime on first use and cached, so **restart the server after editing one**; no rebuild is needed.

A call picks its context in one of three ways:

1. **Every call:** `AssetLoader.initialContext` in `serverConfig.json`. Inbound calls (the voice webhook carries no `contextKey`) always start here.
2. **Per call:** `contextKey` as a call parameter. For outbound calls, put it in `properties` of `POST /outboundCall`.
3. **Mid-call:** `POST /updateResponseService` with `{ "callSid": "CA...", "contextKey": "<key>" }`, or the model calls the `change-context` tool.

An unknown `contextKey` at setup falls back to the starting context. Use the `add-context` skill to write one.

## Tools

The model can call these. They are written in Rust under `server/src/tools/` (`cr.rs` for call control, `llm.rs` for the rest) and registered once at startup in `build_default_registry` (`tools/mod.rs`):

| Tool | What it does |
|---|---|
| `end-call` | Ends the call after the farewell. |
| `live-agent-handoff` | Ends the Conversation Relay session so your `/handoff` flow can transfer the call. |
| `send-dtmf` | Sends DTMF tones. |
| `play-media` | Plays audio from a URL. |
| `switch-language` | Changes the speech and transcription languages (must be declared in `serverConfig.json`). |
| `set-listen-mode` | Stops or resumes speaking. |
| `set-silence-detection` | Turns the silence reminders on or off. |
| `send-sms` | Sends an SMS from `FROM_NUMBER`. |
| `change-context` | Switches the system prompt mid-call. Registered only when there is a context besides `defaultContext`. |
| `ask-chatbot` | Asks your HTTP chatbot. Registered only when `HTTP_BOT_URL` is set. |

**Adding a tool means recompiling.** Tools are code, not files: write the function, register it, `cargo build` (or just `cargo run`) and restart. The `add-tool` skill does the steps, including the tests. Note that the recorded test fixtures pin the shipped tool set; see [Tests](#tests).

## HTTP endpoints

| Route | Purpose |
|---|---|
| `GET /` | Returns `WebSocket Server Running`. |
| `POST /connectConversationRelay` | Twilio's voice webhook; returns the TwiML. Signature-checked. |
| `WS /conversation-relay` | The Conversation Relay WebSocket. Signature-checked. |
| `POST /handoff` | Conversation Relay's action URL when a session ends (live-agent handoff, end of call). Signature-checked. |
| `POST /twilioStatusCallback` | Call status callbacks. Signature-checked. |
| `POST /outboundCall` | Starts an outbound call. Needs `Authorization: Bearer <OUTBOUND_API_KEY>`. |
| `POST /conversation` | Text chat over the same service, contexts and tools. Needs `Authorization: Bearer <OUTBOUND_API_KEY>` when that key is set. |
| `POST /updateResponseService` | Swaps the context of an active call. Needs `Authorization: Bearer <OUTBOUND_API_KEY>` when that key is set. |

### Outbound calls

```bash
curl -X POST 'https://server-yourdomain.ngrok.dev/outboundCall' \
  --header "Authorization: Bearer $OUTBOUND_API_KEY" \
  --header 'Content-Type: application/json' \
  --data-raw '{
    "properties": {
      "phoneNumber": "+1234567890",
      "callReference": "abc123",
      "contextKey": "salesContext",
      "firstname": "Bob"
    }
  }'
```

`phoneNumber` (E.164) is required. Every other property is passed to the call as a Conversation Relay parameter and arrives in the setup message's `customParameters`. `contextKey` picks the context. Calls are billed to your Twilio account, which is why the route needs the bearer token and is rate limited.

### Conversation endpoint (chat)

`POST /conversation` gives messaging apps the same backend as voice.

```bash
# first message: creates a session
curl -X POST http://localhost:3000/conversation \
  -H "Content-Type: application/json" \
  -d '{"message": "Hello, I need help"}'
# -> {"success":true,"sessionId":"550e8400-...","response":"..."}

# follow-up: send the sessionId back
curl -X POST http://localhost:3000/conversation \
  -H "Content-Type: application/json" \
  -d '{"sessionId": "550e8400-...", "message": "Tell me more"}'
```

When `OUTBOUND_API_KEY` is set, add `-H "Authorization: Bearer $OUTBOUND_API_KEY"` to these requests. A chat session idle for 30 minutes is dropped. `message` is required; `sessionId` is optional and continues a conversation. A Twilio Function can bridge SMS to this endpoint by posting the sender's number (digits only) as `sessionId` and the SMS body as `message`, then replying with `response`. Voice sessions and chat sessions are independent.

## Tests

From `server/`:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                        # about 800 tests, under a minute once built
cargo test --test replay          # just the recorded scenarios
```

There is no `cargo nextest` setup; plain `cargo test` is used. The tests use loopback fakes only (no real Twilio, OpenAI or Anthropic calls) and never read your env files.

The core is a **replay harness**: the Node server on `main` (v4.16.4) was run against 453 scenarios with fake Twilio, LLMs and chatbot, its behaviour was recorded, and the Rust server must reproduce each recording. Because of that, the recordings pin the **shipped** `serverConfig.json`, `defaultContext.md` and tool set. Editing those, or adding a tool that is always on, fails the matching tests on purpose (the skills explain how to handle it).

**Re-recording is a deliberate act.** It overwrites fixtures, needs Node and a checkout of `main`, and is not part of normal work:

```bash
cargo run --example record -- --node-dir <checkout of main> [--only <substring>] [--print <id>] [--replay-node]
```

Review the diff of the recordings and note it in the CHANGELOG. Details, the fixture layout and what each suite covers: [`server/tests/README.md`](./server/tests/README.md) and [`server/tests/TEST_SUMMARY.md`](./server/tests/TEST_SUMMARY.md).

CI (`.github/workflows/ci.yml`) runs fmt, clippy, tests, feature and MSRV checks on each crate under `crates/`, and a hygiene check that no plans, `target/` or `node_modules/` are tracked.

## Skills

Three Claude Code skills in `.claude/skills/` do the mechanical work for the changes you make most:

- `add-tool`: a new LLM tool (code, registration, tests).
- `add-context`: a new or changed prompt, and which calls use it.
- `edit-server-config`: voice, greeting, languages, silence detection, listen mode.

## Deployment

The server is a single binary that reads `ASSETS_DIR` at runtime, so deploy the binary together with an `assets/` directory and your environment variables. There is no Dockerfile yet. `server/fly.toml.example` is kept from the Node era for a future Fly.io setup and has not been updated for Rust.
