# Changelog

All notable changes to this project are documented here. Format: [Keep a Changelog](https://keepachangelog.com/); versions are git tags (private git dependency, not published to crates.io). While 0.x, a minor bump may break.

## [Unreleased]

### Added
- Opt-in Node SDK parity options, defaults unchanged: `ClientBuilder::retry_after_success_headers(false)` (no retry once 2xx headers arrived) and `ClientBuilder::send_cache_control(false)` (omit `Cache-Control: no-cache`).
- `Client`, `ClientBuilder`, `Client::from_env()`: `POST {base}/responses` with `stream: true`; the base URL is used as given (no `/v1` is ever added).
- Timeouts: connect (10 s), response headers (30 s, per attempt), idle between chunks (60 s). No whole-response timeout.
- Retries only before the first body byte (connection errors, 408/409/429/5xx, `x-should-retry`, `retry-after-ms` / `retry-after`, exponential backoff with jitter, `max_server_delay`).
- `ResponseStream` (decoded events) and `RawFrameStream` via `Client::stream_raw`; drop or `cancel()` closes the connection.
- Hand-rolled SSE decoder (`\n`, `\r\n`, lone `\r`; never splits on U+2028), lenient event decoding with `EventKind::Unknown`, and `FunctionCallAccumulator`.
- Parity helpers: `build_request_body`, `build_headers`, `on_request`, `on_raw_frame`, `ResponseMeta`, `replay::decode_sse_bytes`, `Request::raw_body`.
- Terminal rules: `error` / `response.failed` followed by `Error::Api`; EOF without a terminal event is `Error::StreamEnded`.
- Features `rustls` (default) and `native-tls`. MSRV 1.88, edition 2024.
