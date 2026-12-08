//! Unofficial toolkit for a Twilio Conversation Relay voice server.
//!
//! Not affiliated with, endorsed by, or sponsored by Twilio Inc. "Twilio" and "Conversation
//! Relay" are trademarks of their owner and are used only to describe API compatibility.
//!
//! Modules, each behind its own Cargo feature:
//!
//! | Feature | Module | Status |
//! |---|---|---|
//! | `twiml` | [`twiml`] | implemented |
//! | `json` | `attrs_from_json` for [`twiml`] | implemented |
//! | `signature` | [`signature`] webhook and WebSocket signature validation | implemented |
//! | `relay` | [`relay`] WebSocket frame types | implemented |
//! | `rest` | create a call, send an SMS | planned |
//!
//! Behaviour follows twilio-node 6.4.0; see `NOTICE`.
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
