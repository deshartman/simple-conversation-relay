# conversation-relay-kit

Unofficial community crate. Not affiliated with, endorsed by, or sponsored by Twilio Inc.
"Twilio" and "Conversation Relay" are trademarks of their owner and are used only to describe
API compatibility.

A small toolkit for a Twilio Conversation Relay voice server written in Rust. Scope, and nothing
more: create a call, send an SMS, the TwiML verbs a Conversation Relay server emits, webhook and
WebSocket-upgrade signature validation, and the Conversation Relay WebSocket frames. Behaviour is
pinned to twilio-node 6.4.0 by fixtures generated with the real library.

Distributed as a private git dependency pinned by tag (`publish = false`; nothing is published
to crates.io):

```toml
[dependencies]
conversation-relay-kit = { git = "ssh://git@github.com/<owner>/conversation-relay-kit.git", tag = "v0.1.0" }
# or only the parts you use:
# conversation-relay-kit = { git = "...", tag = "v0.1.0", default-features = false, features = ["twiml", "signature", "relay"] }
```

MSRV 1.88, edition 2024.

## Features

Every module is behind its own feature and does not depend on the others (CI builds each alone).

| Feature | Default | What it gives you |
|---|---|---|
| `twiml` | yes | `VoiceResponse`, `Connect`, `ConversationRelay`, `Language`, `Parameter`, `Play`. Zero dependencies. |
| `json` | yes | `ConversationRelay::attrs_from_json`. Enables `serde_json` with `preserve_order` and `float_roundtrip` (see the note below). |
| `signature` | yes | `Validator`, `expected_signature`, `Verdict`: webhooks, `bodySHA256` JSON webhooks, WebSocket upgrades. |
| `axum` | no | `signature::axum`: a `validate_twilio_form` middleware and `ws_upgrade_guard`. |
| `relay` | yes | `IncomingFrame` and `OutgoingFrame` with their frame structs. |
| `rest` | yes | `Client`: `calls().create`, `messages().create`, generic `Endpoint`, `RetryPolicy`. |
| `rustls` / `native-tls` | `rustls` | TLS backend for `rest`. With neither, only `http://` base URLs work. |
| `tracing` | no | Log retries and rejected signatures. Never secrets, request bodies or TwiML. |

Note on `json`: `attrs_from_json` needs attribute order, so the feature enables
`serde_json/preserve_order` (the same switch `relay` needs). That is a crate-graph-wide change to
`serde_json::Map` ordering: harmless, but every `serde_json` user in your build sees it.
`float_roundtrip` is required so numbers such as `123456789012345680000` print as node prints them.

## Quickstart

### twiml

```rust
use conversation_relay_kit::twiml::{Connect, ConversationRelay, Language, VoiceResponse};

let xml = VoiceResponse::new()
    .connect(
        Connect::new().action("https://example.com/handoff").conversation_relay(
            ConversationRelay::new("wss://example.com/relay")
                .attr("welcomeGreeting", "Hello!")
                .attr("dtmfDetection", true)
                .language(Language::new("en-US").tts_provider("Google"))
                .parameter("plan", "gold"),
        ),
    )
    .to_xml()?; // Result: names and text are validated at render time
```

The output is one line starting with `<?xml version="1.0" encoding="UTF-8"?>`; elements without
children or text self-close. To pass a JSON config straight through (JSON order is attribute
order, `null` omits the attribute): `ConversationRelay::new(url).attrs_from_json(&map)?`.

### signature

```rust
use conversation_relay_kit::signature::Validator;

let validator = Validator::new(auth_token);
// url = the public URL Twilio called; params = the posted form fields.
if !validator.validate(&url, &params, signature_header, settings_header) {
    // reject: 403
}
// WebSocket upgrade: the signed URL is the public wss:// URL, no params.
let ok = validator.validate_ws_upgrade("wss://example.com/relay", signature_header);
```

`Validator::check` returns a `Verdict` (`Valid { matched }`, `Invalid`, `MissingSignature`,
`NoSecret`, `UnsupportedAlgorithm`, `BadUrl`) for logging. JSON webhooks (`bodySHA256` in the
URL): `validate_json_body(url, raw_body_bytes, ...)` with the exact bytes received.

With `axum`:

```rust
use axum::{Router, middleware::from_fn_with_state, routing::post};
use conversation_relay_kit::signature::axum::{PublicUrl, TwilioSignatureConfig, validate_twilio_form};

let config = TwilioSignatureConfig::new(
    Validator::new(auth_token),
    PublicUrl::fixed("https", "example.ngrok.test"), // behind a tunnel or proxy, pin the public host
);
let app = Router::new()
    .route("/voice", post(voice))
    .layer(from_fn_with_state(config.clone(), validate_twilio_form));
// In the WebSocket upgrade handler: ws_upgrade_guard(&config, &headers, &uri)
```

No signature header is a 400, a bad signature a 403, as in twilio-node's `webhook()`. The crate
never trusts `X-Forwarded-*`; that choice is yours (use `PublicUrl::Fixed`).

### relay

```rust
use conversation_relay_kit::relay::{IncomingFrame, OutgoingFrame, TextFrame};

match IncomingFrame::parse(text)? {
    IncomingFrame::Prompt(p) => {
        let reply = OutgoingFrame::from(TextFrame::new("Hello!").last(true));
        socket.send(reply.to_json()).await?;
    }
    IncomingFrame::Unknown(u) => { /* a frame type this crate does not model, kept whole */ }
    _ => {}
}
```

Incoming frames are lenient (unknown fields are kept in `extra`, unknown types become `Unknown`).
Outgoing frames are strict, with validating constructors (`SendDigitsFrame::new` checks
`^[0-9w*#]+$`), because Twilio rejects unknown outgoing fields. `OutgoingFrame::Custom` passes any
other message through. `IncomingFrame::parse_with_raw` also returns the original JSON with its
exact key order.

### rest

```rust
use conversation_relay_kit::rest::{Client, ClientConfig, CreateCall, Credentials, RetryPolicy};

let client = Client::new(
    ClientConfig::new(Credentials::auth_token(account_sid, auth_token))
        .retry(RetryPolicy::twilio_node()), // optional: retry HTTP 429 like node's autoRetry
)?;
let call = client
    .calls()
    .create(CreateCall::new("+15550100001", "+15550100002").twiml(xml))
    .await?;
println!("{}", call.data.sid); // call.raw has the whole JSON body
```

Requests match twilio-node on the wire: same URL, basic auth, `Accept` and `Accept-Charset`
headers, form bytes (RFC 3986 encoding: space is `%20`, lists repeat the key), field order, 30 s
timeout, no redirects. API-key credentials use the key as the basic-auth user and the account SID
in the path. `ClientConfig::http_client` injects your own `reqwest::Client`, `base_url` points at
a fake or proxy. Anything not modelled goes through `CreateCall::extra`, `Client::request_raw`
or your own `Endpoint`.

Retry: the default is one attempt, as in node unless `autoRetry` is set. `RetryPolicy::twilio_node()`
retries only HTTP 429, up to 3 times, waiting `floor(min(3000, 100 * 2^n) * random())` ms.
Network errors and 5xx are never retried (a repeated `calls.create` that was in fact processed
is a second, billable call); `retry_on_connect_error(true)` opts in for connections that could not
be established.

Examples (`cargo run --example ...`): `validate_webhook` and `relay_frames` run offline.
`create_call` talks to the real API and refuses to run without `CONFIRM_LIVE=yes`.

## Replacing this crate

The crate exposes data types and plain functions and never forces a trait on you. The suggested
shape is that your server owns a few small ports plus one adapter file that is the only caller of
this crate; swapping to an official or generated SDK is then a one-file change.

| Server-owned port | Shape | Abstract it? |
|---|---|---|
| `TwilioRest` | `create_call(CallRequest) -> CallRef`, `send_sms(to, from, body) -> MessageRef`, your own request/response and error types | Yes: real I/O, real alternatives, easy to fake in tests. About 40 lines of adapter. |
| `SignatureValidator` | `validate_webhook(url, params, sig, settings) -> bool`, `validate_ws(url, sig) -> bool` | Yes, thin: security-critical, and easy to stub in development. |
| `TwimlRenderer` | `connect_relay(..) -> String`, `play_then_hangup(..)`, `empty()` | Maybe: plain functions in one server module are enough; make it a trait only for a second implementation. |
| Relay frame types | `pub use conversation_relay_kit::relay::*;` in your `crelay` module | No: frames are data. To swap, replace that one `use` with local structs of the same serde shape. |

The fixtures in `tests/fixtures/` are plain JSON/XML/form strings generated by twilio-node 6.4.0
(`tools/node-golden`, not shipped as a dependency). Reuse them as a conformance suite for any
replacement of the same ports.

Compatibility rules: every enum and config struct is `#[non_exhaustive]` and built through `new`
and builders. `rest` never imports `twiml`: `CreateCall::twiml` takes a string, so a `VoiceResponse`
is passed as `.to_xml()?`. `reqwest::Client` is part of the public API (`rest::HttpClient`), so a
new reqwest major is a breaking change here. 0.x minor versions may break; releases are git tags.

## Parity notes

Verified against twilio-node 6.4.0, with the library's own output recorded as fixtures:

- TwiML bytes: 27 recorded cases, byte-equal (declaration, self-closing, attribute order,
  attribute escapes `& < " TAB LF CR` only, text escapes `& > <` and CR, number formatting like
  JavaScript, arrays joined with spaces).
- Form bodies and request headers: 20 `qs.stringify` cases and 13 recorded `calls.create` and
  `messages.create` requests.
- Signatures: the Twilio docs example, node-generated vectors and a 1500-case differential
  against node's `validateRequest`, all matching (including the legacy querystring re-encode).
- Host rewrite: node's `getHostname` table.
- Relay frames: hand-written from the documented examples with fake SIDs, not recorded from
  Twilio.

## Known deviations

Deliberate differences from twilio-node, so a drop-in expectation does not surprise you:

- **TwiML object attributes**: a JSON object attribute value is an error (`TwimlError::ObjectAttribute`);
  node prints `[object Object]`.
- **`to_xml()` returns `Result`**: invalid element or attribute names and invalid XML characters in
  text are errors at render time (xmlbuilder throws at the same points).
- **Control characters in attribute values** are emitted raw, like node (the output can be invalid
  XML). There is no strict mode.
- **`__proto__` parameter**: a JS object drops a parameter named `__proto__` when node verifies a
  signature; this crate signs it.
- **JSON `null` in relay frames**: accepted as `None` for known optional fields (the Zod schemas in
  the Node server reject it).
- **Form values**: `Option::None` is skipped, a JSON `null` becomes `Key=` (as in `qs`). Numbers
  beyond 2^53 lose precision as in JavaScript.
- **REST host rewrite**: edge and region rewrite only the default host, and only when set on the
  config; a custom `base_url` is never rewritten. `TWILIO_EDGE` and `TWILIO_REGION` are read only
  by `ClientConfig::edge_region_from_env` and `Client::from_env` (node reads them implicitly).
- **Retry**: off by default; `max_retries(0)` is zero retries (node turns an explicit 0 into 3).
  The timeout applies per attempt.
- **User-Agent** is `conversation-relay-kit/<version> (rust <os> <arch>)`; it does not imitate node.
- **`Call.sid` and `Message.sid` are required** in a 2xx body (a body without one is a `Decode`
  error); everything else is in `Response::raw`.
- **`Error::Api` is boxed**; there is no `Error::Form` variant (encoding cannot fail).
- **`customParameters`** is an ordered list of pairs with string values enforced.
- **Signature**: an unparsable URL, a non-canonical base64 header, a non-UTF-8 header and an
  unsupported algorithm are all plain "invalid" (node throws or compares loosely).
  The node `webhooks.spec.js` is not ported literally; its categories are covered by the generated
  vectors and the differential.
- **axum middleware**: no `tower::Layer`; a settings header without a SharedKey secret is a 500.
  Bodies over the limit (1 MiB by default) are a 413.
- Not implemented: strict XML mode, loading recorded server fixtures from a directory
  (`from_server`), reading calls or messages, TwiML verbs beyond the ones listed.

## Development

```text
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
```

`tools/node-golden` regenerates the fixtures from twilio-node (`npm ci && node generate.cjs`);
it is not needed to build or test. A live test against the real API is not part of this crate.

Licensed under MIT or Apache-2.0 at your option. Derived behaviour is attributed in `NOTICE`.
