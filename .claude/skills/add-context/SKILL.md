---
name: add-context
description: Add or change a context (the LLM system prompt) for Conversation Relay calls in server/assets/*.md, choose which calls use it, and tell the model when to use its tools. Use when the user wants to change what the voice agent says or knows, its persona or rules, add a prompt for a new use case, switch prompts mid-call, or "make the agent use tool X when…".
---

# Add or change a context

A **context** is the system prompt the LLM gets for a call: a markdown file `server/assets/<key>.md`. The key is the file name without `.md`, and must match `^[A-Za-z0-9_-]+$`. Every call starts on the context named by `AssetLoader.initialContext` in `server/assets/serverConfig.json` (shipped: `defaultContext`) unless told otherwise.

Contexts are only used when `RESPONSE_SERVICE_TYPE` is `openai` or `anthropic`. In `http` mode the prompt lives in the external bot; say so if that's the mode the user runs.

## 1. Decide what the user wants

- **Change the agent for every call** → edit the file `AssetLoader.initialContext` names in `serverConfig.json` (shipped: `server/assets/defaultContext.md`). Check the setting first: if it points elsewhere, editing `defaultContext.md` changes nothing.
- **Start every call on a different context** → write `<key>.md`, then set `AssetLoader.initialContext` to `<key>` (see the **edit-server-config** skill). The file must exist or the server won't start. Don't use `serverConfig.json` `parameters` for this.
- **A different agent for some calls** → a new `<key>.md`, plus how those calls select it (step 4).
- **Switch agents during a call** (triage → billing) → new contexts plus the `change-context` tool (step 5).

## 2. Write the context

Follow the shape of `defaultContext.md`:
- `## Objective`: one paragraph, who the agent is and the goal of the call.
- `## Style Guardrails`: concise, conversational, one point at a time, end with a question or next step.
- `## Response Guideline`: tolerate speech-recognition errors, stay in role, no "check the website", match the caller's language.
- `## Role`: task and personality.
- Then the knowledge the agent needs, as `#` sections.

It's spoken, not read:
- Ask for short sentences.
- No markdown, lists, URLs or code in replies.
- Say numbers, dates and codes as they should be heard.
- The greeting is not in the context. It's `welcomeGreeting` in `serverConfig.json` (use the **edit-server-config** skill).

**Tests and `defaultContext.md`:** two recorded replay scenarios (`openai_shipped_instructions`, `anthropic_shipped_system`) pin the exact text of the shipped `defaultContext.md`, so editing that file fails them. A new `<key>.md` doesn't affect any test. If the user wants to change the default prompt, prefer a new context plus `AssetLoader.initialContext` (see the **edit-server-config** skill; note that changing `serverConfig.json` has its own test effects), or tell the user those two tests fail and why. Don't re-record to fix them.

Keep edits to `defaultContext.md` surgical. Its Style and Response sections are tuned for voice, so don't rewrite them unless asked.

## 3. Incorporate tools

Every registered tool is offered in every context; there are no per-context tool lists. The call-control tools are in `server/src/tools/cr.rs`; `send-sms`, `change-context` and `ask-chatbot` are in `server/src/tools/llm.rs`. Each tool's `description` already tells the model *what* it does. The context should say **when and how to use them in this use case**, by exact tool name:
- the business rules, e.g. "Only call `live-agent-handoff` after confirming the caller's name and reason."
- the order, e.g. "Ask for the account number, then call `ask-chatbot` with it."
- when *not* to use one, e.g. "Never call `switch-language` unless the caller asks for a language." (`defaultContext.md` has this rule.)
- with `ask-chatbot`, "say a short filler first". The chatbot's reply is then spoken word for word.
- with `end-call` / `live-agent-handoff`, "say a short goodbye first". If the model forgets, SCR generates one.

If the use case needs a tool that doesn't exist yet, use the **add-tool** skill first.

## 4. Choose which calls use it

- **Outbound calls**: `POST /outboundCall` with `properties.contextKey: "<key>"`. It becomes a `<Parameter>` on the TwiML, and the service loads it at setup.
- **An active call**: `POST /updateResponseService` with `{ "callSid": "CA…", "contextKey": "<key>" }`. It returns 400 if the key has no file and 404 if the call isn't connected.
- **Inbound calls** start on `AssetLoader.initialContext`. Twilio's voice webhook to `/connectConversationRelay` sends no `contextKey`, and choosing a context per inbound number isn't supported (it would be a code change, e.g. a `?contextKey=` on the webhook URL), so **ask the user** before building one.
- An unknown `contextKey` at setup falls back to the default and logs `contextKey '<key>' not found`.

## 5. Mid-call switching (`change-context` tool)

The `change-context` tool's `newContext` enum and description list are built at startup from the files in `server/assets/` (including `defaultContext`). No code edit is needed: add the file and restart the server.
- The tool is registered only when there is at least one context besides `defaultContext`, so it appears once you add your first extra context.

Every context the model can switch *from* must say when to switch, and to which key. The tool's `handoffSummary` carries the conversation over.

## 6. Git

New context files are git-ignored on purpose, so users' own prompts stay local. Only `defaultContext.md` is committed. Don't change `.gitignore`, and tell the user the file won't show in `git status`.

## 7. Verify

- Contexts are plain files read at runtime from `ASSETS_DIR` (default `./assets`, relative to `server/`), on first use, then cached for the life of the process. **Restart the server after any edit** (stop it, then `cd server && cargo run`; an unchanged binary isn't rebuilt).
- No code changes are needed for a context, so there's nothing to compile or test. A missing `initialContext` file stops the server at startup.
- Offer a test call. The log shows `Loaded context '<key>' (N characters)` and `Using context '<key>' for this call`.

## Branches

Context loading is the same everywhere the Rust server runs. Make shared changes in a worktree under `.claude/worktrees/`. Ask before pushing.
