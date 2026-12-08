//! `LlmProvider` over `responses-stream` (OpenAI Responses). Phase 1 is the stub plus the offline SSE decoding the
//! U+2028 check runs through; the live provider comes in Phase 5.
use crate::service::provider::{LlmError, LlmProvider, TurnEvent, TurnRequest, TurnStream};
use async_trait::async_trait;
use responses_stream::{EventKind, replay::decode_sse_bytes};
use tokio_util::sync::CancellationToken;

pub struct OpenAiProvider;

#[async_trait]
impl LlmProvider for OpenAiProvider {
    async fn start_turn(&self, _req: TurnRequest, _cancel: CancellationToken) -> Result<TurnStream, LlmError> {
        Err(LlmError::NotImplemented("openai"))
    }
}

/// Decode a recorded or canned SSE byte stream into normalised events, through the crate's own decoder.
pub fn decode_recorded_stream(bytes: &[u8]) -> Vec<Result<TurnEvent, LlmError>> {
    decode_sse_bytes(bytes)
        .into_iter()
        .filter_map(|item| match item {
            Ok(event) => match event.into_kind() {
                EventKind::OutputTextDelta { delta, .. } => Some(Ok(TurnEvent::TextDelta(delta))),
                _ => None,
            },
            Err(e) => Some(Err(LlmError::Provider(e.to_string()))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phase 1 gate: a fixture delta containing U+2028 (a line separator in JavaScript, not in SSE) arrives intact.
    #[test]
    fn a_fixture_delta_containing_u2028_replays_through_the_adapter_intact() {
        let fixture = include_str!("../../tests/fixtures/sse/openai/text_multi_token.sse");
        let first_delta = fixture
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .find(|v| v["type"] == "response.output_text.delta")
            .expect("the fixture has a text delta");
        let original = first_delta["delta"].as_str().unwrap().to_string();
        let tricky = format!("{original}\u{2028}b\u{2029}c\u{85}d");
        let patched = fixture.replacen(
            &format!("\"delta\":{}", serde_json::to_string(&original).unwrap()),
            &format!("\"delta\":{}", serde_json::to_string(&tricky).unwrap()),
            1,
        );
        assert_ne!(patched, fixture, "the fixture's first delta was replaced");
        let texts: Vec<String> = decode_recorded_stream(patched.as_bytes())
            .into_iter()
            .filter_map(|e| match e {
                Ok(TurnEvent::TextDelta(t)) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts[0], tricky);
        // The same bytes with the separators written raw (not as JSON escapes) are not split either.
        let raw_json = patched.replacen("\\u2028", "\u{2028}", 1);
        assert!(decode_recorded_stream(raw_json.as_bytes()).iter().all(Result::is_ok));
    }
}
