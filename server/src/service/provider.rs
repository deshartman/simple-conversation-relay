//! The server-owned, wire-free LLM port. Implemented by exactly one adapter per crate (`adapters/openai.rs`,
//! `adapters/anthropic.rs`); the turn loops depend on this trait only. History is provider-native `Vec<Value>`.
use async_trait::async_trait;
use futures_util::Stream;
use serde_json::Value;
use std::pin::Pin;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub enum ToolChoice {
    Auto,
    None,
}

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub history: Vec<Value>,
    pub instructions: Value,
    pub tools: Vec<Value>,
    pub tool_choice: ToolChoice,
    pub effort: Option<String>,
}

/// What a turn reports, normalised across providers.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnEvent {
    TextDelta(String),
    ToolCallStarted {
        id: String,
        name: String,
    },
    ToolArgsDelta {
        id: String,
        json: String,
    },
    /// `id` is the call id the result is answered with; `item_id` is the provider's own id for the call item, when it has one
    /// (OpenAI's `fc_...`). `args` is the raw argument text, assembled and not yet parsed.
    ToolCallDone {
        id: String,
        item_id: Option<String>,
        name: String,
        args: String,
    },
    Completed {
        stop: Option<String>,
        raw_assistant: Vec<Value>,
    },
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum LlmError {
    #[error("{0}")]
    Provider(String),
    #[error("the {0} provider is not implemented yet")]
    NotImplemented(&'static str),
    /// The caller cancelled while the request was being sent.
    #[error("cancelled")]
    Cancelled,
}

pub type TurnStream = Pin<Box<dyn Stream<Item = Result<TurnEvent, LlmError>> + Send>>;

#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Build the request from the opaque history, instructions and tools, send it, and return normalised events.
    /// Dropping the returned stream drops the response body.
    async fn start_turn(&self, req: TurnRequest, cancel: CancellationToken) -> Result<TurnStream, LlmError>;
}
