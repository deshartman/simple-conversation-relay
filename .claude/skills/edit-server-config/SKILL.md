---
name: edit-server-config
description: Change server/assets/serverConfig.json, the Conversation Relay call settings - greeting, voice and TTS/STT providers, languages, interruption, DTMF, silence reminders, listen mode. Use when the user wants to change how calls sound or behave ("change the voice", "add French", "new greeting", "stop the still-there prompts"), not what the agent says (that's the add-context skill).
---

# Edit the server config

`server/assets/serverConfig.json` is read **once at startup** (from `ASSETS_DIR`, default `./assets` relative to `server/`) and cached by `CachedAssetsService`. It's a runtime file, not compiled in, so no rebuild is needed, but there is no reload route, so **restart the server after every edit**. Credentials and URLs are not in this file; they're env vars (`server/.env.example`).

## Sections

```jsonc
{
  "ConversationRelay": {
    "Configuration": { …attributes…, "languages": [ … ], "parameters": [ … ] },
    "SilenceDetection": { "enabled": true, "secondsThreshold": 20, "messages": ["Still there?", …] }
  },
  "AssetLoader": { "assetLoaderType": "file", "initialContext": "defaultContext" },
  "Server": { "ListenMode": { "enabled": false } }
}
```

Keep every section key present. The code reads `ConversationRelay` and `Server` without null checks, so removing one breaks startup or every call.

### `ConversationRelay.Configuration`: the `<ConversationRelay>` TwiML

- Every key except `languages` and `parameters` becomes a `<ConversationRelay>` attribute **as written**: `welcomeGreeting`, `ttsProvider`, `voice`, `transcriptionProvider`, `speechModel`, `interruptible`, `interruptSensitivity`, `dtmfDetection`, `ttsLanguage`, `transcriptionLanguage`, `hints`, and so on (`server/src/twilio/connect.rs`).
- Values of `""`, `null` or `[]` are left out, so Twilio's default applies. Set `""` to drop an attribute rather than deleting the key.
- **Nothing validates the names or values.** A misspelled attribute goes to Twilio, which can fail the call's TwiML. Check names, allowed values, and which `voice` IDs suit which `ttsProvider` against the ConversationRelay TwiML docs (<https://www.twilio.com/docs/voice/twiml/connect/conversationrelay>), or the Twilio docs tool if one is connected.
- `url` and the `/handoff` action URL are set by code from `SERVER_BASE_URL`. Don't add them here.
- `events: "speaker-events"` makes Twilio send `agentSpeaking` on/off frames. The silence timer uses the `off` to start counting when the agent stops speaking. While `SilenceDetection` is on, the TwiML adds `speaker-events` to `events` even if it's missing here, keeping any other values (`events` is a space-separated list, for example `"speaker-events tokens-played"`). With silence detection off, `events` is sent exactly as written.

### `languages`: one `<Language>` per entry

`{ "code": "fr-FR", "ttsProvider": "…", "voice": "…", "transcriptionProvider": "…", "speechModel": "…" }`. Unset attributes inherit from `<ConversationRelay>`. This list is also the **allow-list** for language changes:
- the `switch-language` tool and automatic switching only accept declared codes;
- a near match resolves to a declared code (`en-GB` → `en-AU`);
- an undeclared code is dropped.

So **to support a new language, add it here**.

### `parameters`: `<Parameter>`s on every call

`[{ "name": "…", "value": "…" }]`. Each entry is emitted as a `<Parameter>` on every call's TwiML, inbound included, merged with the per-call parameters (for example `POST /outboundCall` `properties`). A per-call value wins over an entry of the same name, and entries with an empty value are skipped. They reach the session as `customParameters`. These go to Twilio in the TwiML, so use them for values your own code reads from `customParameters`. **Don't use them to choose the starting context**: that's `AssetLoader.initialContext`.

### `SilenceDetection`

The "are you still there?" reminders. Each run of `secondsThreshold` seconds of caller silence speaks the next entry in `messages`, and the run after the last one **ends the call** (`reasonCode: "unresponsive"`). So the number of entries is the number of reminders before hang-up; two entries means hang-up on the third silence. Silence is counted from when the agent **stops speaking**, not from the caller's last words: the clock is stopped while the LLM works and starts on Twilio's `agentSpeaking` `off` (needs `events: "speaker-events"`, see above). An interrupt or a key press restarts the count; the caller's next prompt stops the clock until the reply has been spoken. The response service may reword a reminder, but it can't change when the call ends. Set `enabled: false` to turn it all off. It only runs from these values: with no `SilenceDetection` section, or `enabled: true` without a positive `secondsThreshold`, there are no reminders (the second case logs an error). The model can also toggle it mid-call with the `set-silence-detection` tool.

### `AssetLoader`

- `assetLoaderType`: only `"file"` is supported. Anything else fails at startup.
- `initialContext`: the context (`server/assets/<key>.md`) every call starts on, inbound included. Shipped: `"defaultContext"`. The file must exist, or the server will not start (`Default context '<key>' not found`). A per-call `contextKey` (outbound `properties`, `/updateResponseService`, the `change-context` tool) still overrides it. For writing the context itself, use the **add-context** skill.

### `Server.ListenMode.enabled`

When `true`, **every** call starts in listen mode: the agent hears and runs tools but doesn't speak, until `set-listen-mode` turns it off. Usually leave this `false` and set it per call instead (for example by starting outbound calls in listen mode).

## Steps

1. Confirm what the user wants to hear or change. Ask about voice, provider and language choices if they weren't given.
2. Edit only the keys involved. Keep the file's existing indentation (4 spaces).
3. Validate the JSON and run the config unit tests from `server/`:
   ```bash
   python3 -c 'import json; json.load(open("assets/serverConfig.json"))' && echo valid
   cargo test assets::
   ```
4. **Know what the recorded fixtures pin.** The replay suite (`cargo test --test replay`) was recorded from the Node server against the **shipped** `serverConfig.json`, so changing a value in that file fails the scenarios that print it: the TwiML scenarios (`cargo test --test replay -- twiml`), the `auth_connect_*`, `outbound_*` and `routes_connect_*` ones that return TwiML, and a few LLM ones. A greeting change alone fails about 40. That is expected, not a bug. Tell the user, then either:
   - leave the goldens alone and treat `cargo test` as covering the shipped config only (use `cargo test --lib` plus `cargo test --test startup` as the sanity check for a customised file), or
   - update the expected TwiML in the affected `server/tests/fixtures/recordings/` files **deliberately**, by an explicit edit with a note in the commit and the CHANGELOG. Never re-record from `main` to make them pass (re-recording is a deliberate act, see `server/tests/README.md`), and never regenerate silently.

   New `Configuration` attributes are emitted as written (see above), so a TwiML golden changes whenever the shipped file does.
5. Restart the server (stop it, then `cd server && cargo run`). The log shows `Cache initialized: N languages`, and on a call `Languages from …: <codes>`. Offer the user a test call; for voice and greeting changes that's the only real check.
6. `serverConfig.json` is committed. `server/assets/serverConfig copy.json`, if present, is an untracked local file, so don't edit it.

## Branches

Shared changes go in a worktree under `.claude/worktrees/`. Ask before pushing. A branch-specific voice or greeting belongs on that branch only.
