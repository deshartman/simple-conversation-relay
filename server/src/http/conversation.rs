//! `POST /conversation`: chat with the response service over plain HTTP, no call involved. A `sessionId` returned by an
//! earlier reply continues that conversation; anything else starts a new one.
use crate::js::{js_string, random_uuid};
use crate::relay::action::{ActionOutcome, CallAction};
use crate::service::{CallEvent, OutputSink, Service, ServiceError, ServiceOutput};
use crate::state::{AppState, CONVERSATION_SESSION_TTL};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;
use tokio::time::Instant;

/// There is no call here to speak a `say` action, so its text goes into the HTTP reply instead. For a non-empty `say`:
/// the text to append (with the same leading space the transport uses) and the spoken outcome. Anything else is left
/// unhandled.
pub fn say_for_http_reply(action: Option<&CallAction>) -> Option<(String, ActionOutcome)> {
    match action {
        Some(CallAction::Say { text })
            if !text.trim_matches(|c: char| c.is_whitespace() && c != '\u{85}' || c == '\u{feff}').is_empty() =>
        {
            let mut outcome = ActionOutcome::new(true, false);
            outcome.spoken = Some(true);
            Some((format!(" {text}"), outcome))
        }
        _ => None,
    }
}

/// The reply for one message. `Err` carries the text of the 500 response.
pub async fn chat(state: &AppState, session_id: Option<&Value>, message: &Value) -> Result<(String, String), String> {
    let existing = session_id.and_then(Value::as_str).and_then(|id| {
        let mut sessions = state.conversation_sessions.lock().unwrap();
        let now = Instant::now();
        // Sweep the idle ones here, as `/outboundCall` sweeps `param_data`; a use refreshes the clock.
        sessions.retain(|_, (_, used)| now.duration_since(*used) <= CONVERSATION_SESSION_TTL);
        sessions.get_mut(id).map(|(service, used)| {
            *used = now;
            (id.to_string(), service.clone())
        })
    });
    let (current_session_id, service): (String, Arc<dyn Service>) = match existing {
        Some((id, service)) => {
            tracing::info!(target: "Server", "/conversation: Using existing session {id}");
            (id, service)
        }
        None => {
            let id = random_uuid();
            let service = state.create_service()?;
            state.conversation_sessions.lock().unwrap().insert(id.clone(), (service.clone(), Instant::now()));
            tracing::info!(target: "Server", "/conversation: Created new session {id}");
            (id, service)
        }
    };

    // This request's handler replaces the previous one, as `createResponseHandler` did.
    let (tx, mut outputs) = unbounded_channel::<ServiceOutput>();
    let sink: OutputSink = Arc::new(move |output| {
        let _ = tx.send(output);
    });
    service.create_response_handler(sink);

    let mut response = String::new();
    let take = |output: ServiceOutput, response: &mut String| match output {
        ServiceOutput::Content { token, .. } => response.push_str(&token),
        ServiceOutput::ToolResult { tool_type, data, reply } => {
            tracing::info!(target: "Server", "/conversation: Tool executed: {tool_type}");
            let say = say_for_http_reply(data.action.as_ref());
            if let Some((append, _)) = &say {
                response.push_str(append);
            }
            let _ = reply.send(say.map(|(_, outcome)| outcome));
        }
        ServiceOutput::ToolCallStart { .. } => {}
        ServiceOutput::Error(message) => tracing::error!(target: "Server", "/conversation: Error: {message}"),
    };

    // The message is passed on as text; Node passed any truthy JSON value through untouched.
    let done = service.handle_event(CallEvent::Prompt { text: js_string(message), lang: None });
    let outcome = match done {
        Some(mut handle) => loop {
            tokio::select! {
                biased;
                Some(output) = outputs.recv() => take(output, &mut response),
                result = &mut handle => break result.unwrap_or_else(|e| Err(ServiceError::Other(e.to_string()))),
            }
        },
        None => Ok(()),
    };
    while let Ok(output) = outputs.try_recv() {
        take(output, &mut response);
    }
    outcome.map_err(|e| e.to_string())?;
    Ok((current_session_id, response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_a_non_empty_say_with_a_leading_space_and_reports_it_spoken() {
        let (append, outcome) = say_for_http_reply(Some(&CallAction::Say { text: "Here's your balance.".into() })).unwrap();
        assert_eq!(append, " Here's your balance.");
        assert_eq!(outcome, ActionOutcome { applied: true, terminal: false, spoken: Some(true), detail: None });
    }

    #[test]
    fn leaves_an_empty_or_whitespace_only_say_unhandled() {
        assert!(say_for_http_reply(Some(&CallAction::Say { text: String::new() })).is_none());
        assert!(say_for_http_reply(Some(&CallAction::Say { text: "  ".into() })).is_none());
    }

    #[test]
    fn leaves_other_actions_and_a_missing_action_unhandled() {
        assert!(say_for_http_reply(Some(&CallAction::EndCall { handoff_data: None })).is_none());
        assert!(say_for_http_reply(None).is_none());
    }
}
