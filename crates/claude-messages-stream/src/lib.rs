//! Unofficial streaming client for the Anthropic Messages API.
//!
//! Unofficial community crate. Not affiliated with, endorsed by, or sponsored
//! by Anthropic, PBC.
//!
//! One `POST /v1/messages` connection gives BOTH the live events (for text to
//! speech, say) AND the assembled final message (for the history):
//!
//! ```no_run
//! use claude_messages_stream::{Client, Delta, MessagesRequest, StreamEvent};
//! use futures_util::StreamExt;
//! use serde_json::json;
//!
//! # async fn demo() -> Result<(), claude_messages_stream::Error> {
//! let client = Client::builder()
//!     .api_key("sk-ant-...")
//!     .max_retries(1)
//!     .build()?;
//! let req = MessagesRequest::new(
//!     "claude-sonnet-4-5",
//!     256,
//!     vec![json!({"role": "user", "content": "Say hi"})],
//! );
//! let mut stream = client.stream(&req).await?;
//! while let Some(event) = stream.next().await {
//!     if let StreamEvent::ContentBlockDelta { delta: Delta::Text(t), .. } = event? {
//!         print!("{t}"); // live, as it arrives
//!     }
//! }
//! // Same connection: the assembled message, ready to append to the history.
//! let assistant_turn = stream.final_message()?.to_assistant_param();
//! # let _ = assistant_turn;
//! # Ok(())
//! # }
//! ```
//!
//! Highlights:
//! - Raw `serde_json::Value` at the boundaries that must round-trip (history
//!   in, content blocks out); unknown events, deltas and blocks are preserved.
//! - Timeouts match the official SDK: [`ClientBuilder::response_headers_timeout`]
//!   bounds only the wait for headers, [`ClientBuilder::idle_timeout`] only the
//!   gap between chunks, and there is no whole-body timeout.
//! - Retries only before the first body byte ([`RetryConfig`]).
//! - Opt-in Node SDK parity (defaults unchanged): [`ClientBuilder::auth_scheme`]
//!   (`Authorization: Bearer`), [`ClientBuilder::retry_after_success_headers`]
//!   (no retry after 2xx headers) and [`ClientBuilder::lenient_tool_input`]
//!   (the SDK's partial JSON parse, see [`partial_json`]).
//! - Dropping the [`MessageStream`] closes the connection (barge-in).
//! - [`hooks`] expose the exact request and SSE frames for parity tests; the
//!   `replay` feature feeds recorded `.sse` bytes through the real pipeline.
//!
//! Cargo features: `rustls` (default), `native-tls`, `tracing`, `replay`.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

pub mod accumulator;
pub mod client;
pub mod error;
pub mod event;
pub mod hooks;
pub mod message;
pub mod partial_json;
#[cfg(feature = "replay")]
pub mod replay;
pub mod request;
pub mod retry;
pub mod sse;
pub mod stream;

pub use accumulator::Accumulator;
pub use client::{AuthScheme, Client, ClientBuilder};
pub use error::{ApiErrorBody, Error, TimeoutKind};
pub use event::{Delta, StreamEvent, parse_frame};
pub use message::Message;
pub use request::{MessagesRequest, OutputConfig, SystemBlock, Tool, ToolChoice};
pub use retry::RetryConfig;
pub use sse::{RawFrame, SseParser};
pub use stream::MessageStream;
