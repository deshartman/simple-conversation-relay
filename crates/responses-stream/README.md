# responses-stream

Unofficial community crate. Not affiliated with, endorsed by, or sponsored by OpenAI. "OpenAI" is a trademark of its owner and is used only to describe API compatibility.

A small, lenient, streaming-only client for the OpenAI Responses API (`POST {base}/responses` with `stream: true`). Responses API streaming only; not Chat Completions, not the non-streaming API, not the built-in tools.

It is built for a voice server that talks mostly to a LiteLLM proxy, so it favours:

- **Leniency.** Fields that proxies omit (`sequence_number`, `format`, `output_tokens_details`) are optional; unknown event types decode to `EventKind::Unknown` with the raw JSON kept; nothing is rejected for an extra field.
- **Predictable latency.** No whole-response timeout, retries only before the first body byte, an idle timeout between chunks.
- **Instant cancellation.** Dropping the stream closes the connection. No background task owns it.
- **Parity testing.** Raw request body, raw headers, raw SSE frames and an offline replay helper, so output can be compared with another client.

Not published to crates.io (`publish = false`); consume it as a git dependency pinned by tag.

```toml
[dependencies]
responses-stream = { git = "ssh://git@github.com/<owner>/responses-stream.git", tag = "v0.1.0" }
```

MSRV 1.88, edition 2024. TLS: `rustls` (default) or `native-tls` (`default-features = false, features = ["native-tls"]`).

## Quick start

```rust,no_run
use futures_util::StreamExt;
use responses_stream::{Client, EventKind, Request};

# async fn run() -> Result<(), responses_stream::Error> {
let client = Client::builder()
    .base_url("https://api.openai.com/v1")
    .api_key(std::env::var("OPENAI_API_KEY").unwrap_or_default())
    .build()?;

let request = Request::new("gpt-4o-mini")
    .input(vec![serde_json::json!({"role": "user", "content": "Say hi"})]);

let mut stream = client.stream(request).await?;
while let Some(item) = stream.next().await {
    let event = item?;
    if let EventKind::OutputTextDelta { delta, .. } = event.kind() {
        print!("{delta}");
    }
}
# Ok(())
# }
```

`Client::from_env()` reads `OPENAI_API_KEY` (required) and `OPENAI_BASE_URL`, `OPENAI_ORG_ID`, `OPENAI_PROJECT_ID` (optional). A runnable version is in `examples/stream.rs`.

Function calls: feed every event to a `FunctionCallAccumulator`; it keys argument deltas by `item_id`, maps them to `call_id` via `response.output_item.added`, and hands back finished calls with `take_completed()`.

## Base URL

The request URL is `base_url` with any trailing `/` removed, plus `/responses`. The crate **never adds `/v1`**. Pass the full base for your server:

| Base URL | Request URL |
|---|---|
| `https://api.openai.com/v1` (default) | `https://api.openai.com/v1/responses` |
| `https://litellm.example.com/v1` | `https://litellm.example.com/v1/responses` |
| `https://litellm.example.com` | `https://litellm.example.com/responses` |
| `https://gw/openai/v1/` | `https://gw/openai/v1/responses` |

Other crates hard-code `/v1`, which breaks proxies mounted at a different prefix. The base must be an http(s) URL without a query string or fragment, otherwise `build()` returns `Error::Config`.

## Timeouts

| Setting | Default | Meaning |
|---|---|---|
| `connect_timeout` | 10 s | TCP/TLS connect. Applies only to a `reqwest::Client` this crate builds; configure your own client if you supply one. |
| `response_headers_timeout` | 30 s | Per attempt, from send until response headers. Bounds nothing after headers. |
| `idle_timeout` | 60 s | Maximum gap between body chunks (keep-alive comments count). `no_idle_timeout()` turns it off; `Request::idle_timeout` overrides per request. |

There is **no whole-response timeout**: a stream that keeps producing chunks can run for as long as it likes. If you pass your own `reqwest::Client` (`http_client`), do not set `ClientBuilder::timeout` on it; that is a whole-response timeout and will kill long streams (the crate cannot detect it). Slow proxies or reasoning models may need a longer `response_headers_timeout` or `idle_timeout`.

## Retries

Retries cover only the span from sending the request until the first body byte of a 2xx response. Once any body byte has been delivered, nothing is retried; there is no safe way to resume a stream, so a mid-stream failure reaches the caller (`Error::Transport`, `Error::Timeout(Idle)`, `Error::StreamEnded`).

- Retried: connection/DNS/TLS errors, connect and header timeouts, a connection that drops or goes idle after a 200 but before any body byte, and statuses 408, 409, 429 and >= 500. `x-should-retry: true|false` is read first and overrides the status.
- Not retried: other 4xx, decode errors, idle timeouts after the first byte, cancellation.
- Delay: `retry-after-ms`, else `retry-after` (seconds or HTTP-date), if it is between 0 (exclusive) and `max_server_delay`; otherwise exponential backoff `min(0.5 s * 2^n, 8 s)` with up to 25% downward jitter. A server delay above the cap is ignored (not clamped).
- Defaults: `max_retries = 2` (0 disables), `max_server_delay = 2^31-1 ms` (the SDKs' value). **A hostile or buggy `Retry-After` can therefore stall a call for days; set `max_server_delay` (for example 2 s on a voice call).** openai-node 6.37.0 has no cap (it sleeps for whatever `Retry-After` says), so the default already matches it.
- Opt-in Node SDK parity: `retry_after_success_headers(false)` returns a drop, empty body or idle timeout after 2xx headers instead of retrying it (the SDK returns as soon as headers arrive, so it never retries then); `send_cache_control(false)` omits `Cache-Control: no-cache` (the SDK sends none). Defaults are unchanged. Connect errors, header timeouts and retryable statuses are retried either way.
- Every retry re-sends the identical body bytes. Dropping the future during a backoff sleep cancels the retry.

`Client::stream` returns after the first body byte arrives, so connect/status errors surface from `stream().await`, before the first event.

## Terminal events and errors

A stream yields events, then ends. After `response.completed`, `response.incomplete` or `[DONE]` it ends cleanly. After an `error` or `response.failed` event (yielded first, so you see the raw body) the next item is `Err(Error::Api)` and the stream ends. EOF without a terminal event yields `Err(Error::StreamEnded)`. A frame that cannot be decoded yields `Err(Error::Decode { raw_frame, .. })` and the stream continues. A non-2xx status is `Error::Http` (body, request id and `retry_after` included, body capped at 64 KiB). `Error` and `EventKind` are `#[non_exhaustive]`; `Error::is_retryable()` says whether retrying the same request is plausible. The API key never appears in `Debug` output or errors.

## Cancellation

Drop the `ResponseStream` (or call `.cancel()`, the same thing). On HTTP/1.1 this closes the socket; on HTTP/2 only that stream is reset and a pooled connection stays open. Nothing runs in the background, so a drop takes effect immediately. There is no cancellation token: `select!` against your own signal and drop.

## Parity testing

Everything needed to compare with another client (for example a Node predecessor):

- `Client::build_request_body(&Request)` returns the exact request bytes; `Request::raw_body(bytes)` sends caller bytes verbatim. `input` items keep their key order (`serde_json` `preserve_order`), but numbers are normalised; use `raw_body` for byte-exact comparison.
- `Client::build_headers()` returns the request headers (Authorization is marked sensitive and redacted in `Debug`). No `X-Stainless-*` or other telemetry headers are sent.
- `ClientBuilder::on_request(|info| ..)` sees every attempt's method, URL, headers and body; `on_raw_frame(|frame| ..)` sees every SSE frame before decoding.
- `Client::stream_raw(req)` yields `RawFrame`s (event, data, id, retry) with no decoding; `Event::raw()`, `raw_frame()` and `sse_event()` give the original JSON and text for decoded events.
- `stream_with_meta` / `stream_raw_with_meta` also return `ResponseMeta` (status, headers, retry count), handy for logging `x-request-id`.
- `replay::decode_sse_bytes(&[u8])` runs recorded SSE bytes through the same decoding and terminal rules as a live stream, without HTTP, so golden `.sse` files can be asserted offline.

Typical golden test: record request body, headers and raw SSE from the old client; assert `build_request_body` and `build_headers` against the first two; replay the SSE through `decode_sse_bytes` and compare the events.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
```

Tests use a hand-written local TCP mock server and fixtures with fake ids; no network or API key is needed.

## Licence

`MIT OR Apache-2.0`, see `LICENSE-MIT`, `LICENSE-APACHE` and `NOTICE`. Retry behaviour follows the written behaviour of openai-node (Apache-2.0) without copying its code (see `NOTICE`).
