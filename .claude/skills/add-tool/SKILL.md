---
name: add-tool
description: Add or change a tool the LLM can call during a Conversation Relay call (server/src/tools/). Use when the user asks for a new tool, function or capability for the voice agent ("let it look up an order", "add a tool that…"), or to change an existing tool's inputs or behaviour. Handles the file, registration, config, tests and docs so the user only describes what the tool should do.
---

# Add or change a tool

The user describes what the tool should do. You handle the mechanics: file, schema, registration, config, tests, docs and verification. Don't make the user edit code or JSON.

Tools are only used when `RESPONSE_SERVICE_TYPE` is `openai` or `anthropic`. In `http` mode (and `simple-tac` on the `v4.simple-tac` branch) SCR's tools are not offered; say so if that's the mode the user runs.

## 1. Pin down the tool (ask only what you can't infer)

- **What it does**, and **when the model should use it**. This becomes the description, and the "when" may also belong in the context (step 6).
- **Inputs**: name, type and meaning of each, and which are required.
- **Does it act on the call?** (end it, transfer, send digits, play audio, change language, listen mode, silence timer, speak a fixed reply). If yes it's a call-control tool; if it only fetches or does something off the call, it's an LLM tool.
- **Does it need settings or secrets** (an API URL, a key)? Which env var names?
- **What it returns to the model** (the data the model should talk about).

## 2. Create the file

- Call-control tools: `server/src/tools/cr/<name>.ts`. Copy `cr/send-dtmf.ts`.
- Other tools: `server/src/tools/llm/<name>.ts`. Copy `llm/send-sms.ts` if it needs config, or `cr/send-dtmf.ts`'s shape if it doesn't.

Rules:
- Use `defineTool<TArgs, TResult>({ name, description, parameters, handler })` from `../define-tool.js`. Type the args and result interfaces; the result interface ends with `[key: string]: unknown;`.
- **`name`**: kebab-case, `^[a-zA-Z0-9_-]{1,64}$` (Anthropic rejects anything else), unique; the registry throws on a duplicate.
- **`description`**: written for the model. Say what it does, when to use it and when not to. It's the main lever on whether the model calls it correctly.
- **`parameters`**: JSON schema, `type: 'object'`, a `description` on every property, `required` listed. Use `enum` for closed sets. Leave `strict` off (the default) unless asked; if `strict: true`, every property must be in `required` and `additionalProperties: false`.
- **Handler**: `(args, ctx) => result`, sync or async.
  - Return `{ success, message, ...data }`. Extra fields go back to the model as the tool output, so keep them small and relevant.
  - **Never throw.** Catch and return `{ success: false, message: '<what went wrong>' }` so the model can tell the caller.
  - The caller is waiting in silence while it runs. Give any network call a timeout from a config setting (e.g. `AbortSignal.timeout(ms)`); `HttpBotService.ask`, used by `llm/ask-chatbot.ts`, is the example.
  - Log with `logOut('<ToolName>', …)` / `logError`. Don't log secrets or keys.
  - `ctx` gives only `sessionId` (the call SID) and `changeContext(context, summary)`. Tools never see the session or build WebSocket frames.
- **Settings**: never read `process.env` in the tool. Export a factory `create<Name>Tool(config: ServerConfig)` (like `createSendSMSTool`). Add the field to `server/src/config/ServerConfig.ts` in all four places: the class field, the constructor data type and assignment, `fromEnvironment()` (use `parsePositiveInt` for integers), and `forTesting()` if it's required. Document the env var in `server/.env.example`. Never read or print `.env.dev`, `.env.prod` or `.env.stage` values.

### Acting on the call

Return `action: CallAction` (type in `server/src/interfaces/ResponseService.d.ts`). The transport applies it and reports an `ActionOutcome` back to the model. Available actions:

| action | effect |
|---|---|
| `{ type: 'endCall', handoffData? }` | Ends the call / hands off (`handoffData` is a JSON string sent to the `/handoff` action URL). **Terminal**: the `end` is sent after the model's goodbye; if the model said nothing first, SCR generates a goodbye with tools disabled. |
| `{ type: 'sendDigits', digits }` | DTMF |
| `{ type: 'play', source, loop?, interruptible?, preemptible? }` | Play audio from a URL |
| `{ type: 'language', ttsLanguage?, transcriptionLanguage? }` | Switch language (must be declared in `serverConfig.json` `languages`) |
| `{ type: 'listenMode', enabled }` | Stop/resume speaking |
| `{ type: 'silence', enabled }` | Silence reminder timer |
| `{ type: 'say', text }` | Speak `text` word for word; **no LLM follow-up** (see `llm/ask-chatbot.ts`) |

If the tool needs something not in this list, **stop and tell the user**. A new action type is transport work (`ConversationRelaySession.applyToolFrame`), not a tool change.

## 3. Register it

In `server/src/tools/index.ts`, import it and add `.register(<tool>)` to `buildDefaultRegistry`. A factory gets `config` (or `contexts`). If it depends on an optional setting, register it conditionally, the way `ask-chatbot` checks `config.httpBotUrl`. Update the tool count in that file's header comment.

## 4. Test it

Add `server/tests/unit/tools/<cr|llm>/<name>.test.ts`:
- Call `tool.handler(args, ctx)` directly with `const ctx = { sessionId: 'CA-test', changeContext: async () => {} };`.
- Mock external SDKs/HTTP with `vi.mock` / `vi.spyOn(globalThis, 'fetch')`. Build config with `ServerConfig.forTesting({ … })`.
- Cover: the happy path (result fields, and `action` for call-control tools), a failure returning `success: false` without throwing, and the schema (`name`, `required`).

## 5. Docs

- `README.md`, section "Tools (v4.12: in-code registry)": add it to "Available Tools" and fix the count.
- New env vars go in `server/.env.example` with a one-line comment.

## 6. Tell the model when to use it (context)

Every registered tool is offered in every context; there are no per-context tool lists. The description says what the tool does. Business rules about when to use it ("confirm the order number before calling `lookup-order`") go in the context. If there are any, use the **add-context** skill to add them, naming the tool exactly.

## 7. Verify

From the repo root:
```bash
server/node_modules/.bin/tsc --noEmit -p server
server/node_modules/.bin/tsc --noEmit -p server/tsconfig.test.json
cd server && NODE_ENV=test node_modules/.bin/vitest run
```
All three must pass. Then on server start the log says `ToolRegistry built with N tools` with N one higher (N also depends on the contexts: `change-context` is registered only when there is a context besides `defaultContext`, and `ask-chatbot` only when `HTTP_BOT_URL` is set). Offer the user a test call, and on the call look for `Tool result: <name>` in the log.

## Branches

The tool code is the same on `main`, `v4.outbound`, `v4.simple-tac` and `v4.low-latency`. Make the change on `main` (in a worktree under `.claude/worktrees/`) and let it flow to the others by merging main into them. Ask before pushing.
