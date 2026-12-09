---
name: low-latency-reaction
description: Work on the low-latency acknowledgement and Handler test bed on branch v4.low-latency of simple-conversation-relay. Use when asked how the low-latency flow works, to switch the latency mode (none, jev, embedding, laya), set the Handler, question wait or test delay, run or tune the filler matcher or coherence classifier, explain why a filler was matched, add a new decision backend, run the test harness or offline evals, read the latency log lines, view the /latency/ page, or start/stop the server and ngrok for a live call.
---

# Low-latency reaction (branch `v4.low-latency`)

A caller's prompt starts two things together: the LLM call, and a matcher that picks a short spoken acknowledgement ("Okay.", "Good question."). The acknowledgement is sent as `{type:'text', token, last:false}` so the LLM tokens continue the same utterance. If no match lands within `LATENCY_FILLER_BUDGET_MS` (400), a neutral fallback line is spoken and any late match is dropped. Every turn gets exactly one acknowledgement in `jev` and `embedding` mode; `none` is the baseline.

All paths are under `server/`. Secrets are in `server/.env.dev` and `server/.env.prod` (git-ignored): never print them. There is no `server/.env`. `NODE_ENV=dev` loads `.env.dev`, `prod` loads `.env.prod`, unset loads `.env`. The two files point at DIFFERENT Twilio accounts: live low-latency test calls use `.env.dev` (its `FROM_NUMBER` is the test number, `RESPONSE_SERVICE_TYPE=anthropic`). Starting on `.env.prod` makes calls to the test number fail webhook-signature validation. Both files carry `JEV_API_KEY`, `JEV_BASE_URL`, `JEV_MODEL`, `OLLAMA_BASE_URL`, `OLLAMA_EMBED_MODEL`.

## The Handler

A component that handles every piece the caller says, between the acknowledgement and the LLM:
1. Acknowledges the piece (the matched filler, or the neutral fallback).
2. Plays the hold sound (`public/media/hold.wav`, built by `scripts/make-hold-clip.mts`: 1 s of silence plus `typing.mp3`) as one `play {preemptible, interruptible}` per turn. The LLM's first token preempts it.
3. Classifies the piece (`src/latency/coherence.ts`): `question` (send now), `statement` (wait), `filler` (wait, then send what there is), `changed-mind` (send the whole buffer now). A classifier timeout or error sends at once.
4. Waits up to `question_wait` for more words, then sends one prompt to the LLM.
5. Merge (retract): a new piece that arrives before the first LLM token is merged into the unanswered question. If the LLM already has it, a `retract` event stops that stream and drops the unanswered user message.
6. Take-back: an interrupt before the first LLM token is NOT forwarded to the LLM service. The pending question is taken back and the next piece is merged. If none arrives, it is re-sent after max(`question_wait`, `LATENCY_TAKEBACK_WAIT_MS`).

Settings interact:
- Handler off: no hold, no waiting, no merge or take-back. Each piece goes straight to the LLM; only the mode's acknowledgement remains.
- `question_wait` 0 (the default): hold and merge/take-back stay on, only the wait for more words is off.
- Mode `none`: no acknowledgement, and the Handler needs one, so it is effectively baseline. Use `jev` or `embedding` to test the Handler.

## Runtime settings

All in memory, no auth, reset on every server restart. `GET` returns the value; `PUT` or `POST` sets it and returns the new value plus `previous` (400 on a bad value).

| Endpoint | Body | Reply | Valid |
|---|---|---|---|
| `/latency/mode` | `{"mode":"none\|jev\|embedding\|laya"}` | `{mode, previous}` (GET: `{mode, available}`) | one of the four. `laya` needs a local laya-serve (`server/scripts/laya/README.md`); evaluated, not recommended |
| `/latency/handler` | `{"enabled":true}` | `{enabled, previous}` | boolean |
| `/latency/question-wait` | `{"ms":2000}` | `{ms, previous}` | integer 0..10000, 0 = off |
| `/latency/delay` | `{"ms":4000}` | `{ms, previous}` | integer 0..20000. TEST ONLY: delays the LLM call so the hold is audible |

`GET /latency/` serves `public/latency.html`: the explainer plus controls for all four. Open it at `http://localhost:3007/latency/` (or the ngrok host).

The usual test settings (mode `jev`, Handler on, question wait 2000, delay 0) are the startup defaults: `server/.env.dev` sets `LATENCY_MODE=jev` and `LATENCY_QUESTION_WAIT_MS=2000`, and the Handler (on) and delay (0) use the code defaults. Nothing needs setting after a restart. Check with `curl -s localhost:3007/latency/mode` (and `/handler`, `/question-wait`, `/delay`). Do not run the harness during a live call; it switches modes and restores the original. To put a setting back after an experiment:
```
curl -s -X PUT localhost:3007/latency/mode -H 'content-type: application/json' -d '{"mode":"jev"}'
curl -s -X PUT localhost:3007/latency/question-wait -H 'content-type: application/json' -d '{"ms":2000}'
curl -s -X PUT localhost:3007/latency/delay -H 'content-type: application/json' -d '{"ms":0}'
```

## Env knobs

Defaults only: each runtime setting above overrides its env var until restart. Set in `server/.env.dev` (or `.env.prod`); `.env.example` lists them. `.env.dev` sets `LATENCY_MODE=jev` and `LATENCY_QUESTION_WAIT_MS=2000` (2026-12-09); the rest use the code defaults below.
- `LATENCY_MODE` (`none`), `LATENCY_HANDLER` (on; `off|false|0` = off), `LATENCY_QUESTION_WAIT_MS` (0), `LATENCY_TEST_LLM_DELAY_MS` (0).
- `LATENCY_FILLER_BUDGET_MS` (400): no match by then, speak the neutral fallback.
- `LATENCY_HOLD_URL` (unset: `https://$SERVER_BASE_URL/media/hold.wav`; empty: hold off), `LATENCY_HOLD_LOOP` (1).
- `LATENCY_COHERENCE_TIMEOUT_MS` (600), `LATENCY_TAKEBACK_WAIT_MS` (4000).
- `LATENCY_JEV_WARM` (on; `off|false|0` = off): HEAD request at call start and on switch to `jev`, so the first Jev call does not pay the TLS handshake.

## Run the server

Port 3007, ngrok `https://crelay-des.ngrok.dev` (`SERVER_BASE_URL`). The test number's voice webhook is `POST https://crelay-des.ngrok.dev/connectConversationRelay`.

Start (not `npm run dev`: that is `tsx watch`):
```
cd server && NODE_ENV=dev nohup npx tsx src/server.ts > /tmp/scr-server.log 2>&1 &
nohup ngrok http --url=https://crelay-des.ngrok.dev 3007 --log=stdout > /tmp/ngrok.log 2>&1 &
```
Then wait for `Server started on port 3007` in the log (another port means a stale process still holds 3007), check the settings above came up from `.env.dev`, and check `curl -s https://crelay-des.ngrok.dev/latency/mode`.

Stop:
```
pkill -f "ngrok http --url=https://crelay-des.ngrok.dev"; pkill -f "tsx src/server.ts"; pkill -f "npm exec tsx"
lsof -tiTCP:3007 -sTCP:LISTEN   # tsx can leave a node child here; check its cwd is server/ and kill it
```
Run ONE server on 3007 and no stray `tsx watch`: a second one steals the port or the calls.

## Log lines to read

- `filler mode=… source=match|fallback id=… [reason=…] score=… ms=… sent|dropped` and `first LLM token Nms after prompt`. Fallback reasons: `catch-all`, `below-threshold`, `no-match`, `timeout`, `error`, `low-margin`.
- `hold sent url=… loop=…`, `hold skipped reason=stale|llm-started|listen-mode|handler-off|disabled`, `hold preempted Nms after hold sent`.
- `coherence class=… source=… ms=… action=send|wait`, `coherence flush reason=class|timeout|error|off pieces=N`, `coherence merge state=… pieces=N`.
- `interrupt before answer: took back pending question …` (take-back), `retracted unanswered prompt` (service dropped the unanswered user message), `stream stopped by interrupt (generation N)`.
- `jev warm ms=… status=404`: the 404 is expected, the HEAD only opens the socket.
- `Silence clock started`: the silence clock started counting. Each turn it should come when the agent's speech ends (Twilio `agentSpeaking off`), not when the prompt arrives. It can also log once when the reply is sent (or at setup) while the agent is quiet; the reply's `agentSpeaking on` then stops the clock and the `off` logs it again. Only the early line, with no second one at the `off`, means speaker events aren't arriving (SCR's TwiML adds them whenever silence detection is on, so check TwiML written by another app).

## Code map

- `src/latency/mode.ts`, `modeRoute.ts`: mode state, `/latency` routes and page.
- `src/latency/fillers.ts`, `fillers.json`: 101-entry generic dictionary (15 categories, keyed by speech act and tone, never topic). `FILLERS_PATH` overrides it for experiments.
- `src/latency/coherence.ts`: `classifyCoherence` (Jev choice question with earlier pieces as context, or an embedding bank of 32 phrases that sees only the latest piece).
- `src/latency/matchFiller.ts`: `matchFiller`, `rank`, `gate`, `warmFillerBank`. Knobs: `LATENCY_EMBED_THRESHOLD` (0.59), `LATENCY_EMBED_MARGIN` (0.01), `LATENCY_EMBED_SCORE_BY` (`mean-top2`), `LATENCY_JEV_THRESHOLD` (0.5), `LATENCY_JEV_MARGIN`.
- `src/latency/fallbackFillers.ts`: neutral lines, rotated.
- `src/services/ConversationRelaySession.ts`: `sendFiller`, `armSilence` / `onAgentSpeaking` (silence clock), `maybeStartHold`, `routePrompt` / `flushPrompt` (Handler), and per-turn guards (`turnSeq`, `llmStarted`). `OpenAIResponseService.ts`, `AnthropicResponseService.ts` and `HttpBotResponseService.ts` handle the `retract` event.
- `src/latency/jev.ts`: the Jev client (`POST {JEV_BASE_URL}/v1/systemone`, bearer `JEV_API_KEY`, keep-alive agent, never throws) and the Laya client on the same protocol (`LAYA_BASE_URL`, default `http://localhost:8000`).

## Adding a decision backend

Modes are hard-coded per backend. A new one (e.g. another System 1 model) touches: `LATENCY_MODES` in `mode.ts`; a client in `jev.ts` (about 15 lines if it speaks `/v1/systemone`, else a new client returning the same `{ok, answers}` shape); the `rank()` dispatch, timeout and threshold/margin env lookups in `matchFiller.ts`; the `classifyCoherence` dispatch in `coherence.ts`; the warm-up calls in `modeRoute.ts`, `ConversationRelaySession.ts` (call start) and `server.ts` (startup); `.env.example`; the mode lists in `scripts/eval/eval-match.mts` and `eval-coherence.mts`; and `tests/unit/latency/mode.test.ts`, which asserts the mode list. `/latency/` and the harness pick the mode up from `LATENCY_MODES`. A backend must answer inside the 400 ms filler budget to be heard (Laya's ~809 ms p50 is why it was not adopted); coherence has its own 600 ms timeout, so a slower backend could serve coherence only.

## Laya setup

The venv is `.laya-venv` and the checkpoints are `laya-artifacts/`, both in the folder above the repo (`start.sh` resolves `../../../../.laya-venv`; override with `LAYA_VENV`). The venv cannot be rebuilt from its pins (`vegaml==0.18.0` is no longer installable), so it was copied and its `bin/` scripts use `/bin/sh` exec trampolines because the path contains a space. If `laya-serve` will not start, check those first. Embedding mode needs Ollama running (`OLLAMA_BASE_URL`, `nomic-embed-text`).

## Measure

The harness, eval scripts and `scripts/probe.ts` load `dotenv/config`, which reads `server/.env`. Prefix them with `DOTENV_CONFIG_PATH=.env.dev` (the harness signs the WebSocket upgrade with `AUTH_TOKEN`, so it must match the running server's env file).

- Live-call style, no phone: `DOTENV_CONFIG_PATH=.env.dev npx tsx scripts/harness/run.mts --phrases scripts/harness/phrases.json --modes embedding,jev --host localhost:3007 --no-llm-wait`. Results land in `scripts/harness/out/results-*.{json,csv}`.
- Last harness run (2026-12-08, `jev`, 66 phrases): 58 matched, 8 fallback (5 over the 400 ms budget, 3 below threshold), 55/58 matched in the expected category, time to acknowledgement median 268 ms / p95 403 ms; coherence median 307 ms, no errors.
- Why a filler matched: call `jevEvaluate` with the same `choice` question `rankJev` builds (`matchFiller.ts`, every filler's `when` + `examples` plus the `generic-ack` catch-all) and print the top probabilities. The runner-up shows how Jev read the phrase. One call per phrase, billable.
- Offline accuracy: `npx tsx scripts/eval/eval-match.mts --set scripts/eval/holdout.json --mode embedding|jev [--threshold n] [--margin n] [--score-by s] [--fillers path]`. Jev runs are billable (one call per phrase).
- Coherence accuracy: `npx tsx scripts/eval/eval-coherence.mts --mode jev|embedding` (set `scripts/eval/coherence.json`, 40 phrases; Jev is billable). Jev 39/40 at ~194 ms median, embedding 31/40 at ~80 ms (often reads questions as statements, costing a needless wait). Recommend Jev.
- Tests: `npx vitest run` (514 passing, 3 skipped on 2026-12-09). `CachedAssetsService` "reads the shipped serverConfig.json as defaultContext" fails while a local `serverConfig.json` sets `AssetLoader.initialContext` to another context; that is local state, not a code fault. Typecheck: `npm run typecheck`.

## Rules learned

- Judge on `scripts/eval/holdout.json`, never on `dev.json`. Rewording the dictionary to fix dev misses overfit (dev up, holdout down). Tune parameters instead. Further dictionary work needs a new independent set.
- A wrong acknowledgement is worse than a neutral one, so favour fewer wrong matches.
- Run ONE server on port 3007. A stray `tsx watch` or second instance breaks live calls.
- An interrupt before the first LLM token must not be forwarded to the LLM service: it kills the stream and loses the answer. Take the question back instead.
- Send at most one `play` per turn (`holdTurn`).
- Give take-back and the first-Jev-call timings room: the first Jev call can exceed 350 ms, hence budget 400 and the warm-up; a taken-back caller's words came about 3 s later, hence 4000.
- The ConversationAgent project's `typing.mp3` (the clip inside `hold.wav`) has no recorded licence. Confirm it before anything leaves the test bed.
- Fillers must stay generic (no topic, no promises). Emergency phrases (self-harm, medical, danger) need a separate rule ahead of matching; it is not built.
- The filler and the LLM answer play as one utterance, so a filler must never say what the LLM will say or might contradict, above all identity. Open item: `who-is-this` says "You've reached the support line, happy to help.", the only entry that claims an identity. On live calls (2026-12-08) Jev matched "Can you tell me what you do?" to it at 0.52-0.54 (runner-up `not-a-bot`: Jev reads "you" as the assistant), so callers heard "You've reached the support line…" followed by the persona introducing itself under a different name. Fix the `say` text (3-12 words, enforced in `fillers.ts`; matching uses only `when` and `examples`), not the examples.
- The 4 s test delay makes callers repeat themselves. Take-back merges the repeat, but the prompt then holds the question twice. Use delay 0 for natural calls.
- The silence clock runs from the end of the agent's speech. Anything spoken with `sendText` directly (fillers, hold, reminders) must not arm it. Only the response handler's `last:true` does.

Current status and open items: `.claude/plans/MEDIA-PLAYBACK.md` (sections 9 and 10-10e: hold, coherence, merge, take-back, call evidence) and `.claude/plans/SYSTEM1-INCORPORATION.md` at the repo root, both git-ignored.
