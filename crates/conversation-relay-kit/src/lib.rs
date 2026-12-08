//! Unofficial toolkit for a Twilio Conversation Relay voice server.
//!
//! Not affiliated with, endorsed by, or sponsored by Twilio Inc. "Twilio" and "Conversation
//! Relay" are trademarks of their owner and are used only to describe API compatibility.
//!
//! Scope: create a call, send an SMS, the TwiML verbs a Conversation Relay server emits,
//! webhook and WebSocket-upgrade signature validation, and the Conversation Relay WebSocket
//! frames. Nothing else.
//!
//! Modules, each behind its own Cargo feature and independent of the others:
//!
//! | Feature | Module | What it gives you |
//! |---|---|---|
//! | `twiml` | [`twiml`] | `VoiceResponse`, `Connect`, `ConversationRelay`, `Language`, `Parameter`, `Play`; byte-compatible with twilio-node 6.4.0. No dependencies. |
//! | `json` | [`twiml`] | `ConversationRelay::attrs_from_json` (enables `serde_json` with `preserve_order`). |
//! | `signature` | [`signature`] | `X-Twilio-Signature` validation for form and JSON webhooks and WebSocket upgrades. |
//! | `axum` | [`signature::axum`] | A `validate_twilio_form` middleware and a WebSocket upgrade guard. |
//! | `relay` | [`relay`] | Incoming and outgoing WebSocket frame types. |
//! | `rest` | [`rest`] | `calls().create`, `messages().create`, a generic `Endpoint` layer, retry policy. |
//! | `rustls` (default), `native-tls` | | TLS backend for `rest`. |
//! | `tracing` | | Log retries and rejected signatures (never secrets or bodies). |
//!
//! Behaviour follows twilio-node 6.4.0; see `NOTICE` and the README for known deviations.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(any(feature = "twiml", feature = "rest"))]
mod jsnum;
#[cfg(feature = "relay")]
pub mod relay;
#[cfg(feature = "rest")]
pub mod rest;
#[cfg(feature = "signature")]
pub mod signature;
#[cfg(feature = "twiml")]
pub mod twiml;
