//! Unofficial, lenient, streaming-only client pieces for the OpenAI Responses API.
//!
//! Not affiliated with, endorsed by, or sponsored by OpenAI.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod accumulate;
pub mod client;
pub mod config;
pub mod error;
pub mod event;
mod pipeline;
pub mod replay;
pub mod request;
pub mod retry;
pub mod sse;
pub mod stream;
mod transport;

pub use accumulate::{FunctionCall, FunctionCallAccumulator};
pub use client::{Client, ClientBuilder, RequestInfo, ResponseMeta};
pub use config::{ApiKey, ClientConfig};
pub use error::{Error, TimeoutKind};
pub use event::{ApiErrorBody, Event, EventKind, OutputItem, ResponseSummary, Usage};
pub use request::{Request, Tool, ToolChoice};
pub use retry::RetryConfig;
pub use sse::RawFrame;
pub use stream::{RawFrameStream, ResponseStream};
