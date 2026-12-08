//! `evaluateStatusCallback`: today a pass-through that logs, and the place a status policy would go.
use serde_json::Value;

/// The evaluated status callback, or `None` when there is nothing to do.
pub fn evaluate_status_callback(status_callback: &Value) -> Option<Value> {
    tracing::info!(target: "TwilioService", "Evaluating status callback: {status_callback}");
    let call_sid = status_callback.get("CallSid").map(crate::js::js_string).unwrap_or_else(|| "undefined".into());
    tracing::info!(target: "TwilioService", "Returning evaluated status callback for callSid: {call_sid}");
    Some(status_callback.clone())
}

#[cfg(test)]
mod tests {
    use crate::assets::CachedAssets;
    use crate::twilio::{CallRef, CallRequest, MessageRef, TwilioError, TwilioRest, make_outbound_call};
    use async_trait::async_trait;
    use serde_json::{Value, json};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Capture(Mutex<Vec<CallRequest>>);

    #[async_trait]
    impl TwilioRest for Capture {
        async fn create_call(&self, req: CallRequest) -> Result<CallRef, TwilioError> {
            self.0.lock().unwrap().push(req);
            Ok(CallRef { sid: "CA-test-sid".into(), instance: Value::Null })
        }
        async fn send_sms(&self, _: &str, _: &str, _: &str) -> Result<MessageRef, TwilioError> {
            unreachable!()
        }
    }

    async fn place_call() -> CallRequest {
        let assets = CachedAssets::from_server_config(
            json!({"ConversationRelay": {"Configuration": {"welcomeGreeting": "hi", "language": "en-AU"}}}),
        );
        let rest = Capture::default();
        make_outbound_call(&rest, "+61400000000", "example.test", "+61411111111", &assets, &Value::Null).await.unwrap();
        rest.0.lock().unwrap().remove(0)
    }

    #[tokio::test]
    async fn registers_a_status_callback_pointing_at_twilio_status_callback() {
        let req = place_call().await;
        assert_eq!(req.status_callback, "https://example.test/twilioStatusCallback");
        assert_eq!(req.status_callback_method, "POST");
    }

    #[tokio::test]
    async fn subscribes_to_the_events_needed_to_see_an_unanswered_call() {
        assert_eq!(place_call().await.status_callback_events, ["initiated", "ringing", "answered", "completed"]);
    }
}
