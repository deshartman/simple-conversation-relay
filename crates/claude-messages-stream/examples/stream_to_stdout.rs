//! Print text deltas as they arrive, then the assembled message.
//!
//! `ANTHROPIC_API_KEY=... cargo run --example stream_to_stdout -- "Say hi"`
//! (makes a real API call; never run by the tests).

use std::io::Write;

use claude_messages_stream::{Client, Delta, MessagesRequest, StreamEvent};
use futures_util::StreamExt;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("ANTHROPIC_API_KEY")?;
    let prompt = std::env::args().nth(1).unwrap_or_else(|| "Say hi".into());
    let client = Client::new(key)?;
    let req = MessagesRequest::new(
        "claude-sonnet-4-5",
        256,
        vec![json!({"role": "user", "content": prompt})],
    );
    let mut stream = client.stream(&req).await?;
    while let Some(event) = stream.next().await {
        if let StreamEvent::ContentBlockDelta {
            delta: Delta::Text(text),
            ..
        } = event?
        {
            print!("{text}");
            std::io::stdout().flush()?;
        }
    }
    let message = stream.final_message()?;
    println!("\nstop_reason: {:?}", message.stop_reason);
    Ok(())
}
