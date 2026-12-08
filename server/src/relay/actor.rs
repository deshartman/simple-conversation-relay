//! One task per WebSocket owns the call: it receives every frame, service output, silence breach, status callback and
//! context switch through one inbox, so each state transition runs to completion before the next starts. Two small
//! tasks sit beside it: a reader that parses frames (bad ones are dropped, never fatal) and a writer that is the only
//! thing touching the socket's sink. Mirrors the `app.ws('/conversation-relay')` handler in `server.ts`.
use super::frames::{IncomingFrame, OutgoingFrame, SetupFrame};
use super::session::{Breach, Session, SessionOptions, reminder_text, resolve_call_languages};
use crate::service::{EventDone, ServiceOutput, create_response_service};
use crate::state::AppState;
use axum::extract::ws::{Message, WebSocket};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

pub enum SessionMsg {
    Frame {
        frame: Box<IncomingFrame>,
        raw: Value,
    },
    /// The socket closed or failed.
    Closed,
    Status(Value),
    Context {
        key: String,
        reply: oneshot::Sender<Option<EventDone>>,
    },
    Silence(u32),
    Reminder {
        count: u32,
        text: String,
    },
    Output(ServiceOutput),
    ToolDone(u64),
}

/// How the HTTP routes reach a live call (`wsSessionsMap`).
#[derive(Clone)]
pub struct SessionHandle(UnboundedSender<SessionMsg>);

impl SessionHandle {
    /// Report an evaluated status callback to the call. False when the call is gone.
    pub fn status(&self, status: Value) -> bool {
        self.0.send(SessionMsg::Status(status)).is_ok()
    }

    /// Ask the call's service to switch prompt. `None` when the call is gone; otherwise the handle to await.
    pub async fn switch_context(&self, key: String) -> Option<Option<EventDone>> {
        let (reply, answer) = oneshot::channel();
        self.0.send(SessionMsg::Context { key, reply }).ok()?;
        answer.await.ok()
    }
}

/// Known optional fields per frame type. Zod rejects a JSON `null` there (`.optional()` means absent or a value); the
/// kit reads it as absent, so the reader applies Node's rule.
fn has_null_known_field(raw: &Value) -> bool {
    let fields: &[&str] = match raw.get("type").and_then(Value::as_str) {
        Some("setup") => &[
            "sessionId",
            "callSid",
            "parentCallSid",
            "from",
            "to",
            "forwardedFrom",
            "callerName",
            "direction",
            "callType",
            "callStatus",
            "accountSid",
            "customParameters",
        ],
        Some("prompt") => &["lang", "last"],
        Some("interrupt") => &["utteranceUntilInterrupt", "durationUntilInterruptMs"],
        Some("info" | "error") => &["description"],
        _ => &[],
    };
    fields.iter().any(|f| raw.get(*f).is_some_and(Value::is_null))
}

async fn read_frames(mut stream: SplitStream<WebSocket>, inbox: UnboundedSender<SessionMsg>) {
    while let Some(message) = stream.next().await {
        let text = match message {
            Ok(Message::Text(t)) => t.as_str().to_string(),
            // `ws` hands Node a Buffer for binary frames and `JSON.parse` reads it as text.
            Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
            Ok(Message::Close(_)) => break,
            Ok(_) => continue,
            Err(e) => {
                tracing::error!(target: "WS", "WebSocket error: {e}");
                break;
            }
        };
        let raw: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(target: "WS", "Malformed JSON frame dropped: {e}");
                continue;
            }
        };
        let frame = match IncomingFrame::from_value(&raw) {
            Ok(IncomingFrame::Unknown(u)) => {
                tracing::error!(target: "WS", "Incoming frame failed validation (unknown type '{}') - frame: {raw}", u.type_);
                continue;
            }
            Ok(_) if has_null_known_field(&raw) => {
                tracing::error!(target: "WS", "Incoming frame failed validation (null in an optional field) - frame: {raw}");
                continue;
            }
            Ok(f) => f,
            Err(e) => {
                tracing::error!(target: "WS", "Incoming frame failed validation: {e} - frame: {raw}");
                continue;
            }
        };
        if inbox.send(SessionMsg::Frame { frame: Box::new(frame), raw }).is_err() {
            break;
        }
    }
    let _ = inbox.send(SessionMsg::Closed);
}

async fn write_frames(mut sink: SplitSink<WebSocket, Message>, mut frames: UnboundedReceiver<OutgoingFrame>) {
    while let Some(frame) = frames.recv().await {
        if sink.send(Message::Text(frame.to_json().into())).await.is_err() {
            break;
        }
    }
    // Flushes the closing handshake when the peer closed first.
    let _ = sink.close().await;
}

/// Run one accepted `/conversation-relay` socket to its end.
pub async fn serve(state: AppState, socket: WebSocket) {
    let (sink, stream) = socket.split();
    let (out, frames) = unbounded_channel();
    let (inbox, messages) = unbounded_channel();
    tokio::spawn(write_frames(sink, frames));
    tokio::spawn(read_frames(stream, inbox.clone()));
    Conn { state, inbox, out, session: None, registered_call_sid: None, registered_call_reference: None, next_tool_id: 0 }
        .run(messages)
        .await;
}

struct Conn {
    state: AppState,
    inbox: UnboundedSender<SessionMsg>,
    out: UnboundedSender<OutgoingFrame>,
    session: Option<Session>,
    registered_call_sid: Option<String>,
    registered_call_reference: Option<String>,
    next_tool_id: u64,
}

impl Conn {
    async fn run(mut self, mut messages: UnboundedReceiver<SessionMsg>) {
        while let Some(message) = messages.recv().await {
            if matches!(message, SessionMsg::Closed) {
                self.close();
                return;
            }
            self.on_message(message);
        }
    }

    fn on_message(&mut self, message: SessionMsg) {
        match message {
            SessionMsg::Frame { frame, raw } => self.on_frame(*frame, raw),
            SessionMsg::Status(status) => {
                if let Some(s) = &mut self.session {
                    s.handle_status(status);
                }
            }
            SessionMsg::Context { key, reply } => {
                let done = self.session.as_mut().and_then(|s| s.switch_context(key));
                let _ = reply.send(done);
            }
            SessionMsg::Silence(count) => self.on_silence(count),
            SessionMsg::Reminder { count, text } => {
                if let Some(s) = &mut self.session {
                    s.speak_reminder(count, text);
                }
            }
            SessionMsg::Output(output) => self.on_output(output),
            SessionMsg::ToolDone(id) => {
                if let Some(s) = &mut self.session {
                    s.tool_call_done(id);
                }
            }
            SessionMsg::Closed => {}
        }
    }

    fn on_frame(&mut self, frame: IncomingFrame, raw: Value) {
        let Some(session) = &mut self.session else {
            // The first frame must be `setup`; anything else is dropped and the next frame is judged the same way.
            let IncomingFrame::Setup(setup) = &frame else {
                tracing::error!(target: "WS", "First frame was '{}', expected 'setup' - dropping", frame.type_name());
                return;
            };
            if let Err(e) = self.start_session(setup, raw) {
                tracing::error!(target: "WS", "Error handling frame: {e}");
            }
            return;
        };
        session.handle_incoming(&frame);
    }

    /// Build the session from the first `setup` frame. The setup frame is fully consumed here; it is not passed on.
    fn start_session(&mut self, setup: &SetupFrame, raw: Value) -> Result<(), String> {
        let call_reference = setup.custom_parameters.as_ref().and_then(|p| p.get("callReference")).filter(|r| !r.is_empty());
        tracing::info!(target: "WS", "Session initialising. callReference={}", call_reference.unwrap_or("(none)"));
        let mut parameter_data = json!({});
        if let Some(reference) = call_reference {
            self.registered_call_reference = Some(reference.to_string());
            let entry = self.state.param_data.lock().unwrap().get(reference).map(|(props, _)| props.clone());
            parameter_data = json!({"requestData": entry.unwrap_or_else(|| json!({}))});
        }

        let active = self.state.assets.active_assets()?;
        // The service owns its prompt from the setup event; the transport loads none.
        let service = create_response_service(&self.state.config)?;

        // The declared <Language> codes double as the allow-list for automatic TTS switching, so the session resolves
        // against what this call's TwiML advertised. Whoever wrote the TwiML says so via <Parameter>s; the config is
        // only the fallback.
        let cr = self.state.assets.conversation_relay_config();
        let call_languages = resolve_call_languages(
            setup.custom_parameters.as_ref(),
            self.state.assets.languages().iter().map(|(code, _)| code.clone()).collect(),
            cr.get("ttsLanguage").and_then(Value::as_str).map(str::to_string),
        );
        tracing::info!(
            target: "WS",
            "Languages from {}: {} (tts={})",
            call_languages.source,
            if call_languages.languages.is_empty() { "(none)".to_string() } else { call_languages.languages.join(",") },
            call_languages.tts_language.as_deref().unwrap_or("-")
        );

        let inbox = self.inbox.clone();
        service.create_response_handler(Arc::new(move |output| {
            let _ = inbox.send(SessionMsg::Output(output));
        }));
        let out = self.out.clone();
        let breaches = self.inbox.clone();
        let mut session = Session::new(
            service,
            SessionOptions {
                call_sid: setup.call_sid.clone().filter(|s| !s.is_empty()),
                setup_data: raw,
                parameter_data,
                silence: active.silence_detection,
                initial_listen_mode: active.listen_mode_enabled,
                declared_languages: call_languages.languages,
                initial_tts_language: call_languages.tts_language,
            },
            Box::new(move |frame| {
                let _ = out.send(frame);
            }),
            move |count| {
                let _ = breaches.send(SessionMsg::Silence(count));
            },
        );
        if let Some(call_sid) = setup.call_sid.as_ref().filter(|s| !s.is_empty()) {
            self.registered_call_sid = Some(call_sid.clone());
            self.state.ws_sessions.insert(call_sid.clone(), SessionHandle(self.inbox.clone()));
        }
        session.setup();
        self.session = Some(session);
        Ok(())
    }

    fn on_silence(&mut self, count: u32) {
        let Some(session) = &mut self.session else { return };
        match session.silence_breach(count) {
            Breach::Handled => {}
            Breach::Remind { fallback, wording: None } => session.speak_reminder(count, fallback),
            Breach::Remind { fallback, wording } => {
                // The service gets 1.5 s to word it; the actor stays free meanwhile.
                let inbox = self.inbox.clone();
                tokio::spawn(async move {
                    let text = reminder_text(fallback, wording).await;
                    let _ = inbox.send(SessionMsg::Reminder { count, text });
                });
            }
        }
    }

    fn on_output(&mut self, output: ServiceOutput) {
        let Some(session) = &mut self.session else { return };
        match output {
            ServiceOutput::Content { token, last } => session.content(token, last),
            ServiceOutput::ToolResult { tool_type, data, reply } => {
                let _ = reply.send(session.tool_result(&tool_type, &data));
            }
            ServiceOutput::ToolCallStart { done } => {
                let id = self.next_tool_id;
                self.next_tool_id += 1;
                session.tool_call_start(id);
                let inbox = self.inbox.clone();
                tokio::spawn(async move {
                    let _ = done.await;
                    let _ = inbox.send(SessionMsg::ToolDone(id));
                });
            }
            ServiceOutput::Error(message) => tracing::error!(target: "Session", "ResponseService error: {message}"),
        }
    }

    /// The socket closed or failed: stop the session and forget the call.
    fn close(&mut self) {
        tracing::info!(target: "WS", "Client ws disconnected");
        if let Some(mut session) = self.session.take() {
            session.cleanup();
        }
        if let Some(call_sid) = self.registered_call_sid.take() {
            self.state.ws_sessions.remove(&call_sid);
        }
        if let Some(reference) = self.registered_call_reference.take() {
            self.state.param_data.lock().unwrap().remove(&reference);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_in_a_known_optional_field_is_invalid_as_in_zod() {
        for raw in [
            json!({"type": "prompt", "voicePrompt": "hi", "lang": null}),
            json!({"type": "prompt", "voicePrompt": "hi", "last": null}),
            json!({"type": "setup", "callSid": null}),
            json!({"type": "setup", "customParameters": null}),
            json!({"type": "interrupt", "utteranceUntilInterrupt": null}),
            json!({"type": "info", "description": null}),
        ] {
            assert!(has_null_known_field(&raw), "{raw}");
        }
    }

    #[test]
    fn a_null_in_an_unknown_field_passes_through_and_known_values_are_fine() {
        for raw in [
            json!({"type": "prompt", "voicePrompt": "hi", "lang": "en", "extra": null}),
            json!({"type": "setup", "callSid": "CA1", "somethingNew": null}),
            json!({"type": "dtmf", "digit": "1", "last": null}),
        ] {
            assert!(!has_null_known_field(&raw), "{raw}");
        }
    }
}
