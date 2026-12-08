//! Unofficial streaming client for the Anthropic Messages API.
//!
//! Unofficial community crate. Not affiliated with, endorsed by, or sponsored
//! by Anthropic, PBC.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

pub mod accumulator;
pub mod client;
pub mod error;
pub mod event;
pub mod message;
pub mod request;
pub mod retry;
pub mod sse;
pub mod stream;

pub use accumulator::Accumulator;
pub use client::{Client, ClientBuilder};
pub use error::{ApiErrorBody, Error, TimeoutKind};
pub use event::{Delta, StreamEvent, parse_frame};
pub use message::Message;
pub use request::{MessagesRequest, OutputConfig, SystemBlock, Tool, ToolChoice};
pub use retry::RetryConfig;
pub use sse::{RawFrame, SseParser};
pub use stream::MessageStream;
