//! Response services: the "brain" behind a call. A service gets call events from the session (or from `/conversation`)
//! and answers through an output sink (`ResponseService.d.ts`). `provider` is the server-owned `LlmProvider` port;
//! `http_bot` is the HTTP chatbot service; `openai` and `anthropic` are the two LLM turn loops.
use crate::relay::action::{ActionOutcome, ToolResult};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub mod anthropic;
pub mod common;
pub mod factory;
pub mod http_bot;
pub mod openai;
pub mod provider;

pub use factory::{ServiceDeps, create_response_service};

/// What the transport reports to a service. These are the server's own events, not raw frames: `info` and `error`
/// frames are transport noise, and `Status` is not a frame at all.
#[derive(Debug, Clone, PartialEq)]
pub enum CallEvent {
    /// The setup frame as received, and the request data stored for an outbound call (`{requestData: ...}`, or `{}`).
    Setup {
        setup: Value,
        parameters: Value,
    },
    Prompt {
        text: String,
        lang: Option<String>,
    },
    Dtmf {
        digit: String,
    },
    /// `heard` is what the caller actually heard before interrupting.
    Interrupt {
        heard: Option<String>,
    },
    /// An evaluated Twilio status callback.
    Status(Value),
    /// An operator request (`POST /updateResponseService`) to switch this call's prompt.
    Context {
        key: String,
    },
}

/// Everything a service says back. The sink is called synchronously from the service's own tasks.
pub enum ServiceOutput {
    /// Speak this token; `last` ends the reply.
    Content {
        token: String,
        last: bool,
    },
    /// A tool finished. The service waits on `reply` for what the transport did with the result's action (None when
    /// the result carried no action, or nobody is listening).
    ToolResult {
        tool_type: String,
        data: ToolResult,
        reply: oneshot::Sender<Option<ActionOutcome>>,
    },
    /// A tool call began. The text frame that ends the reply waits until `done` resolves (or is dropped).
    ToolCallStart {
        done: oneshot::Receiver<()>,
    },
    Error(String),
}

pub type OutputSink = Arc<dyn Fn(ServiceOutput) + Send + Sync>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum ServiceError {
    /// `POST /updateResponseService` named a context that does not exist (a 400).
    #[error("{0}")]
    ContextNotFound(String),
    #[error("{0}")]
    Other(String),
}

/// Resolves when a service has finished what an event started (a whole turn, for a prompt).
pub type EventDone = JoinHandle<Result<(), ServiceError>>;

/// A pending service-worded silence reminder.
pub type WordingFuture = BoxFuture<'static, Option<String>>;

pub trait Service: Send + Sync {
    /// Where this service sends its output. Called again when the owner changes (`/conversation` does it per request).
    fn create_response_handler(&self, sink: OutputSink);

    /// Handle one event. The synchronous part (cancelling a superseded turn, recording setup data) runs in the caller,
    /// in event order; the rest runs in a task the returned handle follows. Never blocks.
    fn handle_event(&self, event: CallEvent) -> Option<EventDone>;

    /// Optional wording for silence reminder `count` (1-based). The transport owns the policy; this only supplies
    /// words. None (the default) uses the configured wording.
    fn silence_reminder(&self, _count: u32) -> Option<WordingFuture> {
        None
    }

    /// Cancel anything in flight (the call ended).
    fn cleanup(&self);
}
