# claude-messages-stream

Unofficial community crate. Not affiliated with, endorsed by, or sponsored by Anthropic, PBC. "Anthropic" and "Claude" are trademarks of Anthropic.

Streaming client for the Anthropic Messages API: live events and the assembled final message from one stream.

Status: work in progress (phases P0 to P2: SSE parser, events, accumulator).

## SSE parser rationale (phase 0 spike, 2026-12-08)

The crate ships a hand-rolled parser in `src/sse.rs` instead of `eventsource-stream` or `sse-stream`.

- `eventsource-stream` 0.2.3 (last release 2022): splits lines only on U+000A, U+000D and CRLF (a nom grammar over `char`s), so U+2028 is safe, and its `Utf8Stream` buffers a split code point, so mid-UTF-8 chunks are safe. But it pulls `nom` 7, returns no raw frame text, and defaults the event name to `message`.
- `sse-stream` 0.3.0: byte based, splits only on `\n` / `\r`, so U+2028 and mid-codepoint chunks are safe. It pulls `http-body`, `http-body-util`, `memchr`, `simdutf8`, uses `unsafe`, and hides the raw frame, which this crate needs for the `on_raw_frame` hook and `Error::Decode.raw_frame`.
- A small parser we fully test (exhaustive and property-based chunk splitting) removes a dependency and exposes raw frames.

## Licence

MIT OR Apache-2.0.
