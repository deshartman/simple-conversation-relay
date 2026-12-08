//! Server-owned Twilio ports: REST, signature validation, and the shapes that cross them. The logic of `TwilioService`
//! (TwiML building, outbound calls) is in `connect`; the kit is only touched in `adapters/twilio/`.
use async_trait::async_trait;
use serde_json::Value;

pub mod connect;
pub mod status;

pub use connect::{ConnectSpec, LanguageSpec, build_connect_spec, connect_conversation_relay, make_outbound_call};

#[derive(Debug, Clone, PartialEq)]
pub struct CallRequest {
    pub to: String,
    pub from: String,
    pub twiml: String,
    pub record: bool,
    pub status_callback: String,
    pub status_callback_method: String,
    pub status_callback_events: Vec<String>,
}

/// What came back from creating a call: the SID and the JSON the Node server sent on (twilio-node's `CallInstance`).
#[derive(Debug, Clone)]
pub struct CallRef {
    pub sid: String,
    pub instance: Value,
}

#[derive(Debug, Clone)]
pub struct MessageRef {
    pub sid: String,
    pub instance: Value,
}

/// A failed Twilio call. The text is what the Node server put in its error replies (Twilio's own message).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct TwilioError(pub String);

#[async_trait]
pub trait TwilioRest: Send + Sync {
    async fn create_call(&self, req: CallRequest) -> Result<CallRef, TwilioError>;
    async fn send_sms(&self, to: &str, from: &str, body: &str) -> Result<MessageRef, TwilioError>;
}

/// Webhook and WebSocket-upgrade signature checks. `TWILIO_VALIDATE_WEBHOOKS=false` is an allow-all implementation.
pub trait SignatureValidator: Send + Sync {
    fn validate_webhook(&self, url: &str, params: &[(String, String)], signature: &str, settings: Option<&str>) -> bool;
    fn validate_ws(&self, url: &str, signature: &str) -> bool;
}
