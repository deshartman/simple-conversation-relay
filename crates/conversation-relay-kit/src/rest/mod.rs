//! A small Twilio REST client: create a call, send an SMS.
//!
//! Requests match twilio-node 6.4.0 on the wire: the same URL and basic auth, the same form
//! bytes (RFC 3986 percent-encoding, repeated keys for lists, see [`form`]), the same field
//! order, a 30 s timeout, no redirects, and the same edge/region host rewrite ([`rewrite_host`]).
//! A non-2xx status is an [`Error::Api`]; a 2xx body is decoded into [`Call`] or [`Message`]
//! (`sid`, `status`) with the whole JSON kept in [`Response::raw`].
//!
//! Retries are off by default; [`RetryPolicy::twilio_node`] retries HTTP 429 like twilio-node's
//! `autoRetry`.
//!
//! TLS comes from the `rustls` (default) or `native-tls` feature; with neither, only `http://`
//! base URLs work.
//!
//! ```no_run
//! use conversation_relay_kit::rest::{Client, ClientConfig, CreateCall, Credentials};
//!
//! # async fn demo() -> Result<(), conversation_relay_kit::rest::Error> {
//! let client = Client::new(ClientConfig::new(Credentials::auth_token(
//!     "ACxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
//!     "test_auth_token",
//! )))?;
//! let call = client
//!     .calls()
//!     .create(CreateCall::new("+15550100001", "+15550100002").twiml("<Response/>"))
//!     .await?;
//! println!("{}", call.data.sid);
//! # Ok(())
//! # }
//! ```

mod client;
mod config;
mod endpoint;
mod error;
pub mod form;
mod resources;
mod retry;

/// The `reqwest` client type accepted by [`ClientConfig::http_client`]. This is a deliberate
/// coupling: a major `reqwest` bump is a breaking change of this crate.
pub type HttpClient = reqwest::Client;

pub use client::Client;
pub use config::{
    ClientConfig, Credentials, DEFAULT_BASE_URL, DEFAULT_TIMEOUT, Secret, rewrite_host,
};
pub use endpoint::{Endpoint, Method, Response};
pub use error::{ApiError, Error};
pub use form::{Form, FormValue};
pub use resources::{Call, Calls, CreateCall, CreateMessage, HttpMethod, Message, Messages};
pub use retry::{RetryPolicy, SleepFuture};
