//! Phase 3 stand-in for the HTTP bot, so the session has a service to talk to: POST `{sessionId, text}`, speak the text
//! that comes back. No auth header, timeout, size cap or abort on interrupt: Phase 4 replaces this with `HttpBot`.
use super::{CallEvent, EventDone, OutputSink, Service, ServiceOutput};
use std::sync::{Arc, Mutex};

pub struct StubBot(Arc<Inner>);

struct Inner {
    url: String,
    error_message: String,
    client: reqwest::Client,
    sink: Mutex<Option<OutputSink>>,
    session_id: Mutex<String>,
}

impl StubBot {
    pub fn new(url: String, error_message: String) -> Self {
        // Node's `fetch` ignores proxy variables, so this must too.
        let client = reqwest::Client::builder().no_proxy().build().expect("an HTTP client");
        Self(Arc::new(Inner { url, error_message, client, sink: Mutex::new(None), session_id: Mutex::new(crate::js::random_uuid()) }))
    }
}

impl Inner {
    fn emit(&self, out: ServiceOutput) {
        if let Some(sink) = self.sink.lock().unwrap().as_ref() {
            sink(out);
        }
    }
}

impl Service for StubBot {
    fn create_response_handler(&self, sink: OutputSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }

    fn handle_event(&self, event: CallEvent) -> Option<EventDone> {
        match event {
            CallEvent::Setup { setup, .. } => {
                if let Some(sid) = setup.get("callSid").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    *self.0.session_id.lock().unwrap() = sid.to_string();
                }
                None
            }
            CallEvent::Prompt { text, .. } => {
                let me = self.0.clone();
                let session_id = self.0.session_id.lock().unwrap().clone();
                Some(tokio::spawn(async move {
                    let body = serde_json::json!({"sessionId": session_id, "text": text});
                    let reply = async {
                        let res = me
                            .client
                            .post(&me.url)
                            .header("Content-Type", "application/json")
                            .header("Accept", "application/json")
                            .body(body.to_string())
                            .send()
                            .await
                            .map_err(|e| e.to_string())?;
                        if !res.status().is_success() {
                            return Err(format!("Bot returned HTTP {}", res.status().as_u16()));
                        }
                        let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
                        let raw = res.text().await.map_err(|e| e.to_string())?;
                        if content_type.contains("application/json") {
                            let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                            Ok(parsed.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string())
                        } else if content_type.contains("text/plain") && !raw.is_empty() {
                            Ok(raw)
                        } else {
                            Err("Unusable bot reply".to_string())
                        }
                    }
                    .await;
                    match reply {
                        Ok(token) => me.emit(ServiceOutput::Content { token, last: true }),
                        Err(e) => {
                            me.emit(ServiceOutput::Content { token: me.error_message.clone(), last: true });
                            me.emit(ServiceOutput::Error(e));
                        }
                    }
                    Ok(())
                }))
            }
            _ => None,
        }
    }

    fn cleanup(&self) {}
}
