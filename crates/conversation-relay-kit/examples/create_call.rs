//! Place a call whose TwiML connects it to a Conversation Relay WebSocket, and send an SMS.
//!
//! This example talks to the real Twilio API and costs money, so it refuses to do anything
//! unless `CONFIRM_LIVE=yes` is set. Credentials come from `TWILIO_ACCOUNT_SID` and
//! `TWILIO_AUTH_TOKEN` (or `TWILIO_API_KEY` and `TWILIO_API_SECRET`); numbers from
//! `EXAMPLE_TO` and `EXAMPLE_FROM`. Never put credentials in this file.
//!
//! ```text
//! CONFIRM_LIVE=yes EXAMPLE_TO=+15550100001 EXAMPLE_FROM=+15550100002 \
//!   cargo run --example create_call
//! ```

use conversation_relay_kit::rest::ClientConfig;
use conversation_relay_kit::rest::{Client, CreateCall, CreateMessage, HttpMethod, RetryPolicy};
use conversation_relay_kit::twiml::{Connect, ConversationRelay, Language, VoiceResponse};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("CONFIRM_LIVE").as_deref() != Ok("yes") {
        eprintln!(
            "Set CONFIRM_LIVE=yes to place a real call (this costs money). Nothing was sent."
        );
        return Ok(());
    }
    let to = std::env::var("EXAMPLE_TO")?;
    let from = std::env::var("EXAMPLE_FROM")?;

    let config = ClientConfig::new(conversation_relay_kit::rest::Credentials::from_env()?)
        .edge_region_from_env()
        // Retry HTTP 429 like twilio-node's autoRetry; the default is a single attempt.
        .retry(RetryPolicy::twilio_node());
    let client = Client::new(config)?;

    let twiml = VoiceResponse::new()
        .connect(
            Connect::new()
                .action("https://example.com/handoff")
                .conversation_relay(
                    ConversationRelay::new("wss://example.com/relay")
                        .attr("welcomeGreeting", "Hello!")
                        .language(Language::new("en-US").tts_provider("Google")),
                ),
        )
        .to_xml()?;

    let call = client
        .calls()
        .create(
            CreateCall::new(&to, &from)
                .twiml(twiml)
                .status_callback("https://example.com/status")
                .status_callback_method(HttpMethod::Post)
                .status_callback_event(["initiated", "ringing", "answered", "completed"]),
        )
        .await?;
    println!("call {} is {:?}", call.data.sid, call.data.status);

    let sms = client
        .messages()
        .create(CreateMessage::new(&to, &from, "Call placed."))
        .await?;
    println!("message {}", sms.data.sid);
    Ok(())
}
