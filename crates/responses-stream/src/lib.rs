//! Unofficial, lenient, streaming-only client pieces for the OpenAI Responses API.
//!
//! Not affiliated with, endorsed by, or sponsored by OpenAI.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod accumulate;
pub mod error;
pub mod event;
pub mod replay;
pub mod request;
pub mod sse;

pub use accumulate::{FunctionCall, FunctionCallAccumulator};
pub use error::Error;
pub use event::{ApiErrorBody, Event, EventKind, OutputItem, ResponseSummary, Usage};
pub use request::{Request, Tool, ToolChoice};
