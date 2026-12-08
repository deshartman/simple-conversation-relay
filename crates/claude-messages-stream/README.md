# claude-messages-stream

Unofficial community crate. Not affiliated with, endorsed by, or sponsored by Anthropic, PBC. "Anthropic" and "Claude" are trademarks of Anthropic.

Streaming client for the Anthropic Messages API: live events and the assembled final message from one stream.

Status: 0.x, private git dependency (`publish = false`). Offline-tested; the live round trip against the real API has not been run yet.

## Quick start

```toml
claude-messages-stream = { git = "ssh://git@github.com/<owner>/claude-messages-stream.git", tag = "v0.1.0" }
```

```rust
let client = Client::builder().api_key(key).max_retries(1).build()?;
let mut stream = client.stream(&req).await?;
while let Some(event) = stream.next().await {
    // StreamEvent::ContentBlockDelta { delta: Delta::Text(t), .. } -> speak t
    let _ = event?;
}
let assistant_turn = stream.final_message()?.to_assistant_param(); // append to history
```

See `examples/stream_to_stdout.rs`. One connection gives both the live events and the assembled message; every event is applied to the accumulator before it is yielded, so `snapshot()` is always current.

## What it is not

| Not included | Why |
|---|---|
| batches, files, models, token counting, non-streaming create | out of scope; this is the streaming path only |
| typed models for every content block | raw `serde_json::Value` round-trips unknown fields |
| tool-runner loops, Bedrock/Vertex auth, `X-Stainless-*`, WASM | out of scope |

## Timeouts and retries

- `response_headers_timeout` (default 30 s, per attempt) bounds only the wait for response headers, like the official SDK's `timeout`. `idle_timeout` (default 60 s) bounds the gap between body chunks; `Duration::MAX` switches it off. There is no whole-body timeout, and `reqwest`'s `.timeout()` is banned by `clippy.toml` and a test.
- Retries (`max_retries`, default 2; `RetryConfig` for the full policy) happen only before the first body byte: connection errors, header timeout, `x-should-retry`, 408/409/429/5xx, honouring `retry-after-ms` / `retry-after` up to `max_server_delay`. After the first byte nothing is retried; in-stream `error` events surface as `Err(Error::Api)` and `is_retryable()` plus `ApiErrorBody::kind()` let the caller decide.

## Node SDK parity options (opt-in)

All default to the crate's own behaviour; turn them on to match the official
Node SDK (1.17.0):

```rust
use claude_messages_stream::{AuthScheme, Client};

let client = Client::builder()
    .api_key("sk-ant-fake")
    .auth_scheme(AuthScheme::Bearer)       // Authorization: Bearer, no x-api-key
    .retry_after_success_headers(false)    // never retry once 2xx headers arrived
    .lenient_tool_input(true)              // partial JSON parse of tool input
    .build()
    .unwrap();
```

- `auth_scheme(AuthScheme::Bearer)`: sends only `Authorization: Bearer <key>`
  (sensitive); the default sends only `x-api-key`.
- `retry_after_success_headers(false)`: a drop, EOF, empty body or idle timeout
  after 2xx headers is returned, not retried. Connect errors, header timeouts
  and retryable statuses are still retried.
- `lenient_tool_input(true)`: tool input is parsed with a port of the SDK's
  partial JSON parser (`partial_json::partial_parse`), so a truncated buffer
  such as `{"dtmfDigit":` yields `{}` instead of `Error::Decode`. Input that is
  not truncated JSON still fails.

## Cancellation

Dropping the `MessageStream` (or the `stream()` future, for example in `tokio::select!` on barge-in) closes the HTTP/1.1 connection. Tested against a raw TCP server.

## Round trip

Content blocks are kept as received (thinking `signature` is replaced, never appended; unknown block and delta types are preserved). `Message::to_assistant_param()` returns them unchanged for the next request. Serialisation uses `serde_json` with `preserve_order`, so the result is semantically identical and byte-stable across re-serialisation, not necessarily byte-identical to the wire text (number formatting).

## Parity hooks

`Client::build_request_body` / `build_headers`, `ClientBuilder::on_request` (API key redacted unless `redact_secrets(false)`), `on_raw_frame`, and `StreamEvent::raw()` expose the exact request and SSE frames for golden-fixture comparisons. Feature `replay` adds `MessageStream::from_sse_bytes` and `replay::decode_sse_bytes` to run recorded `.sse` bytes through the real pipeline offline.

## MSRV

Rust 1.88, edition 2024. A bump is a minor version bump while 0.x.

## SSE parser rationale (phase 0 spike, 2026-12-08)

The crate ships a hand-rolled parser in `src/sse.rs` instead of `eventsource-stream` or `sse-stream`.

- `eventsource-stream` 0.2.3 (last release 2022): splits lines only on U+000A, U+000D and CRLF (a nom grammar over `char`s), so U+2028 is safe, and its `Utf8Stream` buffers a split code point, so mid-UTF-8 chunks are safe. But it pulls `nom` 7, returns no raw frame text, and defaults the event name to `message`.
- `sse-stream` 0.3.0: byte based, splits only on `\n` / `\r`, so U+2028 and mid-codepoint chunks are safe. It pulls `http-body`, `http-body-util`, `memchr`, `simdutf8`, uses `unsafe`, and hides the raw frame, which this crate needs for the `on_raw_frame` hook and `Error::Decode.raw_frame`.
- A small parser we fully test (exhaustive and property-based chunk splitting) removes a dependency and exposes raw frames.

## Licence

MIT OR Apache-2.0.
