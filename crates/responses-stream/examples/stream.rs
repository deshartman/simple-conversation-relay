//! Print the text deltas of one streamed response.
//!
//! Reads `OPENAI_API_KEY` (and optionally `OPENAI_BASE_URL`, for example a LiteLLM
//! proxy) from the environment. Usage: `cargo run --example stream -- "your prompt"`.
//! Only run it against an endpoint you intend to call.

use futures_util::StreamExt;
use responses_stream::{Client, EventKind, Request};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), responses_stream::Error> {
    let prompt = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Say hello in five words.".to_owned());
    let model = std::env::var("MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned());

    let client = Client::from_env()?;
    let request =
        Request::new(model).input(vec![serde_json::json!({"role": "user", "content": prompt})]);

    let mut stream = client.stream(request).await?;
    while let Some(item) = stream.next().await {
        let event = item?;
        if let EventKind::OutputTextDelta { delta, .. } = event.kind() {
            print!("{delta}");
        }
    }
    println!();
    Ok(())
}
