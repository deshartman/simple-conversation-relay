//! `LlmProvider` over `claude-messages-stream` (Anthropic Messages). A stub until Phase 7.
use crate::service::provider::{LlmError, LlmProvider, TurnRequest, TurnStream};
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

/// The `anthropic-version` the crate sends by default; the Phase 0 recordings assert `main` sends the same value.
pub const ANTHROPIC_VERSION: &str = claude_messages_stream::client::DEFAULT_ANTHROPIC_VERSION;

pub struct AnthropicProvider;

#[async_trait]
impl LlmProvider for AnthropicProvider {
    async fn start_turn(&self, _req: TurnRequest, _cancel: CancellationToken) -> Result<TurnStream, LlmError> {
        Err(LlmError::NotImplemented("anthropic"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crate_default_matches_the_recorded_anthropic_version() {
        let recorded = include_str!("../../tests/fixtures/recordings/anthropic/anthropic_base_bare.json");
        assert!(recorded.contains(&format!("\"anthropic-version\": \"{ANTHROPIC_VERSION}\"")), "{ANTHROPIC_VERSION}");
    }
}
