//! Unofficial streaming client for the Anthropic Messages API.
//!
//! Unofficial community crate. Not affiliated with, endorsed by, or sponsored
//! by Anthropic, PBC.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

pub mod error;
pub mod sse;

pub use error::{ApiErrorBody, Error, TimeoutKind};
pub use sse::{RawFrame, SseParser};
