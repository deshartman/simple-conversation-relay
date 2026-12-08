# Changelog

All notable changes to this project are documented here. The format follows Keep a Changelog.

## [Unreleased]

### Added
- `twiml` module: writer, JS-compatible attribute rendering, verbs, `attrs_from_json`.
- `rest` module: `Client`, `ClientConfig`, `Credentials`, `Form` (twilio-node-compatible encoding), `Endpoint`, `calls().create`, `messages().create`, edge/region host rewrite, `Error`/`ApiError`.
- `rest::RetryPolicy`: `none()` (default, one attempt) and `twilio_node()` (429 only, 3 retries, full jitter), injectable random source and sleeper.
- `signature::axum` (feature `axum`): `validate_twilio_form` middleware, `TwilioSignatureConfig`, `PublicUrl`, `ws_upgrade_guard`.
- Feature `tracing`: warnings on retries and rejected signatures (never secrets or bodies).
