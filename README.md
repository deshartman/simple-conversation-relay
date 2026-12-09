# Simple Conversation Relay: low-latency reaction (`v4.low-latency`)

> **Start with v4.** The entry point for this project is the v4 implementation on
> **[`main`](../../tree/main)** (currently v4.14.0). Its README covers setup, Twilio
> configuration, contexts, tools and deployment.
>
> This branch is a focused experiment off v4.14. It keeps everything in v4 and adds one
> thing: removing the dead air between the caller finishing and the LLM speaking. It is a
> **test bed**: settings are in memory, unauthenticated and reset on restart. **Not intended
> for production.** (Learning Conversation Relay from scratch? See the simpler
> [v3.0 branch](../../tree/v3.0).)

---

## The problem

On a voice call the LLM's first token often takes a second or more. The caller hears
silence, assumes they were not heard, and talks again, which interrupts the answer that
was about to start. This branch fills that gap without guessing at the answer.

## What this branch adds

A caller's prompt starts two things at once: the LLM call, and a fast matcher that picks a
short spoken acknowledgement.

- **Acknowledgement.** A generic line ("Okay.", "Good question.") from a 101-entry dictionary
  of speech-act and tone categories, never topic, sent as `text {last:false}` so the LLM's
  tokens continue the same utterance. If no match lands within 400 ms
  (`LATENCY_FILLER_BUDGET_MS`), a neutral fallback is spoken and the late match is dropped.
  The same opening word is not repeated within a call.
- **Handler.** For every piece the caller says, between the acknowledgement and the LLM:
  - plays a hold sound (`server/public/media/hold.wav`) once per turn, preempted by the
    first LLM token;
  - classifies the piece (question / statement / filler / changed-mind) and waits up to
    `question_wait` for the rest of the question before calling the LLM;
  - **merge:** a piece that arrives before the answer is merged into the unanswered question;
  - **take-back:** an interrupt before the first LLM token is not forwarded (it would kill
    the answer); the pending question is taken back and the next piece merged.

Matching engines (`/latency/mode`):

| Mode | Engine | Notes |
|---|---|---|
| `none` | – | Baseline: plain v4 behaviour |
| `jev` | TypeSafe Jev (hosted, billable per call) | Recommended. Warmed at call start |
| `embedding` | Ollama `nomic-embed-text` (local) | Faster, less accurate |
| `laya` | Local `laya-serve` | Evaluated, not adopted (see below) |

## Results

Offline evals, held-out set (150 phrases) and coherence set (40 phrases). Full tables in
[`server/scripts/eval/results/engine-comparison.md`](server/scripts/eval/results/engine-comparison.md).

| Engine | Filler useful | Wrong of matches | Coherence | Filler p50 |
|---|---|---|---|---|
| Jev | 88.0% | 7.5% | 39/40 | 230 ms |
| Embedding | 60.7% | 11.4% | 31/40 | 24 ms |
| Laya fine-tuned | 69.3% | 29.5% | 27/40 | 809 ms |
| Laya base | 30.7% | 64.8% | 15/40 | 216 ms |

A wrong acknowledgement is worse than a neutral one, so the gate favours fewer wrong
matches over more matches. Laya was not adopted: too slow, and its wrong answers score as
confidently as its right ones (median 0.991 vs 0.995), so no threshold filters them. See
[`server/scripts/laya/README.md`](server/scripts/laya/README.md).

## Running it

Set up and run the server as in v4 (see [Running the Server](#running-the-server) below),
then add the low-latency settings to `server/.env`. All are listed in
[`server/.env.example`](server/.env.example) under "Low-latency testing additions": at least
`JEV_API_KEY` for `jev` mode, or a local Ollama with `nomic-embed-text` for `embedding`.

Open the explainer page and live controls at `http://localhost:3007/latency/`. The same
settings are plain endpoints (`GET` reads, `PUT`/`POST` sets):

| Endpoint | Body | Range |
|---|---|---|
| `/latency/mode` | `{"mode":"jev"}` | `none\|jev\|embedding\|laya` |
| `/latency/handler` | `{"enabled":true}` | boolean |
| `/latency/question-wait` | `{"ms":2000}` | 0..10000, 0 = off |
| `/latency/delay` | `{"ms":4000}` | 0..20000, **test only**: delays the LLM so the hold is audible |

```bash
curl -s -X PUT localhost:3007/latency/mode -H 'content-type: application/json' -d '{"mode":"jev"}'
```

## Measuring

From `server/`:

```bash
# Filler match accuracy (judge on holdout, never on dev)
npx tsx scripts/eval/eval-match.mts --set scripts/eval/holdout.json --mode jev
# Coherence classifier
npx tsx scripts/eval/eval-coherence.mts --mode jev
# Live-call style over WebSocket, no phone needed
npx tsx scripts/harness/run.mts --phrases scripts/harness/phrases.json --modes embedding,jev --host localhost:3007 --no-llm-wait
# Unit tests
npx vitest run
```

Jev eval runs are billable (one call per phrase).

## Where the code is

| Path (under `server/`) | What |
|---|---|
| `src/latency/` | Mode state and `/latency` routes, filler dictionary, matcher, coherence classifier, Jev and embedding clients |
| `src/services/ConversationRelaySession.ts` | Acknowledgement, hold, Handler (merge, take-back) |
| `src/services/OpenAIResponseService.ts` | `retract` event for merged questions |
| `public/latency.html`, `public/media/` | Explainer page and hold sound |
| `scripts/eval/`, `scripts/harness/`, `scripts/laya/` | Evals, WebSocket harness, Laya setup and fine-tuning |

Working notes for Claude Code: [`.claude/skills/low-latency-reaction/SKILL.md`](.claude/skills/low-latency-reaction/SKILL.md).
Changes against v4.14: the `Unreleased — v4.low-latency` entry in the [CHANGELOG](./CHANGELOG.md).

## Known limits

- Fillers stay generic. Emergency phrases (self-harm, medical, danger) need a separate rule
  ahead of matching; it is not built.
- The hold clip (`hold.wav`) contains a `typing.mp3` with no recorded licence. Confirm it
  before anything leaves the test bed.

---

# Base v4.14 reference

Everything below is the v4.14 README from [`main`](../../tree/main), unchanged apart from
the project structure listing the new folders.

This is a reference implementation aimed at introducing the key concepts of Conversation Relay. The key here is to ensure it is a workable environment that can be used to understand the basic concepts of Conversation Relay. It is intentionally simple and only the minimum has been done to ensure the understanding is focussed on the core concepts.

## Release v4.16.6 - Silence Detection Only From Config

Test suite 371 → 379.

**🔇 Silence:** silence detection now runs only from `ConversationRelay.SilenceDetection` in `serverConfig.json`. When it's on, SCR's TwiML always adds `speaker-events` to `events`, so forgetting it in the config no longer breaks the timer. The hidden 20s fallback for calls without speaker events is gone, and so is the built-in default when the section is missing (no section means no reminders). `enabled: true` without a positive `secondsThreshold` turns silence detection off and logs an error, where it used to remind almost at once. TwiML written by another app must set `events="speaker-events"` itself.

## Release v4.16.5 - Silence Timer Starts When the Agent Stops Speaking

**🔇 Silence fix:** the silence clock used to start when the caller's prompt arrived. A long reply (say 40s of speech) went past the 20s threshold while it was still playing, so "Still there?" played the moment it ended. The clock now starts when Twilio reports the agent has stopped speaking (`events="speaker-events"`, now on in `serverConfig.json`). Without speaker events it started 20s after the reply was sent (removed in v4.16.6).

## Release v4.16.4 - Starting Context in AssetLoader

Test suite 361 → 365.

**🗂️ Starting context:** set `AssetLoader.initialContext` in `serverConfig.json` to choose the context every call starts on, inbound included (shipped: `"defaultContext"`). The file is checked at startup. A per-call `contextKey`, `/updateResponseService` and `change-context` still switch it. This replaces the v4.16.3 suggestion of a `contextKey` `<Parameter>`.

## Release v4.16.3 - Farewell Before a Transfer, Contexts and Skills

Fixes on top of v4.16.2. Test suite 335 → 361.

**🔧 Fixes:**
- When the model transfers the caller or ends the call without saying anything first, it now says a short goodbye before the transfer or hang-up, instead of going silent. If it already said something, nothing extra is said. Both OpenAI and Anthropic.
- Anthropic: a turn with a tool now ends with one `last: true`, not two.
- `change-context` now offers the context files you actually have (it listed 9 that didn't exist), and is registered only when there is one besides the default.
- `serverConfig.json` `parameters` are now sent on every call, so `contextKey` there picks the context for every call, inbound included.

**🧰 Claude Code skills:** ask Claude Code to add a tool, add or change a context, or change the call settings (`serverConfig.json`), and the `add-tool`, `add-context` and `edit-server-config` skills in `.claude/skills/` handle the mechanics.

## Release v4.16.2 - OpenAI Tool Call Fixes

Fixes on top of v4.16.1. Test suite 319 → 335.

**🔧 Fixes:**
- OpenAI: a turn with a tool now ends with one `last: true`, not two.
- OpenAI: when the caller speaks or barges in while a tool is still running, the tool's result is recorded in the right place in the history, and no wasted follow-up request is made.
- A chatbot reply in listen mode is no longer reported to the model as spoken.
- `PORT` and `OUTBOUND_RATE_LIMIT_PER_MINUTE` must be positive integers; anything else fails at startup. A bad rate limit used to switch the limit off silently.

## Release v4.16.1 - OpenAI Call Memory, Verbatim Chatbot Replies

Fixes and hardening on top of v4.15. Test suite 285 → 319.

**🧠 OpenAI remembers what it said:** `OpenAIResponseService` now records its own replies, so the model can see what it told the caller earlier in the call. On barge-in only what the caller heard is recorded; a superseded reply is recorded as far as it streamed; a half-streamed tool call is never recorded. History stays in the server (no `previous_response_id`), so it works through proxies such as LiteLLM.

**🗣️ Chatbot replies are spoken word for word:** the `ask-chatbot` tool's answer is spoken to the caller exactly as the chatbot wrote it, by a new `say` call action, instead of being paraphrased by the LLM. The LLM says a short filler, then the reply is spoken and no follow-up is generated.

**🔧 Fixes:**
- The filler and the reply no longer run together ("check.Here's").
- Anthropic: per-call details go in a second, uncached system block, so the prompt cache now works across calls.
- `HTTP_BOT_TIMEOUT_MS` and `ANTHROPIC_MAX_TOKENS` must be positive integers; anything else fails at startup.
- The chatbot's 64 KB reply limit counts bytes and stops reading once it is exceeded.
- Tests no longer read your real `server/.env.dev`.

## Release v4.15.0 - Anthropic, HTTP Chatbot and the Chatbot Tool

Choose what answers the call with `RESPONSE_SERVICE_TYPE`. Test suite 170 → 285.

**🧩 Response services:**
- **`openai`** (default): unchanged, plus `OPENAI_EFFORT` (reasoning effort for gpt-5.x) and `OPENAI_BASE_URL`.
- **`anthropic`**: Claude through the Messages API, with the same tools, contexts, tool outcomes and barge-in handling as OpenAI. Set `ANTHROPIC_API_KEY`; optionally `ANTHROPIC_MODEL` (default `claude-sonnet-5-5`), `ANTHROPIC_EFFORT` and `ANTHROPIC_BASE_URL`.
- **`http`**: no LLM. Each caller utterance is POSTed to `HTTP_BOT_URL` as `{sessionId, text}`, and the `{text}` reply is spoken. `server/scripts/echo-bot.mjs` is a local test bot.

**🛠️ Chatbot as a tool:** with `openai` or `anthropic`, setting `HTTP_BOT_URL` also registers an `ask-chatbot` tool. The LLM fronts the call and asks the bot when your prompt says to.

**🔀 Proxies:** `OPENAI_BASE_URL` and `ANTHROPIC_BASE_URL` default to the public APIs. Point them at a proxy such as LiteLLM and put its virtual key in the matching API key.

**⚠️ Breaking change:** `POST /conversation` no longer takes `role`; every message is a user prompt.

**🧪 Testing:**
- `npm test` - Run full test suite (285 tests)
- `npm run typecheck` - Type-check `src/**` and test files
- `npm run test:watch` - Watch mode
- `npm run test:ui` - Interactive UI
- `npm run test:coverage` - Coverage report

See the [CHANGELOG](./CHANGELOG.md#release-v4150) for details, and "Selecting the Response Service" below.

## Release v4.14.0 - Transport / ResponseService Separation

The transport (`ConversationRelaySession`) owns the ConversationRelay protocol; the ResponseService owns the conversation content: call events through `handleEvent()`, contexts loaded by the service, and tools that request call actions instead of building frames. Full notes in the [CHANGELOG](./CHANGELOG.md#release-v4140).

## Release v4.13.0 - Outbound Readiness + Automatic Language Detection

Twilio signature validation, an authenticated and rate-limited `/outboundCall`, automatic caller-language detection, graceful live-agent handoff, and the outbound speech and listen-mode fixes. Full notes in the [CHANGELOG](./CHANGELOG.md#release-v4130).

## Prerequisites

- Node.js ≥ v20 (required by `twilio` v6)
- pnpm (or npm)
- ngrok
- TypeScript (installed as a dev dependency; no global install needed)

## Server

### Project Structure

```
.
├── server/                # WebSocket server for conversation relay
│   ├── .env.example      # Example environment configuration
│   ├── package.json      # Server dependencies and scripts
│   ├── tsconfig.json     # TypeScript configuration
│   ├── assets/
│   │   ├── defaultContext.md    # Default LLM system prompt (markdown)
│   │   ├── serverConfig.json    # TwiML config, silence detection, listen mode
│   │   └── <key>.md             # Your own contexts (git-ignored), chosen by contextKey
│   ├── public/
│   │   ├── latency.html     # Low-latency explainer and controls (v4.low-latency)
│   │   └── media/           # hold.wav, played while the LLM thinks
│   └── src/
│       ├── server.ts                    # Express + WebSocket entrypoint
│       ├── config/
│       │   └── ServerConfig.ts          # Centralised env + config (v4.10)
│       ├── latency/                     # Acknowledgement matcher, coherence, /latency routes (v4.low-latency)
│       ├── interfaces/                  # Type definitions (.d.ts)
│       │   ├── ConversationRelay.d.ts   # Re-exports + TwiML types + SessionData
│       │   ├── ResponseService.d.ts     # ResponseService + ResponseHandler interfaces
│       │   ├── AssetLoader.d.ts
│       │   └── CachedAssetsService.d.ts
│       ├── services/
│       │   ├── ConversationRelaySession.ts  # Per-WebSocket session (v4.12)
│       │   ├── OpenAIResponseService.ts     # OpenAI Responses API + ToolRegistry
│       │   ├── CachedAssetsService.ts       # Context cache + server config (v4.12 slim)
│       │   ├── FileAssetLoader.ts           # Load assets from disk
│       │   ├── SilenceHandler.ts            # Progressive-timeout silence detection (v4.12)
│       │   └── TwilioService.ts             # TwiML + outbound + status callback
│       ├── tools/                       # CR tools (v4.12: defineTool + ToolRegistry)
│       │   ├── define-tool.ts           # defineTool() factory
│       │   ├── tool-registry.ts         # ToolRegistry class
│       │   ├── index.ts                 # buildDefaultRegistry() — startup wiring
│       │   ├── end-call.ts
│       │   ├── live-agent-handoff.ts
│       │   ├── send-dtmf.ts
│       │   ├── send-sms.ts              # Factory: createSendSMSTool(config)
│       │   ├── play-media.ts
│       │   ├── switch-language.ts
│       │   ├── set-listen-mode.ts
│       │   ├── set-silence-detection.ts
│       │   └── change-context.ts        # Factory: createChangeContextTool(cache)
│       ├── types/
│       │   └── crelay.ts                # Zod schemas for CR wire frames + SDK drift guards
│       └── utils/
│           └── logger.ts
```

The server handles WebSocket connections and manages conversation relay functionality. It includes GPT service integration for natural language processing and Twilio integration for voice call handling.

### Running the Server

1. Navigate to the server directory:
```bash
cd server
```

2. Install dependencies:
```bash
# Using pnpm (recommended)
pnpm install

# Or using npm
npm install
```

3. For development, start the development server:
```bash
# Using pnpm
pnpm dev

# Or using npm
npm run dev
```

For production, build and start the server:
```bash
# Using pnpm
pnpm build
pnpm start

# Or using npm
npm run build
npm start
```

4. Ensure the server is running on port 3007 (or configured port in `.env`).

**Note:** If the configured port is already in use, the server will automatically retry on the next available port (e.g., 3002, 3003, etc.). This allows running multiple server instances simultaneously for testing and development.

5. Optionally, expose the server using ngrok:
```bash
ngrok http --domain server-yourdomain.ngrok.dev 3007
```

### How It Works

1. **Initialization**: At setup the clock waits for the welcome greeting to finish; it starts on the greeting's `agentSpeaking` `off`.

2. **Message Tracking** (v4.16.5: silence is counted from the end of the agent's speech, not from the caller's prompt):
   - A `prompt` stops the clock, so it never runs while the LLM or a tool is working
   - The reply's `last: true` (after any running tools finish) readies the clock; Twilio's next `agentSpeaking` `off` starts it. This needs speaker events, which SCR's TwiML adds to `events` whenever silence detection is on (v4.16.6)
   - No speaker events on the call (TwiML from another app without `events="speaker-events"`): the clock starts when the reply is sent, so a reply that takes longer than `secondsThreshold` to speak gets a reminder while still playing
   - `interrupt` and `dtmf` restart the clock and the reminder count
   - Other `info` frames are ignored. A reminder's own speech doesn't restart the clock, so the call still ends after the last reminder

3. **Response Sequence** (configured in `serverConfig.json` under `ConversationRelay.SilenceDetection`):
   - After `secondsThreshold` seconds of silence: sends the next reminder from the `messages` array (e.g. "Still there?")
   - After all reminders have fired and silence persists: ends the call with `reasonCode: 'unresponsive'`
   - v4.12: the handler uses a progressive `setTimeout` chain (not per-second polling), so it's idle between breaches

4. **Cleanup**: The session stops its silence handler and clears all per-call state when the WebSocket closes.

## Twilio Configuration

### Twilio Phone Number Configuration

1. Configure your Twilio phone number to point to the "connectConversationRelay" endpoint:
   - Go to your Twilio Console > Phone Numbers > Active Numbers
   - Select your phone number
   - Under "Voice & Fax" > "A Call Comes In"
   - Set it to "Webhook" and enter:
     ```
     https://server-yourdomain.ngrok.dev/connectConversationRelay
     ```
   - Method: HTTP POST

### TwiML Configuration

The server **dynamically generates TwiML** from `server/assets/serverConfig.json`. Instead of hardcoded values, all conversation relay parameters are loaded from that configuration:

```typescript
// TwiML is generated dynamically from serverConfig.json
const config = await this.getConversationRelayConfig(); // Loads from serverConfig.json
const languages = await this.getLanguages(); // Loads language settings

const conversationRelay = connect.conversationRelay({
    url: `wss://${serverBaseUrl}/conversation-relay`,
    transcriptionProvider: config.transcriptionProvider,  // From serverConfig.json
    speechModel: config.speechModel,                      // From serverConfig.json
    interruptible: config.interruptible,                  // From serverConfig.json
    ttsProvider: config.ttsProvider,                      // From serverConfig.json
    voice: config.voice,                                  // From serverConfig.json
    dtmfDetection: config.dtmfDetection,                  // From serverConfig.json
    welcomeGreeting: config.welcomeGreeting               // From serverConfig.json
});
```

**Configuration Management:**
- **Source**: Configuration loaded from `serverConfig.json` at startup
- **Language Support**: Languages array nested in `ConversationRelay.Configuration.languages[]`
- **Enhanced Properties**: Full Twilio ConversationRelay TwiML properties supported

### Twilio Edge Locations (Optional)

Twilio Edge Locations allow you to route API calls through specific data centers for improved latency and performance. This is particularly useful when your infrastructure or users are located in specific geographic regions.

**Configuration:**

Add these optional environment variables to your `.env` file:

```bash
TWILIO_EDGE=sydney      # Edge location (e.g., sydney, dublin, ashburn)
TWILIO_REGION=au1       # Region code (e.g., au1, ie1, us1)
```

**Available Edge Locations:**

| Location | Edge Value | Region Value | Hostname |
|----------|------------|--------------|----------|
| Sydney (Australia) | `sydney` | `au1` | `api.sydney.au1.twilio.com` |
| Dublin (Ireland) | `dublin` | `ie1` | `api.dublin.ie1.twilio.com` |
| Ashburn (US East) | `ashburn` | `us1` | `api.ashburn.us1.twilio.com` |

**Important Notes:**
- Both `TWILIO_EDGE` and `TWILIO_REGION` must be specified together
- If not configured, the system defaults to Twilio's global low-latency routing
- Edge routing applies to all Twilio API calls (voice, SMS, etc.)

**When to Use:**
- Your infrastructure is deployed in a specific region (e.g., hosting in Australia)
- You need predictable IP address ranges for firewall configuration
- You want to optimize latency for users in a particular geographic area

### WebSocket Connection Flow

1. When a call is received, Twilio initiates a WebSocket connection to `wss://server-yourdomain.ngrok.dev/conversation-relay`
2. The server receives a 'setup' message containing call details and custom parameters
3. The server creates service instances and begins processing incoming messages
4. Each WebSocket connection maintains its own isolated session in a wsSessionsMap

## OpenAI Context Configuration

Contexts are loaded from local files in `server/assets/`:

### Asset Loading Approaches

**File-Based Loading (`"assetLoaderType": "file"`, the only supported loader):**
- **Contexts**: `server/assets/<key>.md`, read on first use by `ContextStore` (not by the asset loader)
- **Server config**: `server/assets/serverConfig.json`, read at startup

### Context Documents

Context documents are `.md` files in `server/assets/`, keyed by filename. They apply to both `RESPONSE_SERVICE_TYPE=openai` and `anthropic`. Only `defaultContext.md` ships (and is committed); contexts you add are git-ignored on purpose, so your own prompts stay local. Contexts are cached after the first read, so restart the server after editing one.

**Context Structure:**
- **AI Assistant Persona** - Define the AI's role and personality
- **Conversation Guidelines** - Set tone, style, and behavior rules
- **Response Formatting** - Specify how responses should be structured
- **Process Instructions** - Detail specific conversation flows and steps
- **Domain Knowledge** - Include relevant business context and rules

**Key Sections to Configure:**
1. **Objective** - Define the AI's primary role and tasks
2. **Style Guardrails** - Set conversation tone and behavior boundaries
3. **Response Guidelines** - Specify formatting and delivery requirements
4. **Instructions** - Detail specific process steps and workflows

### Tools (v4.12: in-code registry)

Tools are defined in code under `server/src/tools/` using the `defineTool({ name, description, parameters, handler })` factory. The `defaultToolManifest.json` / `legs/*/toolManifest.json` files have been removed — schema (what OpenAI sees) and handler (what runs) are now co-located in each tool file. `buildDefaultRegistry(config, contexts)` in `server/src/tools/index.ts` registers all tools once at startup, and the same `ToolRegistry` is handed to every `OpenAIResponseService`. Tools belong to the ResponseService, not the transport: a handler receives `(args, ctx)`, where `ctx` is the service's `ToolContext` (currently `changeContext(context, summary)`), never the session. Tools affect the call only through the `action` they return.

Tools are split by what they touch:
- `server/src/tools/cr/` — call-control tools. Each only *requests* a call action (`endCall`, `sendDigits`, `play`, `language`, `listenMode`, `silence`); `ConversationRelaySession` owns what the action means on the wire (which frame, and that `endCall` waits for the farewell). No tool builds a CR frame.
- `server/src/tools/llm/` — tools that don't act on the call itself (`send-sms`, `change-context`, `ask-chatbot`). `ask-chatbot` returns a `say` action: the transport speaks the chatbot's reply to the caller word for word and the service skips the follow-up generation.

Any other ResponseService uses the same actions: it passes `toolData.action` to `toolResult` and gets back an `ActionOutcome`.

**Available Tools (10 tool files; 8 registered by default, 2 conditional):**
1. `end-call` — Gracefully terminates the current call
2. `live-agent-handoff` — Transfers the call to a human agent
3. `send-dtmf` — Sends DTMF tones during the call
4. `send-sms` — Sends SMS messages during the call (factory: captures `ServerConfig`)
5. `switch-language` — Changes TTS and/or transcription languages
6. `play-media` — Plays audio media from URLs
7. `set-listen-mode` — Toggles outbound text/play/language suppression for listen-only mode
8. `set-silence-detection` — Enables/disables the silence reminder timer mid-call
9. `change-context` — Switches the LLM's system prompt mid-call (factory: captures `ContextStore`; applies via `ctx.changeContext`). Its `newContext` enum and description are built at startup from the context files in `server/assets/` (including `defaultContext`), and the tool is registered only when there is at least one context besides `defaultContext`. Add a context file and restart to make it switchable.
10. `ask-chatbot` — Puts a question to your existing chatbot over HTTP (factory: captures `ServerConfig`). Registered only when `HTTP_BOT_URL` is set; see [Chatbot as a tool](#chatbot-as-a-tool).

**Adding a new tool:**
1. Create `server/src/tools/cr/my-tool.ts` (acts on the call) or `server/src/tools/llm/my-tool.ts` that exports a `defineTool({...})` record (or a factory returning one, if it needs DI).
2. Add one `.register(myTool)` line in `server/src/tools/index.ts`.

No JSON editing, no filename/manifest-name coupling. Type parameters on `defineTool<TArgs, TResult>` tie the handler's args type to the declared schema — a mismatch fails at compile time.

**Tool-result conventions:** handlers return `{ success, message }` plus:
- `action` (optional) — a `CallAction` the transport applies: `endCall {handoffData?}` (deferred until after the farewell; the only action that ends the call), `sendDigits {digits}`, `play {source, loop?, …}`, `language {ttsLanguage?, transcriptionLanguage?}`, `listenMode {enabled}`, `silence {enabled}`. Invalid actions are dropped by the transport's frame validation. `language` codes are resolved against the call's declared `<Language>`s (`en-GB` → `en-AU`; no match → dropped), and an applied switch stops automatic language detection for the rest of the call. The transport returns an `ActionOutcome {applied, terminal, spoken?, detail?}` from `toolResult`; both `OpenAIResponseService` and `AnthropicResponseService` put that in the tool output so the model hears what really happened, use `terminal` to skip a second farewell, and use `spoken` (the transport already said the tool's answer, as with `say`) to skip the follow-up generation.
- Any other fields — passed back to the LLM as the function-call output.

### Language Switching Example

The system supports dynamic language switching during active calls using the `switch-language` tool. Users can request language changes naturally, and the system will immediately switch both text-to-speech and speech-to-text languages.

**Example Conversation Flow:**
```
User: "Can you switch to Australian English?"

System Processing:
[SwitchLanguage] Switch language function called with arguments: {
  "ttsLanguage": "en-AU",
  "transcriptionLanguage": "en-AU"
}

[Conversation Relay] Sending immediate message: {
  "type": "language",
  "ttsLanguage": "en-AU",
  "transcriptionLanguage": "en-AU"
}

AI Response: "No worries, I've switched to Australian English now.
Is there something specific you'd like to know about how the system works,
or do you want a general walk-through?"
```

**Supported Language Configurations:**
- **en-AU**: Australian English with ElevenLabs voice `IKne3meq5aSn9XLyUdCD`
- **en-US**: US English with ElevenLabs voice `tnSpp4vdxKPjI9w0GnoV`

**Technical Implementation:**
- Language switching uses Twilio's `SwitchLanguageMessage` WebSocket message type
- Changes are applied immediately without call interruption
- Both TTS (text-to-speech) and transcription languages are updated simultaneously
- System maintains conversation context across language switches

### Dynamic Context Loading

A call picks its context in one of three ways:

1. **Starting context, every call**: `AssetLoader.initialContext` in `server/assets/serverConfig.json` names the context calls start on (shipped: `"defaultContext"`). The file must exist, or the server will not start. Inbound calls (Twilio's voice webhook to `/connectConversationRelay`) carry no `contextKey`, so they always start here; choosing one per phone number is not supported.
2. **Per call**: `contextKey` as a call parameter. For outbound calls, put it in `properties` of `POST /outboundCall`; it reaches the session as `customParameters.contextKey`.
3. **Mid-call**: `POST /updateResponseService` with `{ callSid, contextKey }`, or the model calls the `change-context` tool.
A per-call `contextKey` overrides the starting context. An unknown key at setup falls back to the starting context.

**Per-Call Configuration:**
```typescript
// WebSocket setup message with custom configuration
{
  "type": "setup",
  "customParameters": {
    "contextKey": "customerServiceContext"
  }
}
```

**Runtime Configuration Updates:**
```bash
# Swap the system prompt for an active call
curl -X POST '/updateResponseService' \
  --data '{
    "callSid": "CA1234...",
    "contextKey": "escalationContext"
  }'
```

> Note: `manifestKey` is accepted by `/updateResponseService` for backward compatibility but is ignored. Tools in v4.12 are registered once in code (all-tools-all-legs); the registry is not swapped mid-call.

### Quick Start Configuration Examples

**Initial Setup (Automatic):**
```bash
# 1. Start the server (automatically creates defaults)
npm run dev

# 2. Make a test call (calls use defaultContext.md unless a contextKey picks another)
# No additional setup required!
```

**Adding a Custom Context:**

1. Drop a new `<key>.md` file into `server/assets/` (key: `A-Z a-z 0-9 _ -`). It is read on first use by `ContextStore` and then cached, so restart the server after editing it. It works with both `openai` and `anthropic`. Context files other than `defaultContext.md` are git-ignored on purpose.
2. Select it as described under [Dynamic Context Loading](#dynamic-context-loading). After a restart it also becomes a target of the `change-context` tool.

**Configuration Examples by Use Case:**

**Context Keys:**
- `defaultContext` - General purpose conversation (the only one shipped)
- Any other key is a file you add yourself, for example `customerServiceContext.md`, `salesContext.md` or `technicalSupportContext.md`. The names used in the examples in this README are illustrations, not files in the repo.

## Environment Configuration

### Environment-Specific Configuration (v4.9.8)

The server supports environment-specific `.env` files using NODE_ENV-based selection for clean separation between development and production configurations.

**Environment Files:**
- `.env.dev` - Development configuration (local development, ngrok URLs, dev API keys)
- `.env.prod` - Production configuration (production URLs, production credentials)
- `.env` - Fallback configuration (backward compatibility, CI/CD)

**Usage:**
```bash
# Development mode (uses .env.dev)
pnpm dev

# Production mode (uses .env.prod)
pnpm build
pnpm start:prod

# Fallback mode (uses .env)
pnpm start
```

**How It Works:**
- Development script sets `NODE_ENV=dev` → loads `.env.dev`
- Production script sets `NODE_ENV=prod` → loads `.env.prod`
- No NODE_ENV → falls back to `.env`

**Benefits:**
- No manual env file swapping between environments
- Clear separation of dev/prod configurations
- Reduced risk of using wrong credentials
- Validated environment variables on startup

### Environment Variables

Create environment files (`.env.dev`, `.env.prod`, or `.env`) in the server directory with the following variables:

```bash
# Server Configuration
PORT=3007                                    # Server port number
SERVER_BASE_URL=your_server_url              # Base URL for your server (e.g., ngrok URL)

# OpenAI Configuration
OPENAI_API_KEY=your_openai_api_key          # OpenAI API key for GPT integration
OPENAI_MODEL=gpt-4o                         # OpenAI model to use for conversations

# Twilio Configuration (required for voice services)
ACCOUNT_SID=your_twilio_account_sid         # Twilio Account SID for voice operations
AUTH_TOKEN=your_twilio_auth_token           # Twilio Auth Token for authentication
API_KEY=your_twilio_api_key                 # Twilio API Key for enhanced authentication
API_SECRET=your_twilio_api_secret           # Twilio API Secret for enhanced authentication
FROM_NUMBER=your_twilio_phone_number        # Twilio phone number for calls/SMS
```

**Validation:**
The server validates all required environment variables on startup:
- `SERVER_BASE_URL`, `ACCOUNT_SID`, `AUTH_TOKEN`, `FROM_NUMBER`
- The key for the selected response service (see below): `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `HTTP_BOT_URL`

If any required variables are missing, the server will fail fast with a clear error message listing all missing variables.

### Selecting the Response Service

`RESPONSE_SERVICE_TYPE` chooses what produces the replies. It applies to both the voice WebSocket and `/conversation`, and an unknown value fails at startup.

| `RESPONSE_SERVICE_TYPE` | Backend | Requires |
|---|---|---|
| `openai` (default) | OpenAI Responses API | `OPENAI_API_KEY`, optional `OPENAI_MODEL` |
| `anthropic` | Anthropic Messages API (Claude) | `ANTHROPIC_API_KEY` |
| `http` | An existing chatbot over HTTP (no LLM) | `HTTP_BOT_URL` |

```bash
RESPONSE_SERVICE_TYPE=anthropic
ANTHROPIC_API_KEY=your_anthropic_api_key
ANTHROPIC_MODEL=claude-sonnet-5-5           # claude-haiku-5-5 for lower latency/cost
ANTHROPIC_MAX_TOKENS=1024                   # Per-reply cap; voice replies are short
ANTHROPIC_EFFORT=low                        # low | medium | high; lower = faster first token
```

Both services use the same tools, contexts and call handling. With `anthropic` the system prompt is prompt-cached, so a long context pays off after the first turn.

**HTTP bot (`RESPONSE_SERVICE_TYPE=http`)** speaks the replies of an existing chatbot instead of an LLM's. No OpenAI key is needed. SCR owns no prompt or tools in this mode; the bot keeps its own state, keyed by `sessionId` (the call SID).

```bash
RESPONSE_SERVICE_TYPE=http
HTTP_BOT_URL=https://bot.example.com/chat   # required
HTTP_BOT_AUTH_HEADER=Authorization          # optional header name (default Authorization)
HTTP_BOT_API_KEY=                           # optional header value, e.g. "Bearer abc123"
HTTP_BOT_TIMEOUT_MS=8000                    # per-request timeout
HTTP_BOT_ERROR_MESSAGE=Sorry, I'm having trouble right now. Please try again.
```

For each thing the caller says, SCR sends `POST HTTP_BOT_URL` with `{ "sessionId": "CA123...", "text": "..." }` and speaks the `{ "text": "..." }` reply (a `text/plain` body also works). The wire format lives in `server/src/services/HttpBotService.ts` (`buildRequest` / `parseReply`); edit it to match your bot. If the caller interrupts, the request is abandoned and a late reply is not spoken. On a timeout, non-2xx or unusable reply, `HTTP_BOT_ERROR_MESSAGE` is spoken; there are no retries. The bot cannot end the call or send digits. To try it locally, run `node server/scripts/echo-bot.mjs` (listens on port 4000) and set `HTTP_BOT_URL=http://localhost:4000/chat`.

### Chatbot as a tool

If you already have a chatbot behind an HTTP endpoint, there are three ways to use it:

| Option | Settings | Who talks |
|---|---|---|
| LLM only | `RESPONSE_SERVICE_TYPE=openai` or `anthropic`, no `HTTP_BOT_URL` | The LLM answers from its prompt and tools. |
| LLM + `ask-chatbot` tool | `RESPONSE_SERVICE_TYPE=openai` or `anthropic`, `HTTP_BOT_URL=...` | The LLM runs the call and asks the chatbot when the caller needs something it answers, then the chatbot's reply is spoken to the caller word for word. |
| Raw chatbot | `RESPONSE_SERVICE_TYPE=http` | No LLM: every caller utterance goes to the chatbot and its reply is spoken as is. |

Whenever `HTTP_BOT_URL` is set, the LLM gets an `ask-chatbot` tool (`{ message }`). It reuses the `HTTP_BOT_*` settings and the wire format in `server/src/services/HttpBotService.ts` (`buildRequest` / `parseReply`); there are no new bot settings. Each call is its own bot conversation: the bot receives the call SID as `sessionId` (a random id for `/conversation`). The bot's reply is spoken to the caller exactly as written (a `say` call action), so the LLM only adds a short filler before it. If the bot times out or returns an error, the tool tells the LLM to apologise and offer a transfer; it never ends the call. Your prompt decides when the LLM uses it, so say in the context what the chatbot is for. With `RESPONSE_SERVICE_TYPE=http` the tool is irrelevant: that service has no LLM. The bot request is not cancelled on barge-in.

### Required Twilio Services

The system requires the following Twilio services to be enabled in your account:
- **Voice** - For handling phone calls and conversation relay
- **SMS** (optional) - For send-sms tool functionality

## Asset Loading System

Two kinds of asset, owned by different layers:

- **Server config** — `server/assets/serverConfig.json`. Loaded at startup by
  `CachedAssetsService` (via `FileAssetLoader`) for the ConversationRelay side:
  TwiML attributes, `<Language>`s, silence detection and listen mode.
- **Contexts (LLM prompts)** — `server/assets/<key>.md`. SCR does **not** load
  these. Only a ResponseService that owns its prompt reads them, through
  `ContextStore`, on first use (then cached until restart):
  - `OpenAIResponseService` and `AnthropicResponseService` use the context named by
    `AssetLoader.initialContext` (`defaultContext.md` unless changed), or the file named by `customParameters.contextKey` on the call's setup.

```json
{
  "AssetLoader": {
    "assetLoaderType": "file",
    "initialContext": "defaultContext"
  }
}
```

`"file"` is the only supported loader (Twilio Sync loading was removed); any
other value fails at startup.

Context keys must be plain names (`A-Z a-z 0-9 _ -`) and map to
`server/assets/<key>.md`.

### Dynamic Configuration Loading

**WebSocket Setup with Custom Keys:**
```json
{
  "type": "setup",
  "customParameters": {
    "contextKey": "customerServiceContext"
  }
}
```

**API-Based Configuration Updates:**
```bash
# Update context for active call
curl -X POST 'https://your-server/updateResponseService' \
  --header 'Content-Type: application/json' \
  --data-raw '{
    "callSid": "CA1234...",
    "contextKey": "newContext"
  }'
```

## Silence Detection Configuration

Version 4.4.3 introduces a comprehensive silence detection configuration system that eliminates hardcoded values and provides maximum flexibility for customizing silence handling behavior.

### Configuration Structure

Silence detection is configured through the `ConversationRelay.SilenceDetection` object in `serverConfig.json`:

```json
{
  "ConversationRelay": {
    "SilenceDetection": {
      "enabled": false,
      "secondsThreshold": 20,
      "messages": [
        "Still there?",
        "Just checking you are still there?",
        "Hello? Are you still on the line?"
      ]
    }
  },
  "AssetLoader": {
    "assetLoaderType": "file"
  }
}
```

### Configuration Properties

- **`enabled`** (boolean): Controls whether silence detection is active
  - `true`: Silence detection operates normally
  - `false`: No silence monitoring or timeout messages

- **`secondsThreshold`** (number): Seconds of silence before triggering response
  - Required: with `enabled: true` and no positive value, silence detection is off (an error is logged)
  - Configurable based on conversation type and user expectations

- **`messages`** (array): Progressive reminder messages sent to user
  - Array-based progression: System iterates through messages in order
  - Flexible count: Add or remove messages without code changes
  - Call termination: When all messages are exhausted, the call ends gracefully

### How Silence Detection Works

1. **Silence Monitoring**: System tracks time since the agent stopped speaking (Twilio `agentSpeaking` `off`), or since the caller's last `interrupt`/`dtmf`
2. **Message Progression**: When threshold exceeded, sends first message from array
3. **Escalation**: Subsequent silence periods trigger next messages in sequence
4. **Conversation Reset**: Valid user responses reset message index to beginning
5. **Call Termination**: After all messages exhausted, call ends with "unresponsive" reason

**Who owns what:** the policy — when to remind, how many reminders, when to end —
belongs to ConversationRelay (`ConversationRelaySession`) and applies whichever
ResponseService is active. Only the *wording* may come from the service, via the
optional `silenceReminder(count)`; if it returns nothing, or doesn't answer within
1.5s, the configured `messages[count-1]` is spoken. A service can reword a
reminder but cannot skip it or change when the call ends. `OpenAIResponseService`
uses the configured messages.

### Dynamic Silence Detection Control (v4.9.7)

Version 4.9.7 introduces runtime control of silence detection, allowing the LLM to enable or disable silence monitoring during active calls. This is particularly useful for scenarios where the caller may not speak for extended periods.

**Key Features:**
- **Runtime Control**: Enable/disable silence detection during active calls using the `set-silence-detection` tool
- **Flag-Based Design**: Timer continues running but checks an enabled flag before taking action
- **Tool-Driven Architecture**: Uses the existing outgoingMessage pattern for clean service communication
- **No Service Coupling**: Avoids dependency injection between services

**Common Use Cases:**
- **Payment Processing**: Disable silence detection while collecting card information via DTMF
- **Document Lookup**: Disable monitoring when caller is searching for documents or information
- **IVR Navigation**: Disable during automated phone tree navigation
- **Form Input**: Disable when caller is entering multiple pieces of information

**How It Works:**
1. **Continuous Timer**: The silence timer runs continuously throughout the call (checking every 1 second)
2. **Flag Check**: Before triggering any silence messages, the timer checks if silence detection is enabled
3. **Early Return**: If disabled (`enabled: false`), the timer returns immediately without taking action
4. **Tool Control**: The LLM can call `set-silence-detection` tool to dynamically toggle the enabled flag
5. **Service Communication**: Tool returns an `outgoingMessage` with type `setSilenceDetection` that routes through OpenAIResponseService to ConversationRelayService

**Technical Implementation:**
```typescript
// In SilenceHandler.ts - Timer checks enabled flag
setInterval(() => {
    if (!this.enabled) return; // Skip if disabled
    // ... normal silence detection logic
}, 1000);

// Tool response format
{
    success: true,
    message: "Silence detection enabled",
    outgoingMessage: {
        type: 'setSilenceDetection',
        enabled: true
    }
}

// ConversationRelayService routes the message
case "setSilenceDetection":
    if (this.silenceHandler) {
        this.silenceHandler.set(silenceMsg.enabled);
    }
    break;
```

**Using the set-silence-detection Tool:**
```json
{
  "type": "function",
  "name": "set-silence-detection",
  "description": "Enables or disables silence detection monitoring during the call. Use this to temporarily disable silence detection during activities where the caller may not speak for extended periods (e.g., entering payment information, looking up documents).",
  "parameters": {
    "type": "object",
    "properties": {
      "enabled": {
        "type": "boolean",
        "description": "Set to true to enable silence detection, false to disable it"
      }
    },
    "required": ["enabled"]
  }
}
```

**Example Conversation Flow:**
```
AI: "I'll need your credit card number. Please enter it now."
[AI calls set-silence-detection tool with enabled: false]
[Caller enters digits via DTMF - no silence warnings triggered]
AI: "Thank you, I've received your card number. Now please enter the security code."
[Caller continues entering data without silence interruptions]
AI: "Perfect, your payment is processing."
[AI calls set-silence-detection tool with enabled: true]
[Silence detection resumes normal operation]
```

**Benefits:**
- **Better User Experience**: No interruptions during legitimate silence periods
- **Flexible Control**: LLM decides when silence detection is appropriate
- **Simple Implementation**: Flag-based design avoids complex timer management
- **Type-Safe**: Proper TypeScript interfaces throughout the message routing chain

### Configuration Examples

**Development/Testing Configuration:**
```json
"silenceDetection": {
  "enabled": true,
  "secondsThreshold": 5,
  "messages": ["Quick test - still there?"]
}
```

**Customer Service Configuration:**
```json
"silenceDetection": {
  "enabled": true,
  "secondsThreshold": 30,
  "messages": [
    "I'm sorry, I didn't catch that. Are you still there?",
    "Hello? Can you hear me?",
    "We seem to have lost connection. I'll end this call now."
  ]
}
```

**No Timeout Configuration:**
```json
"silenceDetection": {
  "enabled": false,
  "secondsThreshold": 20,
  "messages": []
}
```

### Benefits of Enhanced Configuration

- **No Code Changes**: Modify thresholds and messages through JSON configuration
- **A/B Testing**: Easy testing of different message strategies and timing
- **Environment-Specific**: Different configurations for development, staging, production
- **User Experience**: Customizable messaging tailored to specific use cases
- **Type Safety**: Full TypeScript support with compile-time validation

## Listen Mode Configuration

Version 4.5.0 introduces Listen Mode, a powerful feature that enables automated operations by suppressing text responses while maintaining full tool execution capability. This is particularly useful for automated tasks, IVR navigation, and background data collection.

### Configuration Structure

Listen mode is configured through the `Server.ListenMode` object in `serverConfig.json`:

```json
{
  "ConversationRelay": {
    "Configuration": {},
    "Languages": []
  },
  "AssetLoader": {
    "assetLoaderType": "file"
  },
  "Server": {
    "ListenMode": {
      "enabled": true
    }
  }
}
```

### Configuration Properties

- **`enabled`** (boolean): Controls whether listen mode is active
  - `true`: Text responses are suppressed, only tool execution occurs
  - `false`: Normal text responses are generated (default behavior)

### How Listen Mode Works

1. **Silent Operation**: When enabled, the system processes audio transcription and executes tools but suppresses all text-to-speech responses
2. **Tool Execution Preserved**: All tool functionality remains fully operational (DTMF sending, SMS, call control, etc.)
3. **Audio Processing**: System continues to transcribe and process incoming audio normally
4. **Early Break Processing**: Efficient implementation using early break patterns to skip text response generation

### Dynamic Control

Listen mode can be controlled dynamically during active conversations using the `set-listen-mode` tool:

```json
{
  "type": "function",
  "name": "set-listen-mode",
  "description": "Enable/disable listen mode to control text response generation",
  "parameters": {
    "type": "object",
    "properties": {
      "enabled": {
        "type": "boolean",
        "description": "True for listen-only operation, false for normal responses"
      }
    },
    "required": ["enabled"]
  }
}
```

### Usage Examples

**Enable Listen Mode for Automated Operations:**
```javascript
// During a call, enable silent mode
toolCall('set-listen-mode', { enabled: true });
// System now operates silently, executing tools without speaking
```

**Disable Listen Mode for Interactive Conversation:**
```javascript
// Switch back to normal interactive mode
toolCall('set-listen-mode', { enabled: false });
// System resumes normal text responses
```

### Common Use Cases

#### Automated IVR Navigation
- **Silent Navigation**: Navigate phone tree systems without generating speech responses
- **DTMF Control**: Send touch-tone signals while remaining silent
- **Data Collection**: Document navigation paths and menu options
- **Terminal Detection**: Automatically detect and handle end conditions

#### Background Processing
- **Automated Testing**: Run conversation flow tests without audio output
- **Data Mining**: Collect information while operating silently
- **System Monitoring**: Monitor call flows without user-facing responses

#### Development and Testing
- **Debug Mode**: Test tool execution without generating responses
- **Performance Testing**: Measure tool execution performance without TTS overhead
- **Integration Testing**: Validate tool functionality in isolated mode

### Technical Implementation

Listen mode integrates seamlessly with the existing architecture:

- **CachedAssetsService**: Loads listen mode configuration from `serverConfig.json`
- **OpenAIResponseService**: Implements early break pattern to skip text processing
- **Tool Integration**: All tools continue to function normally in listen mode
- **Runtime Control**: Dynamic switching through standard tool calling patterns

### Benefits

#### Performance
- **Reduced Processing**: Skip unnecessary text generation for automated tasks
- **Lower Bandwidth**: No text transmission when operating silently
- **Faster Execution**: Optimized processing flow for automated operations

#### Flexibility
- **Runtime Control**: Switch between silent and interactive modes during calls
- **Configuration Driven**: Control behavior through simple boolean configuration
- **Tool Preservation**: Maintain full tool functionality while suppressing responses

#### Developer Experience
- **Simple Configuration**: Single boolean parameter controls entire feature
- **Standard Integration**: Uses existing tool calling patterns for control
- **Type Safety**: Full TypeScript support with proper interface definitions

This listen mode system provides a comprehensive solution for automated operations while maintaining the full power and flexibility of the conversation relay system.

## Fly.io Deployment

To deploy the server to Fly.io:

1. Navigate to the server directory:
```bash
cd server
```

2. For new deployments, use the `--no-deploy` option:
```bash
fly launch --no-deploy
```

Take note of the server URL under app = 'XXXXXX' and update your .env file accordingly.

```
SERVER_BASE_URL=XXXXXX.fly.dev
```

3. Ensure your `fly.toml` file has the correct port configuration, aligned with your .env PORT variable:
```toml
[http]
  internal_port = 3007
```

4. Add the volume mount configuration:
```toml
[mounts]
  source = "assets"
  destination = "/assets"
```

5. Import your environment variables as secrets:
```bash
fly secrets import < .env
```

6. Deploy your application:
```bash
fly deploy
```

## Dependencies

### Server Dependencies
- express - Web application framework
- express-ws - WebSocket support for Express
- openai - OpenAI API client for GPT integration
- dotenv - Environment configuration
- winston - Logging framework
- uuid - Unique identifier generation

### Server Tools

The server includes several built-in tools for call management:

1. `end-call` - Gracefully terminates the current call
2. `live-agent-handoff` - Transfers the call to a human agent  
3. `send-dtmf` - Sends DTMF tones during the call
4. `send-sms` - Sends SMS messages during the call
5. `switch-language` - Changes TTS and/or transcription languages
6. `play-media` - Plays audio media from URLs

## Conversation Endpoint (Messaging/Chat)

The `/conversation` endpoint provides a simple HTTP POST interface for messaging and chat applications, enabling the same backend Response Service to be used for both voice (Conversation Relay) and text-based conversations.

**🎯 Key Features:**
- **Unified Architecture**: Same OpenAIResponseService powers both voice and text conversations
- **HTTP POST Interface**: Simple JSON request/response for messaging applications
- **Session Management**: Stateful conversations with automatic GUID-based session tracking
- **Shared Configuration**: Same contexts and tools work across both channels
- **Multi-Turn Conversations**: Full conversation history maintained across requests

**✅ Benefits:**
- Build messaging applications without WebSocket complexity
- Test conversation flows using simple HTTP requests
- Deploy same AI logic to multiple communication channels (voice + text)
- Consistent AI behavior across voice calls and text conversations
- Same tool execution (send-sms, etc.) works in both voice and messaging contexts

```
POST /conversation
```

### Request Format

```typescript
interface ConversationRequest {
  sessionId?: string;      // [OPTIONAL] Session ID for continuing conversation
  message: string;         // [REQUIRED] Message to send to OpenAI
}
```

### Response Format

```typescript
interface ConversationResponse {
  success: boolean;
  sessionId: string;       // Session ID for conversation continuity
  response: string;        // OpenAI's response text
  error?: string;          // Error message if request failed
}
```

### Example Usage

```bash
# First message (creates new session)
curl -X POST http://localhost:3000/conversation \
  -H "Content-Type: application/json" \
  -d '{"message": "Hello, I need help"}'

# Follow-up message (uses existing session)
curl -X POST http://localhost:3000/conversation \
  -H "Content-Type: application/json" \
  -d '{
    "sessionId": "550e8400-e29b-41d4-a716-446655440000",
    "message": "Tell me more"
  }'
```

### Architecture

The `/conversation` endpoint shares the same underlying architecture as the `/conversation-relay` WebSocket endpoint:
- **Response service**: the same `RESPONSE_SERVICE_TYPE` service, response generation and tool execution
- **ContextStore and ToolRegistry**: the same contexts and tools
- **Session Independence**: Voice sessions (wsSessionsMap) and messaging sessions (conversationSessionMap) are independent

This unified architecture enables developers to build conversational AI applications that work seamlessly across voice and messaging channels using a single backend service.

### Twilio Function for SMS Integration

To handle incoming SMS messages and forward them to the `/conversation` endpoint, you can create a Twilio Function that acts as a bridge between Twilio's SMS service and your conversation relay server.

**📱 Key Features:**
- **Automatic SMS Routing**: Forwards incoming SMS to the conversation endpoint
- **Session Management**: Uses phone number as session ID for stateful conversations
- **Error Handling**: Graceful fallback messages if server is unavailable
- **Long Message Support**: Handles SMS responses over 1600 characters

#### Twilio Function Code

```javascript
exports.handler = async function(context, event, callback) {
  const twiml = new Twilio.twiml.MessagingResponse();

  try {
    // Extract SMS details
    const fromNumber = event.From;
    const messageBody = event.Body;

    // Use phone number as session ID for stateful conversations
    const sessionId = fromNumber.replace(/[^0-9]/g, ''); // Remove non-numeric chars

    // Your conversation relay server URL
    const serverUrl = context.SERVER_URL || 'https://your-server.com';
    const conversationEndpoint = `${serverUrl}/conversation`;

    // Prepare request payload
    const payload = {
      message: messageBody,
      sessionId: sessionId
    };

    // Make request to conversation endpoint
    const response = await fetch(conversationEndpoint, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json'
      },
      body: JSON.stringify(payload)
    });

    if (!response.ok) {
      throw new Error(`Server returned ${response.status}: ${response.statusText}`);
    }

    const data = await response.json();

    if (data.success && data.response) {
      // Handle long messages by splitting into 1600 char segments
      const maxLength = 1600;
      const responseText = data.response;

      if (responseText.length > maxLength) {
        // Split into multiple messages
        for (let i = 0; i < responseText.length; i += maxLength) {
          twiml.message(responseText.substring(i, i + maxLength));
        }
      } else {
        twiml.message(responseText);
      }
    } else {
      twiml.message('Sorry, I encountered an error processing your message.');
    }

  } catch (error) {
    console.error('Error:', error);
    twiml.message('Sorry, I\'m temporarily unavailable. Please try again later.');
  }

  return callback(null, twiml);
};
```

#### Configuration Steps

1. **Create the Function:**
   - Navigate to Twilio Console → Functions & Assets → Services
   - Create a new Service (e.g., "SMS Conversation Handler")
   - Add a new Function with the code above
   - Set the Function path (e.g., `/sms-handler`)

2. **Add Environment Variables:**
   ```
   SERVER_URL = https://your-server.com
   ```
   Replace with your actual conversation relay server URL.

3. **Deploy the Function:**
   - Click "Deploy All" to make the Function live
   - Copy the Function URL (e.g., `https://your-service-1234.twil.io/sms-handler`)

4. **Configure Your SMS Phone Number:**
   - Go to Phone Numbers → Active Numbers
   - Select your phone number
   - Under "Messaging Configuration"
   - Set "A Message Comes In" to your Function URL
   - Method: HTTP POST

#### How It Works

1. **SMS Received**: User sends SMS to your Twilio phone number
2. **Function Triggered**: Twilio invokes your Function with SMS data
3. **Forward to Server**: Function sends message to `/conversation` endpoint
4. **Session Continuity**: Phone number is used as session ID to maintain conversation context
5. **AI Response**: Server generates response using OpenAI
6. **Reply via SMS**: Function sends AI response back to user via SMS

#### Benefits

- **Unified AI Logic**: Same conversation context and tools work across SMS and voice
- **Stateful Conversations**: Each phone number maintains its own conversation history
- **Automatic Message Splitting**: Long responses are automatically split into multiple SMS
- **Error Resilience**: Graceful handling of server errors with user-friendly messages

#### Testing

Send an SMS to your configured Twilio phone number:

```
User: Hello, what can you help me with?
AI: [Response from your conversation endpoint]

User: Tell me more
AI: [Contextual response based on conversation history]
```

The system maintains conversation context per phone number, enabling natural multi-turn conversations over SMS.

## Outbound Calling

The system supports initiating outbound calls via an API endpoint:

```
POST /outboundCall
```

### Request Format

All properties except `phoneNumber` are passed as Conversation Relay parameters and accessible via `message.customParameters` in the WebSocket session.

```typescript
interface RequestData {
  properties: {
    phoneNumber: string;      // [REQUIRED] Destination phone number in E.164 format (extracted for routing)
    [key: string]: any;       // [OPTIONAL] All other fields passed as Conversation Relay parameters
  }
}
```

**Common Parameters:**
- `callReference` - Unique reference to associate with the call
- `contextKey` - Select specific conversation context for this call
- `manifestKey` - Ignored (tools are registered in code since v4.12)
- Any custom fields - Available in WebSocket session via `message.customParameters`

### Example Usage

```bash
curl -X POST \
  'https://server-yourdomain.ngrok.dev/outboundCall' \
  --header 'Content-Type: application/json' \
  --data-raw '{
    "properties": {
      "phoneNumber": "+1234567890",
      "callReference": "abc123",
      "firstname": "Bob",
      "lastname": "Jones"
    }
  }'
```

---

# Architecture

## Service Architecture

The server uses dependency inversion for multi LLM operators and a clean dependency injection architecture with handler interfaces for service communication.

### Server Services

The server is organized into modular services:

1. **ConversationRelayService** - Manages the core conversation flow and WebSocket communication
2. **OpenAIResponseService** - Implements the ResponseService interface for OpenAI integration
3. **SilenceHandler** - Manages silence detection and response with configurable thresholds
4. **TwilioService** - Manages Twilio-specific functionality and call control operations

### TwilioService Usage Guidelines

The TwilioService follows a specific architectural pattern to maintain clean separation between service-level operations and self-contained LLM tools:

**Use TwilioService when:**
- Making complex API calls that use multiple Twilio services
- Implementation requires non-API level business logic
- Building server endpoints or internal service operations
- **NOT** creating an LLM tool (tools should be self-contained)

**Don't use TwilioService (use direct Twilio API) when:**
- Creating LLM tools in the `src/tools/` directory
- Tools should call the Twilio API directly for self-contained execution
- This ensures tools remain portable and don't depend on service layer coupling
- **Example**: `src/tools/llm/send-sms.ts` uses direct `twilio.messages.create()` call instead of TwilioService

This architectural decision ensures LLM tools remain self-contained and portable, avoiding unnecessary service layer dependencies while complex business logic resides appropriately in the service layer.

### Handler Interfaces

**ResponseHandler** - Handles LLM service responses:
```typescript
export interface ResponseHandler {
    content(response: ContentResponse): void;
    toolResult(toolResult: ToolResultEvent): void;
    error(error: Error): void;
    callSid(callSid: string, responseMessage: any): void;
}
```

**ConversationRelayHandler** - Handles conversation relay events:
```typescript
export interface ConversationRelayHandler {
    outgoingMessage(message: OutgoingMessage): void;
    callSid(callSid: string, responseMessage: any): void;
    silence(message: OutgoingMessage): void;
}
```

### Service Setup

Services use unified handler creation methods:

```typescript
// Create service instances
const responseService = await OpenAIResponseService.create(contextFile, toolManifest);
const conversationRelay = new ConversationRelayService(responseService, sessionData);

// Set up response handler
const responseHandler = {
    content: (response) => { /* handle content */ },
    toolResult: (toolResult) => { /* handle tool results */ },
    error: (error) => { /* handle errors */ },
    callSid: (callSid, responseMessage) => { /* handle call events */ }
};
responseService.createResponseHandler(responseHandler);

// Set up conversation relay handler
const conversationRelayHandler = {
    outgoingMessage: (message) => ws.send(JSON.stringify(message)),
    callSid: (callSid, responseMessage) => { /* handle call events */ },
    silence: (silenceMessage) => ws.send(JSON.stringify(silenceMessage))
};
conversationRelay.createConversationRelayHandler(conversationRelayHandler);
```

### Handler Implementation

Services communicate through unified handler interfaces:

```typescript
// ResponseService using unified handler
this.responseHandler.content(response);
this.responseHandler.toolResult(toolResult);
this.responseHandler.error(error);
```

### Architecture Benefits

#### 🚀 Performance
- **Direct Function Calls**: Fast, direct handler invocation with minimal overhead
- **Optimized Memory Usage**: Lightweight handler objects
- **Low Latency**: Immediate function calls for responsive service communication

#### 🛡️ Type Safety & Developer Experience
- **Compile-Time Validation**: TypeScript enforces correct handler signatures
- **IntelliSense Support**: Full IDE autocompletion and documentation
- **Strong Type Contracts**: Clear, enforceable contracts between services

#### 🧪 Testing & Maintainability
- **Easy Mocking**: Simple function mocking for unit tests
- **Clear Dependencies**: Explicit handler dependencies make service relationships transparent
- **Better Debugging**: Direct call stacks make debugging straightforward

#### 🏗️ Clean Architecture
- **Single Responsibility**: Each handler focuses on one specific communication channel
- **Interface Segregation**: Services only implement handlers they actually need
- **Dependency Inversion**: Services depend on handler abstractions, not concrete implementations

### TypeScript Interface Enforcement

The system includes comprehensive TypeScript interfaces for all Twilio WebSocket message types:

#### Outgoing Message Types
- **`TextTokensMessage`**: For sending text to be converted to speech
- **`PlayMediaMessage`**: For playing audio from URLs
- **`SendDigitsMessage`**: For sending DTMF digits
- **`SwitchLanguageMessage`**: For changing TTS and transcription languages
- **`EndSessionMessage`**: For terminating conversation sessions

These are unified under the `OutgoingMessage` union type, ensuring compile-time validation:

```typescript
const textMessage: TextTokensMessage = {
    type: 'text',
    token: 'Hello, how can I help you?',
    last: true,
    interruptible: true
};

await conversationRelaySession.outgoingMessage(textMessage);
```

### Tool Type-Driven Architecture

The system implements a pure tool type-driven architecture using OutgoingMessage types for routing:

#### Tool Categories

1. **Generic LLM Tools** - Standard tools processed by OpenAI (e.g., `send-sms`)
2. **CRelay Tools with Immediate Delivery** - WebSocket tools sent immediately (e.g., `send-dtmf`)  
3. **CRelay Tools with Delayed Delivery** - Terminal tools sent after OpenAI response (e.g., `end-call`, `live-agent-handoff`)

#### Tool Response Patterns

**Generic LLM Tool (send-sms.ts):**
```typescript
export default async function (functionArguments: SendSMSFunctionArguments): Promise<SendSMSResponse> {
    // Tool logic here
    const result = await twilioService.sendSMS(args.to, args.message);
    
    // Return simple response for OpenAI to process
    return {
        success: true,
        message: `SMS sent successfully`,
        recipient: args.to
    };
}
```

**CRelay Tool with Immediate Delivery (send-dtmf.ts):**
```typescript
import { SendDigitsMessage } from '../interfaces/ConversationRelay.js';

export default function (functionArguments: SendDTMFFunctionArguments): SendDTMFResponse {
    return {
        success: true,
        message: `DTMF digits sent successfully`,
        digits: functionArguments.dtmfDigit,
        outgoingMessage: {
            type: "sendDigits",
            digits: functionArguments.dtmfDigit
        } as SendDigitsMessage
    };
}
```

**CRelay Tool with Delayed Delivery (end-call.ts):**
```typescript
import { EndSessionMessage } from '../interfaces/ConversationRelay.js';

export default function (functionArguments: EndCallFunctionArguments): EndCallResponse {
    return {
        success: true,
        message: `Call ended successfully`,
        summary: functionArguments.summary,
        outgoingMessage: {
            type: "end",
            handoffData: JSON.stringify({
                reasonCode: "end-call",
                reason: "Ending the call",
                conversationSummary: functionArguments.summary
            })
        } as EndSessionMessage
    };
}
```

#### Type-Driven Routing

ConversationRelayService routes based on `outgoingMessage.type`:
- **`sendDigits`, `play`, `language`** - Immediate WebSocket delivery
- **`end`** - Stored and sent after OpenAI response completion
- **`text`** or no outgoingMessage - Standard OpenAI processing

### Interrupt Handling

The ResponseService supports interrupting ongoing AI responses using a boolean flag approach for simplicity:

```typescript
interrupt(): void {
    this.isInterrupted = true;
}

private async processStream(stream: any): Promise<void> {
    for await (const event of stream) {
        if (this.isInterrupted) {
            break;  // Exit when interrupted
        }
        // Process events...
    }
}
```

