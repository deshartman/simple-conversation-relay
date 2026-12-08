# Changelog

All notable changes to this project are documented here. The format follows Keep a Changelog.
Releases are git tags on the private repository; 0.x minor versions may break the API.

## [Unreleased]

## [0.1.0] - unreleased

First release candidate. Behaviour is pinned to twilio-node 6.4.0 by fixtures generated with the
real library (`tools/node-golden`).

### Added
- `twiml` module: writer, JS-compatible attribute rendering, verbs (`VoiceResponse`, `Connect`,
  `ConversationRelay`, `Language`, `Parameter`, `Play`), `attrs_from_json`.
- `signature` module: HMAC-SHA1 and HMAC-SHA256 validation, URL variants (port added/removed,
  WHATWG normalisation, legacy querystring re-encode), `bodySHA256` JSON flow, WebSocket
  upgrades, SharedKey settings header, `Verdict` for logging.
- `signature::axum` (feature `axum`): `validate_twilio_form` middleware, `TwilioSignatureConfig`,
  `PublicUrl`, `ws_upgrade_guard`.
- `relay` module: incoming and outgoing frame types, lenient incoming parsing
  (`parse`, `parse_with_raw`), validating outgoing constructors.
- `rest` module: `Client`, `ClientConfig`, `Credentials`, `Form` (twilio-node-compatible
  encoding), `Endpoint`, `calls().create`, `messages().create`, edge/region host rewrite,
  `Error`/`ApiError`, `RetryPolicy` (`none()` default, `twilio_node()`).
- Feature `tracing`, examples `create_call`, `validate_webhook`, `relay_frames`.

### Policy
- MSRV 1.88, edition 2024; raised only with a minor version bump and a note here.
- `reqwest::Client` is in the public API of `rest`: a new reqwest major is a breaking change.
