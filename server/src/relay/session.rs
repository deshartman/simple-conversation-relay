//! `ConversationRelaySession`: the per-call state machine. Owns listen mode, the silence handler, the deferred `end`
//! frame, the declared languages and the in-flight tool set, and is the only thing that decides what goes out on the
//! wire. It is synchronous and does no I/O: frames leave through the `send` callback and service events go to the
//! `Service`, so one task (the actor, `relay/actor.rs`) can own it and every transition happens inside one `match`.
use super::action::{ActionOutcome, CallAction, ToolResult};
use super::frames::{CustomParameters, EndFrame, IncomingFrame, LanguageFrame, OutgoingFrame, PlayFrame, SendDigitsFrame, TextFrame};
use super::silence::SilenceHandler;
use crate::assets::SilenceDetection;
use crate::service::{CallEvent, EventDone, Service, WordingFuture};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// How long a silence reminder waits for service wording before the configured wording is spoken. Enforced here, not
/// trusted to the service: the caller is already waiting, and a hung service must not swallow the reminder.
pub const SILENCE_WORDING_TIMEOUT: Duration = Duration::from_millis(1500);

/// `<Parameter>` names the TwiML author uses to tell the session which `<Language>` codes and opening `ttsLanguage` the
/// call was set up with. The setup frame carries neither.
pub const CALL_LANGUAGES_PARAM: &str = "crLanguages";
pub const CALL_TTS_LANGUAGE_PARAM: &str = "crTtsLanguage";

#[derive(Debug, Clone, PartialEq)]
pub struct CallLanguages {
    pub languages: Vec<String>,
    pub tts_language: Option<String>,
    /// `"call"` when it came from the TwiML's parameters, `"config"` for the transport's own config.
    pub source: &'static str,
}

/// JS `String.prototype.trim`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() && c != '\u{85}' || c == '\u{feff}')
}

/// The call's declared languages and opening TTS language: from the TwiML's `<Parameter>`s when present, otherwise the
/// transport's own config.
pub fn resolve_call_languages(
    custom_parameters: Option<&CustomParameters>,
    fallback_languages: Vec<String>,
    fallback_tts_language: Option<String>,
) -> CallLanguages {
    let param = |name: &str| custom_parameters.and_then(|p| p.get(name));
    let declared: Vec<String> = param(CALL_LANGUAGES_PARAM)
        .map(|raw| raw.split(',').map(|c| js_trim(c).to_string()).filter(|c| !c.is_empty()).collect())
        .unwrap_or_default();
    if !declared.is_empty() {
        let tts = param(CALL_TTS_LANGUAGE_PARAM).filter(|t| !t.is_empty()).map(str::to_string).or(fallback_tts_language);
        return CallLanguages { languages: declared, tts_language: tts, source: "call" };
    }
    CallLanguages { languages: fallback_languages, tts_language: fallback_tts_language, source: "config" }
}

pub type FrameSender = Box<dyn Fn(OutgoingFrame) + Send + Sync>;

pub struct SessionOptions {
    pub call_sid: Option<String>,
    /// The call's setup frame and the stored request data of an outbound call, reported to the service on `setup()`.
    pub setup_data: Value,
    pub parameter_data: Value,
    pub silence: SilenceDetection,
    pub initial_listen_mode: bool,
    /// `<Language>` codes the TwiML declared: the allow-list for automatic TTS switching and for `language` actions.
    pub declared_languages: Vec<String>,
    /// The `ttsLanguage` the TwiML opened on, so an already-active code is not re-sent.
    pub initial_tts_language: Option<String>,
}

/// What a silence breach asks the actor to do next.
pub enum Breach {
    /// Nothing more (the count was past the last reminder, or the call was ended).
    Handled,
    /// Speak a reminder: `fallback` unless the service words it (see `reminder_text`).
    Remind { fallback: String, wording: Option<WordingFuture> },
}

/// The wording to speak: the service's if it answers within `SILENCE_WORDING_TIMEOUT` with something non-empty.
pub async fn reminder_text(fallback: String, wording: Option<WordingFuture>) -> String {
    let Some(wording) = wording else { return fallback };
    match tokio::time::timeout(SILENCE_WORDING_TIMEOUT, wording).await {
        Ok(Some(text)) if !text.is_empty() => text,
        _ => fallback,
    }
}

/// A `text` frame with `last: true` waiting for tool calls that were in flight when it was produced.
struct WaitingText {
    ids: Vec<u64>,
    token: String,
    /// Arm the silence clock once this text has gone out (the end of a reply, not a reminder).
    arm: bool,
}

pub struct Session {
    service: Arc<dyn Service>,
    send: FrameSender,
    setup_data: Value,
    parameter_data: Value,
    log_prefix: String,
    silence: Option<SilenceHandler>,
    /// Default reminder wording; its length is the number of reminders before ending.
    silence_messages: Vec<String>,
    /// Detected primary tag (`fr`) -> declared code (`fr-FR`). The first declaration wins.
    tts_by_tag: HashMap<String, String>,
    declared_languages: Vec<String>,
    active_tts_language: Option<String>,
    manual_language_override: bool,
    listen_mode: bool,
    suppressed_count: u32,
    pending_terminal: Option<EndFrame>,
    in_flight: Vec<u64>,
    waiting: Vec<WaitingText>,
    /// The silence clock is waiting for the agent to stop speaking before it starts.
    silence_armed: bool,
    agent_speaking: bool,
}

fn primary_tag(code: &str) -> String {
    code.split('-').next().unwrap_or("").to_lowercase()
}

/// Outgoing frame types suppressed while listen mode is on. `sendDigits` and `end` are deliberately excluded: DTMF
/// navigation and call termination must always work.
fn gated_by_listen_mode(frame: &OutgoingFrame) -> bool {
    match frame {
        OutgoingFrame::Text(_) | OutgoingFrame::Play(_) | OutgoingFrame::Language(_) => true,
        OutgoingFrame::Custom(m) => m.get("type").and_then(Value::as_str) == Some("language"),
        _ => false,
    }
}

impl Session {
    pub fn new(
        service: Arc<dyn Service>,
        opts: SessionOptions,
        send: FrameSender,
        on_breach: impl Fn(u32) + Send + Sync + 'static,
    ) -> Self {
        let mut tts_by_tag = HashMap::new();
        let mut declared_languages: Vec<String> = vec![];
        for code in opts.declared_languages {
            tts_by_tag.entry(primary_tag(&code)).or_insert_with(|| code.clone());
            if !declared_languages.contains(&code) {
                declared_languages.push(code);
            }
        }
        // Silence policy is the transport's, whatever the back end: remind once per configured message, then end the call.
        let silence_on = opts.silence.is_on();
        if opts.silence.enabled && !silence_on {
            tracing::error!(
                target: "Session",
                "Call SID: {}] SilenceDetection is enabled without a positive secondsThreshold; silence detection is off",
                opts.call_sid.as_deref().unwrap_or("unknown")
            );
        }
        let silence = silence_on.then(|| SilenceHandler::new(true, opts.silence.seconds_threshold, on_breach));
        // Starting in listen mode must mirror the runtime `set_listen_mode` path and disarm silence detection. Otherwise
        // the reminders are swallowed (they are `text` frames, which listen mode gates) while the terminal `end` frame is
        // not gated, and the call is hung up with no audible warning.
        if opts.initial_listen_mode
            && let Some(s) = &silence
        {
            s.set_enabled(false);
        }
        let log_prefix = format!("Call SID: {}]", opts.call_sid.as_deref().unwrap_or("unknown"));
        tracing::info!(
            target: "Session",
            "{log_prefix} constructed (listenMode={}, silence={})",
            opts.initial_listen_mode,
            silence.as_ref().is_some_and(|s| s.is_enabled())
        );
        Self {
            service,
            send,
            setup_data: opts.setup_data,
            parameter_data: opts.parameter_data,
            log_prefix,
            silence,
            silence_messages: opts.silence.messages,
            tts_by_tag,
            declared_languages,
            active_tts_language: opts.initial_tts_language,
            manual_language_override: false,
            listen_mode: opts.initial_listen_mode,
            suppressed_count: 0,
            pending_terminal: None,
            in_flight: vec![],
            waiting: vec![],
            silence_armed: false,
            agent_speaking: false,
        }
    }

    pub fn is_listen_mode(&self) -> bool {
        self.listen_mode
    }

    pub fn suppressed_count(&self) -> u32 {
        self.suppressed_count
    }

    pub fn is_silence_enabled(&self) -> bool {
        self.silence.as_ref().is_some_and(|s| s.is_enabled())
    }

    // ---- lifecycle ---------------------------------------------------------------------------------------------

    /// Report the setup to the service, which owns what (if anything) the model is told, and arm the silence clock.
    pub fn setup(&mut self) -> Option<EventDone> {
        let done = self.service.handle_event(CallEvent::Setup { setup: self.setup_data.clone(), parameters: self.parameter_data.clone() });
        // The welcome greeting is agent speech: the clock starts when it ends.
        self.arm_silence();
        tracing::info!(target: "Session", "{} Setup complete", self.log_prefix);
        done
    }

    /// An evaluated Twilio status callback for this call.
    pub fn handle_status(&mut self, status: Value) -> Option<EventDone> {
        self.service.handle_event(CallEvent::Status(status))
    }

    /// An operator request to switch this call's prompt; the service resolves `key`.
    pub fn switch_context(&mut self, key: String) -> Option<EventDone> {
        self.service.handle_event(CallEvent::Context { key })
    }

    /// Every validated incoming frame after `setup`.
    pub fn handle_incoming(&mut self, frame: &IncomingFrame) {
        // `info` frames carry speaker events (handled below) and never count as signs of life. A prompt means the
        // LLM/tools now work: no clock until the reply has been spoken. Any other frame is a sign of life: cancel a
        // pending arm and restart the clock.
        if matches!(frame, IncomingFrame::Prompt(_)) {
            self.cancel_silence_arm();
            if let Some(s) = &self.silence {
                s.stop();
            }
        } else if !matches!(frame, IncomingFrame::Info(_)) {
            self.cancel_silence_arm();
            if let Some(s) = &self.silence {
                s.reset();
            }
        }
        let prefix = &self.log_prefix;
        match frame {
            // The first setup was consumed when the session was built; a second one on the same socket is ignored.
            IncomingFrame::Setup(_) => tracing::info!(target: "Session", "{prefix} Duplicate setup ignored"),
            IncomingFrame::Prompt(p) => {
                tracing::info!(target: "Session", "{prefix} PROMPT: {}", p.voice_prompt);
                self.auto_switch_tts_language(p.lang.as_deref());
                self.service.handle_event(CallEvent::Prompt { text: p.voice_prompt.clone(), lang: p.lang.clone() });
            }
            IncomingFrame::Dtmf(d) => {
                tracing::info!(target: "Session", "{prefix} DTMF: {}", d.digit);
                self.service.handle_event(CallEvent::Dtmf { digit: d.digit.clone() });
            }
            IncomingFrame::Interrupt(i) => {
                tracing::info!(
                    target: "Session",
                    "{prefix} INTERRUPT: {}",
                    i.utterance_until_interrupt.as_deref().unwrap_or("undefined")
                );
                self.service.handle_event(CallEvent::Interrupt { heard: i.utterance_until_interrupt.clone() });
            }
            // Otherwise quiet: info frames are frequent.
            IncomingFrame::Info(i) => {
                if i.extra.get("name").and_then(Value::as_str) == Some("agentSpeaking") {
                    self.on_agent_speaking(i.extra.get("value").and_then(Value::as_str) == Some("on"));
                }
            }
            IncomingFrame::Error(e) => {
                tracing::error!(target: "Session", "{prefix} ERROR: {}", e.description.as_deref().unwrap_or("undefined"))
            }
            other => tracing::error!(target: "Session", "{prefix} Unknown incoming type: {}", other.type_name()),
        }
    }

    pub fn cleanup(&mut self) {
        self.cancel_silence_arm();
        if let Some(s) = &self.silence {
            s.stop();
        }
        self.service.cleanup();
        tracing::info!(target: "Session", "{} Cleaned up", self.log_prefix);
    }

    // ---- outgoing: the single path back to Twilio --------------------------------------------------------------

    /// Ship a frame. Listen mode suppresses text, play and language; sendDigits and end always go through.
    fn send_response(&mut self, frame: OutgoingFrame) {
        if self.listen_mode && gated_by_listen_mode(&frame) {
            self.suppressed_count += 1;
            tracing::info!(
                target: "Session",
                "{} Suppressed {} frame (listen mode, total={})",
                self.log_prefix,
                frame_type(&frame),
                self.suppressed_count
            );
            return;
        }
        (self.send)(frame);
    }

    /// Send a text token. A `last` token waits for the tool calls in flight when it was produced, so tool-dispatched
    /// terminal frames have a chance to land in `pending_terminal`. After the text frame, a stashed terminal frame is flushed.
    pub fn send_text(&mut self, token: String, last: bool) {
        self.send_text_arming(token, last, false);
    }

    /// `send_text`, and when `arm` is set, arm the silence clock once the text has gone out.
    fn send_text_arming(&mut self, token: String, last: bool, arm: bool) {
        if last && !self.in_flight.is_empty() {
            self.waiting.push(WaitingText { ids: self.in_flight.clone(), token, arm });
            return;
        }
        self.emit_text(token, last, arm);
    }

    fn emit_text(&mut self, token: String, last: bool, arm: bool) {
        self.send_response(TextFrame::new(token).last(last).into());
        if last && let Some(terminal) = self.pending_terminal.take() {
            tracing::info!(target: "Session", "{} Flushing deferred terminal frame: {}", self.log_prefix, OutgoingFrame::End(terminal.clone()).to_json());
            self.send_response(terminal.into());
        }
        if arm {
            self.arm_silence();
        }
    }

    pub fn send_digits(&mut self, digits: &str) {
        if let Ok(frame) = SendDigitsFrame::new(digits) {
            self.send_response(frame.into());
        }
    }

    /// End the call immediately. Bypasses listen-mode gating and the terminal deferral. A string is sent as is, anything
    /// else as its JSON text.
    pub fn end_call(&mut self, handoff: Option<&Value>) {
        let mut frame = EndFrame::new();
        frame.handoff_data = handoff.map(|h| match h {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        self.send_response(frame.into());
    }

    // ---- state controls ----------------------------------------------------------------------------------------

    pub fn set_listen_mode(&mut self, enabled: bool) {
        self.listen_mode = enabled;
        if let Some(s) = &self.silence {
            s.set_enabled(!enabled);
            if !enabled {
                s.reset();
            }
        }
        tracing::info!(target: "Session", "{} Listen-mode {}", self.log_prefix, if enabled { "enabled" } else { "disabled" });
    }

    pub fn set_silence_detection(&mut self, enabled: bool) {
        let Some(s) = &self.silence else {
            tracing::info!(target: "Session", "{} setSilenceDetection no-op (silence disabled at session construction)", self.log_prefix);
            return;
        };
        s.set_enabled(enabled);
        if enabled {
            s.reset();
        }
    }

    /// The detected language is reported on every prompt when transcriptionLanguage is `multi`, but never acted on.
    /// This maps the detected primary tag (`fr`) onto a declared code (`fr-FR`) and switches TTS so the reply is spoken
    /// with that language's voice. transcriptionLanguage is left on `multi`: pinning STT would end detection.
    fn auto_switch_tts_language(&mut self, detected: Option<&str>) {
        if self.manual_language_override {
            return;
        }
        let Some(detected) = detected.filter(|d| !d.is_empty()) else { return };
        let Some(code) = self.tts_by_tag.get(&primary_tag(detected)).cloned() else { return };
        if self.active_tts_language.as_deref() == Some(code.as_str()) {
            return;
        }
        tracing::info!(target: "Session", "{} Detected '{detected}' - switching ttsLanguage to {code}", self.log_prefix);
        self.active_tts_language = Some(code.clone());
        if let Ok(frame) = LanguageFrame::new(Some(&code), None) {
            self.send_response(frame.into());
        }
    }

    // ---- silence -----------------------------------------------------------------------------------------------

    /// The agent has finished a reply (or the greeting is about to play): start the silence clock once it stops
    /// speaking. TTS runs long after the LLM finishes streaming, so the clock must not start on `prompt` or on the last
    /// token. Speaking now: the `off` starts the clock. Quiet now: start at once; if the reply's `on` arrives later,
    /// `on_agent_speaking` stops the clock again and waits for the `off`.
    fn arm_silence(&mut self) {
        if self.silence.is_none() {
            return;
        }
        self.silence_armed = true;
        if !self.agent_speaking {
            self.start_silence_clock();
        }
    }

    fn cancel_silence_arm(&mut self) {
        self.silence_armed = false;
    }

    fn start_silence_clock(&mut self) {
        self.cancel_silence_arm();
        if let Some(s) = &self.silence {
            s.reset();
        }
        tracing::info!(target: "Session", "{} Silence clock started", self.log_prefix);
    }

    /// Twilio `agentSpeaking` info frame. Not armed (e.g. a reminder is playing): state only.
    fn on_agent_speaking(&mut self, on: bool) {
        self.agent_speaking = on;
        if on {
            // The clock started before this reply's speech did (`last: true` beat the `on`). No reminder has fired, so
            // this is the reply, not a reminder: stop and wait for its `off`.
            if !self.silence_armed
                && let Some(s) = self.silence.as_ref().filter(|s| s.is_running_without_breach())
            {
                s.stop();
                self.silence_armed = true;
            }
        } else if self.silence_armed {
            self.start_silence_clock();
        }
    }

    /// Breach `count` of continuous silence. Breaches 1..n speak reminder n; breach n+1 ends the call. The service may
    /// reword a reminder but cannot skip it or change when the call ends.
    pub fn silence_breach(&mut self, count: u32) -> Breach {
        let index = (count as usize).wrapping_sub(1);
        let Some(fallback) = self.silence_messages.get(index).cloned() else {
            if count as usize == self.silence_messages.len() + 1 {
                tracing::info!(target: "Session", "{} Silence terminal - ending call", self.log_prefix);
                self.end_call(Some(&json!({"reasonCode": "unresponsive", "reason": "The caller was not speaking"})));
            }
            return Breach::Handled;
        };
        Breach::Remind { fallback, wording: self.service.silence_reminder(count) }
    }

    pub fn speak_reminder(&mut self, count: u32, text: String) {
        tracing::info!(target: "Session", "{} Silence reminder {count}: \"{text}\"", self.log_prefix);
        self.send_text(text, true);
    }

    // ---- the service's side ------------------------------------------------------------------------------------

    /// A streamed token from the service.
    pub fn content(&mut self, token: String, last: bool) {
        // The reply is not finished until its `last` text has waited for in-flight tools. Armed here, not in
        // `send_text`: silence reminders also send `last: true`.
        self.send_text_arming(token, last, last);
    }

    /// A tool finished: apply its action, if any, and say what was done.
    pub fn tool_result(&mut self, tool_type: &str, data: &ToolResult) -> Option<ActionOutcome> {
        tracing::info!(target: "Session", "{} Tool result: {tool_type}", self.log_prefix);
        data.action.as_ref().map(|action| self.apply_action(action, tool_type))
    }

    /// A tool call began; the `last` text waits for it. `id` identifies the call in `tool_call_done`.
    pub fn tool_call_start(&mut self, id: u64) {
        self.in_flight.push(id);
    }

    pub fn tool_call_done(&mut self, id: u64) {
        self.in_flight.retain(|i| *i != id);
        for w in &mut self.waiting {
            w.ids.retain(|i| *i != id);
        }
        while let Some(pos) = self.waiting.iter().position(|w| w.ids.is_empty()) {
            let w = self.waiting.remove(pos);
            self.emit_text(w.token, true, w.arm);
        }
    }

    /// What a call action means on the wire: the only place tools' effects become frames, and the only place that knows
    /// which action ends the call.
    fn apply_action(&mut self, action: &CallAction, tool_type: &str) -> ActionOutcome {
        match action {
            CallAction::ListenMode { enabled } => {
                self.set_listen_mode(*enabled);
                ActionOutcome::new(true, false)
            }
            CallAction::Silence { enabled } => {
                self.set_silence_detection(*enabled);
                ActionOutcome::new(true, false)
            }
            CallAction::Language { tts_language, transcription_language } => {
                // Twilio rejects a code the TwiML did not declare, so resolve each one against the declared list.
                let tts = self.resolve_declared_language(tts_language.as_deref(), tool_type);
                let stt = self.resolve_declared_language(transcription_language.as_deref(), tool_type);
                let (Some(tts), Some(stt)) = (tts, stt) else {
                    let mut o = ActionOutcome::new(false, false);
                    o.detail = Some(format!("This call only supports: {}", self.declared_languages.join(", ")));
                    return o;
                };
                // An empty string is falsy in JS: it adds no field.
                let tts_field = tts.clone().filter(|t| !t.is_empty());
                let stt_field = stt.clone().filter(|t| !t.is_empty());
                match LanguageFrame::new(tts_field.as_deref(), stt_field.as_deref()) {
                    Ok(frame) => self.send_response(frame.into()),
                    // Node's outgoing schema lets a `language` frame carry neither field.
                    Err(_) => self.send_response(OutgoingFrame::Custom(Map::from_iter([("type".to_string(), json!("language"))]))),
                }
                // An explicit switch (the caller asked) wins for the rest of the call; without this, automatic detection
                // would flip TTS straight back on the next prompt.
                self.manual_language_override = true;
                if let Some(t) = tts.as_ref().filter(|t| !t.is_empty()) {
                    self.active_tts_language = Some(t.clone());
                }
                let mut substituted = vec![];
                if tts != *tts_language {
                    substituted.push(format!("{} -> {}", js_undefined(tts_language), js_undefined(&tts)));
                }
                if stt != *transcription_language {
                    substituted.push(format!("{} -> {}", js_undefined(transcription_language), js_undefined(&stt)));
                }
                let mut outcome = ActionOutcome::new(true, false);
                if !substituted.is_empty() {
                    outcome.detail = Some(format!("Used the call's language: {}", substituted.join(", ")));
                }
                outcome
            }
            CallAction::Say { text } => {
                // Spoken as-is, not re-generated. The leading space keeps it from running into the model's filler
                // ("let me check.Here's"). `last: false`: the service still ends the turn with last:true.
                if js_trim(text).is_empty() {
                    let mut o = ActionOutcome::new(false, false);
                    o.detail = Some("There was no text to speak".into());
                    return o;
                }
                // send_response drops text frames in listen mode; do not claim it was heard.
                if self.listen_mode {
                    let mut o = ActionOutcome::new(false, false);
                    o.detail = Some("Listen mode is on, so the reply was not spoken to the caller".into());
                    return o;
                }
                self.send_response(TextFrame::new(format!(" {text}")).last(false).into());
                let mut o = ActionOutcome::new(true, false);
                o.spoken = Some(true);
                o
            }
            CallAction::EndCall { handoff_data } => {
                let mut frame = EndFrame::new();
                frame.handoff_data = handoff_data.clone();
                // Terminal frames wait for the final text token, so the farewell is not cut off mid-sentence.
                tracing::info!(target: "Session", "{} Deferring terminal frame from '{tool_type}' until farewell flush", self.log_prefix);
                self.pending_terminal = Some(frame);
                ActionOutcome::new(true, true)
            }
            CallAction::SendDigits { digits } => match SendDigitsFrame::new(digits.clone()) {
                Ok(frame) => {
                    self.send_response(frame.into());
                    ActionOutcome::new(true, false)
                }
                Err(e) => {
                    tracing::error!(target: "Session", "{} Tool '{tool_type}' produced invalid frame: {e}", self.log_prefix);
                    ActionOutcome::new(false, false)
                }
            },
            CallAction::Play { source, loop_, interruptible, preemptible } => {
                let mut frame = PlayFrame::new(source.clone());
                if let Some(n) = loop_ {
                    // The outgoing schema: an integer of at least 0.
                    if !(n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX)) {
                        tracing::error!(target: "Session", "{} Tool '{tool_type}' produced invalid frame: loop must be an integer >= 0", self.log_prefix);
                        return ActionOutcome::new(false, false);
                    }
                    frame = frame.loop_(*n as u32);
                }
                if let Some(v) = interruptible {
                    frame = frame.interruptible(*v);
                }
                if let Some(v) = preemptible {
                    frame = frame.preemptible(*v);
                }
                self.send_response(frame.into());
                ActionOutcome::new(true, false)
            }
        }
    }

    /// A declared code for `code`: itself if declared, else the declared code with the same primary tag. `Some(None)`
    /// passes an absent code through; `None` means no declared match, so the action is dropped. With no declared list,
    /// every code passes.
    fn resolve_declared_language(&self, code: Option<&str>, tool_type: &str) -> Option<Option<String>> {
        let Some(code) = code else { return Some(None) };
        if code == "multi" || self.declared_languages.is_empty() || self.declared_languages.iter().any(|d| d == code) {
            return Some(Some(code.to_string()));
        }
        if let Some(m) = self.tts_by_tag.get(&primary_tag(code)) {
            tracing::info!(target: "Session", "{} Tool '{tool_type}' asked for {code} - using declared {m}", self.log_prefix);
            return Some(Some(m.clone()));
        }
        tracing::error!(
            target: "Session",
            "{} Tool '{tool_type}' asked for undeclared language {code} - declared: {}",
            self.log_prefix,
            self.declared_languages.join(", ")
        );
        None
    }
}

fn js_undefined(v: &Option<String>) -> &str {
    v.as_deref().unwrap_or("undefined")
}

fn frame_type(frame: &OutgoingFrame) -> &str {
    match frame {
        OutgoingFrame::Text(_) => "text",
        OutgoingFrame::Play(_) => "play",
        OutgoingFrame::SendDigits(_) => "sendDigits",
        OutgoingFrame::Language(_) => "language",
        OutgoingFrame::End(_) => "end",
        _ => "custom",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{EventDone, OutputSink};
    use serde_json::json;
    use std::sync::Mutex;

    type Reminder = Box<dyn Fn(u32) -> Option<WordingFuture> + Send + Sync>;

    #[derive(Default)]
    struct FakeService {
        events: Mutex<Vec<CallEvent>>,
        reminder: Mutex<Option<Reminder>>,
    }

    impl Service for FakeService {
        fn create_response_handler(&self, _sink: OutputSink) {}
        fn handle_event(&self, event: CallEvent) -> Option<EventDone> {
            self.events.lock().unwrap().push(event);
            None
        }
        fn silence_reminder(&self, count: u32) -> Option<WordingFuture> {
            self.reminder.lock().unwrap().as_ref().and_then(|f| f(count))
        }
        fn cleanup(&self) {}
    }

    struct Harness {
        session: Session,
        sent: Arc<Mutex<Vec<Value>>>,
        service: Arc<FakeService>,
        breaches: tokio::sync::mpsc::UnboundedReceiver<u32>,
    }

    #[derive(Default)]
    struct Opts {
        listen: bool,
        silence_off: bool,
        /// `secondsThreshold` of the silence config; `None` is 20.
        threshold: Option<f64>,
        declared: Vec<&'static str>,
        tts: Option<&'static str>,
    }

    fn make(o: Opts) -> Harness {
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = sent.clone();
        let service = Arc::new(FakeService::default());
        let (tx, breaches) = tokio::sync::mpsc::unbounded_channel();
        let session = Session::new(
            service.clone(),
            SessionOptions {
                call_sid: Some("CAtest0000000000000000000000000000".into()),
                setup_data: json!({"callSid": "CAtest0000000000000000000000000000"}),
                parameter_data: json!({}),
                silence: SilenceDetection {
                    enabled: !o.silence_off,
                    seconds_threshold: o.threshold.unwrap_or(20.0),
                    messages: vec!["Still there?".into(), "Just checking you are still there?".into()],
                },
                initial_listen_mode: o.listen,
                declared_languages: o.declared.iter().map(|s| s.to_string()).collect(),
                initial_tts_language: o.tts.map(str::to_string),
            },
            Box::new(move |f| log.lock().unwrap().push(serde_json::to_value(&f).unwrap())),
            move |n| {
                let _ = tx.send(n);
            },
        );
        Harness { session, sent, service, breaches }
    }

    impl Harness {
        fn sent(&self) -> Vec<Value> {
            self.sent.lock().unwrap().clone()
        }
        fn types(&self) -> Vec<String> {
            self.sent().iter().map(|f| f["type"].as_str().unwrap().to_string()).collect()
        }
        fn texts(&self) -> Vec<String> {
            self.sent().iter().filter(|f| f["type"] == "text").map(|f| f["token"].as_str().unwrap().to_string()).collect()
        }
        /// The non-empty text frames: reminders, not the reply's empty `last` token.
        fn reminders(&self) -> Vec<String> {
            self.texts().into_iter().filter(|t| !t.is_empty()).collect()
        }
        fn languages(&self) -> Vec<String> {
            self.sent().iter().filter(|f| f["type"] == "language").map(|f| f["ttsLanguage"].as_str().unwrap().to_string()).collect()
        }
        fn act(&mut self, action: CallAction) -> Option<ActionOutcome> {
            self.session.tool_result("t", &ToolResult { success: true, message: String::new(), action: Some(action), extra: Map::new() })
        }
        fn say(&mut self, voice_prompt: &str, lang: Option<&str>) {
            let mut raw = json!({"type": "prompt", "voicePrompt": voice_prompt});
            if let Some(l) = lang {
                raw["lang"] = json!(l);
            }
            self.session.handle_incoming(&IncomingFrame::from_value(&raw).unwrap());
        }
        fn incoming(&mut self, raw: Value) {
            self.session.handle_incoming(&IncomingFrame::from_value(&raw).unwrap());
        }
        /// The welcome greeting stops playing: Twilio's `agentSpeaking` `off`.
        fn greeting_ends(&mut self) {
            self.speaker(false);
        }
        fn speaker(&mut self, on: bool) {
            self.incoming(json!({"type": "info", "name": "agentSpeaking", "value": if on { "on" } else { "off" }}));
        }
        fn prompt(&mut self) {
            self.incoming(json!({"type": "prompt", "voicePrompt": "hello", "lang": "en-US", "last": true}));
        }
        /// The service ends the reply: `last: true` goes out.
        fn end_reply(&mut self) {
            self.session.content(String::new(), true);
        }
        fn events(&self) -> Vec<CallEvent> {
            self.service.events.lock().unwrap().clone()
        }
        /// What the actor does with each breach the timer reported, minus the task it spawns for service wording.
        async fn pump_breaches(&mut self) {
            while let Ok(n) = self.breaches.try_recv() {
                match self.session.silence_breach(n) {
                    Breach::Handled => {}
                    Breach::Remind { fallback, wording } => {
                        let text = reminder_text(fallback, wording).await;
                        self.session.speak_reminder(n, text);
                    }
                }
            }
        }
        /// Move the paused clock and let the timer task and the breach handling run.
        async fn advance(&mut self, ms: u64) {
            tokio::task::yield_now().await;
            let mut left = ms;
            while left > 0 {
                let step = left.min(100);
                tokio::time::advance(Duration::from_millis(step)).await;
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                self.pump_breaches().await;
                left -= step;
            }
        }
    }

    // ---- listen mode gating (BUG-1) ---------------------------------------------------------------------------

    #[tokio::test]
    async fn suppresses_text_frames_while_listen_mode_is_enabled() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        h.session.send_text("this should not be spoken".into(), true);
        assert!(!h.types().contains(&"text".to_string()));
        assert!(h.session.is_listen_mode());
        assert_eq!(h.session.suppressed_count(), 1);
    }

    #[tokio::test]
    async fn ships_text_frames_again_once_listen_mode_is_disabled() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        h.session.send_text("suppressed".into(), true);
        assert!(h.sent().is_empty());
        h.session.set_listen_mode(false);
        h.session.send_text("now audible".into(), true);
        assert!(!h.session.is_listen_mode());
        assert_eq!(h.texts(), ["now audible"]);
    }

    #[tokio::test]
    async fn suppresses_again_when_listen_mode_is_re_enabled() {
        let mut h = make(Opts::default());
        h.session.send_text("audible".into(), true);
        assert_eq!(h.texts().len(), 1);
        h.session.set_listen_mode(true);
        h.session.send_text("suppressed".into(), true);
        assert_eq!(h.texts().len(), 1);
        assert_eq!(h.session.suppressed_count(), 1);
    }

    #[tokio::test]
    async fn always_ships_dtmf_and_end_frames_even_in_listen_mode() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        h.session.send_digits("1234");
        h.session.end_call(Some(&json!({"reasonCode": "test"})));
        assert_eq!(h.types(), ["sendDigits", "end"]);
        assert_eq!(h.sent()[1]["handoffData"], r#"{"reasonCode":"test"}"#);
    }

    // ---- silence detection vs listen mode (BUG-2) -------------------------------------------------------------

    #[tokio::test]
    async fn disarms_silence_detection_when_constructed_in_listen_mode() {
        assert!(!make(Opts { listen: true, ..Default::default() }).session.is_silence_enabled());
    }

    #[tokio::test]
    async fn leaves_silence_detection_armed_when_constructed_in_normal_mode() {
        assert!(make(Opts::default()).session.is_silence_enabled());
    }

    #[tokio::test(start_paused = true)]
    async fn never_terminates_the_call_while_starting_in_listen_mode() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        h.session.setup();
        // Well past 3 x 20 s: reminders exhausted plus a terminal breach.
        h.advance(90_000).await;
        assert!(!h.types().contains(&"end".to_string()));
    }

    #[tokio::test]
    async fn re_arms_silence_detection_when_listen_mode_is_turned_off() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        assert!(!h.session.is_silence_enabled());
        h.session.set_listen_mode(false);
        assert!(h.session.is_silence_enabled());
    }

    // ---- automatic TTS language switching ---------------------------------------------------------------------

    fn lang_session(over: Opts) -> Harness {
        let declared = if over.declared.is_empty() { vec!["en-AU", "fr-FR", "es-ES"] } else { over.declared };
        make(Opts { silence_off: true, declared, tts: over.tts.or(Some("multi")), listen: over.listen, threshold: None })
    }

    #[tokio::test]
    async fn switches_on_change_only_4_frames_for_7_prompts() {
        let mut h = lang_session(Opts::default());
        for lang in ["en", "en", "fr", "fr", "fr", "es", "en"] {
            h.say("hello", Some(lang));
        }
        assert_eq!(h.languages(), ["en-AU", "fr-FR", "es-ES", "en-AU"]);
    }

    #[tokio::test]
    async fn leaves_undeclared_languages_alone_rather_than_switching_somewhere_undefined() {
        let mut h = lang_session(Opts::default());
        h.say("hello", Some("de"));
        h.say("hello", Some("ja"));
        assert!(h.languages().is_empty());
    }

    #[tokio::test]
    async fn does_nothing_when_the_prompt_carries_no_lang_at_all() {
        let mut h = lang_session(Opts::default());
        h.say("hello", None);
        assert!(h.languages().is_empty());
    }

    #[tokio::test]
    async fn resolves_a_full_tag_onto_its_declared_code_fr_ca_to_fr_fr() {
        let mut h = lang_session(Opts::default());
        h.say("hello", Some("fr-CA"));
        assert_eq!(h.languages(), ["fr-FR"]);
    }

    #[tokio::test]
    async fn matches_the_detected_tag_case_insensitively() {
        let mut h = lang_session(Opts::default());
        h.say("hello", Some("FR"));
        assert_eq!(h.languages(), ["fr-FR"]);
    }

    #[tokio::test]
    async fn stops_switching_for_the_rest_of_the_call_once_the_caller_explicitly_asks() {
        let mut h = lang_session(Opts::default());
        h.say("hello", Some("fr"));
        h.act(CallAction::Language { tts_language: Some("en-AU".into()), transcription_language: None });
        h.say("hello", Some("fr"));
        h.say("hello", Some("fr"));
        assert_eq!(h.languages(), ["fr-FR", "en-AU"]);
    }

    #[tokio::test]
    async fn keeps_the_first_declaration_when_two_variants_share_a_primary_tag() {
        let mut h = lang_session(Opts { declared: vec!["en-AU", "en-US"], ..Default::default() });
        h.say("hello", Some("en"));
        assert_eq!(h.languages(), ["en-AU"]);
    }

    #[tokio::test]
    async fn suppresses_the_switch_in_listen_mode() {
        let mut h = lang_session(Opts { listen: true, ..Default::default() });
        h.say("hello", Some("fr"));
        assert!(h.languages().is_empty());
        assert_eq!(h.session.suppressed_count(), 1);
    }

    #[tokio::test]
    async fn re_sends_nothing_when_the_detected_language_is_already_active() {
        let mut h = lang_session(Opts { tts: Some("fr-FR"), ..Default::default() });
        h.say("hello", Some("fr"));
        assert!(h.languages().is_empty());
    }

    // ---- silence (transport owns policy, service may reword) --------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn speaks_the_configured_reminders_then_ends_the_call_as_unresponsive() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.greeting_ends();
        h.advance(61_000).await;
        assert_eq!(h.types(), ["text", "text", "end"]);
        assert_eq!(h.texts(), ["Still there?", "Just checking you are still there?"]);
        let handoff: Value = serde_json::from_str(h.sent()[2]["handoffData"].as_str().unwrap()).unwrap();
        assert_eq!(handoff, json!({"reasonCode": "unresponsive", "reason": "The caller was not speaking"}));
    }

    #[tokio::test(start_paused = true)]
    async fn uses_the_service_wording_when_it_supplies_one() {
        let mut h = make(Opts::default());
        *h.service.reminder.lock().unwrap() =
            Some(Box::new(|n| Some(Box::pin(async move { (n == 1).then(|| "Kia ora, still there?".to_string()) }) as WordingFuture)));
        h.session.setup();
        h.greeting_ends();
        h.advance(41_000).await;
        // Reminder 2 falls back to config when the service returns nothing.
        assert_eq!(h.texts(), ["Kia ora, still there?", "Just checking you are still there?"]);
    }

    #[tokio::test(start_paused = true)]
    async fn falls_back_to_the_configured_wording_when_the_service_gives_nothing() {
        let mut h = make(Opts::default());
        *h.service.reminder.lock().unwrap() = Some(Box::new(|_| Some(Box::pin(async { None }) as WordingFuture)));
        h.session.setup();
        h.greeting_ends();
        h.advance(21_000).await;
        assert_eq!(h.texts(), ["Still there?"]);
    }

    #[tokio::test(start_paused = true)]
    async fn speaks_the_configured_wording_after_1_5s_when_the_service_never_answers() {
        let mut h = make(Opts::default());
        *h.service.reminder.lock().unwrap() = Some(Box::new(|_| Some(Box::pin(std::future::pending()) as WordingFuture)));
        h.session.setup();
        h.greeting_ends();
        // The breach is at 20 s; pumping it waits for the 1.5 s timeout inside the harness, so check the clock directly.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(20_000)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        let n = h.breaches.try_recv().unwrap();
        let Breach::Remind { fallback, wording } = h.session.silence_breach(n) else { panic!("a reminder") };
        let mut text = Box::pin(reminder_text(fallback, wording));
        assert!(futures_util::poll!(&mut text).is_pending());
        tokio::time::advance(Duration::from_millis(1_400)).await;
        assert!(futures_util::poll!(&mut text).is_pending(), "not yet at 1.4 s");
        tokio::time::advance(Duration::from_millis(200)).await;
        assert_eq!(text.await, "Still there?");
    }

    #[tokio::test(start_paused = true)]
    async fn ends_the_call_on_schedule_whatever_the_service_returns() {
        let mut h = make(Opts::default());
        let asked: Arc<Mutex<Vec<u32>>> = Arc::default();
        let log = asked.clone();
        *h.service.reminder.lock().unwrap() = Some(Box::new(move |n| {
            log.lock().unwrap().push(n);
            Some(Box::pin(async { Some("Custom".to_string()) }) as WordingFuture)
        }));
        h.session.setup();
        h.greeting_ends();
        h.advance(61_000).await;
        assert_eq!(h.types(), ["text", "text", "end"]);
        // Asked for reminders only, never consulted about ending.
        assert_eq!(*asked.lock().unwrap(), [1, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn restarts_from_the_first_reminder_when_the_caller_speaks() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.greeting_ends();
        h.advance(21_000).await;
        h.incoming(json!({"type": "dtmf", "digit": "1"}));
        h.advance(21_000).await;
        assert_eq!(h.texts(), ["Still there?", "Still there?"]);
    }

    #[tokio::test(start_paused = true)]
    async fn never_reports_silence_to_the_service_as_an_event() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.greeting_ends();
        h.advance(61_000).await;
        let types: Vec<_> = h.events().iter().map(|e| matches!(e, CallEvent::Setup { .. })).collect();
        assert_eq!(types, [true]);
    }

    // ---- resolve_call_languages -------------------------------------------------------------------------------

    fn params(v: Value) -> CustomParameters {
        serde_json::from_value(v).unwrap()
    }
    fn config() -> (Vec<String>, Option<String>) {
        (["en-AU", "en-NZ", "fr-FR", "es-ES"].map(String::from).to_vec(), Some("multi".into()))
    }

    #[test]
    fn uses_the_calls_parameters_when_present() {
        let (l, t) = config();
        let got = resolve_call_languages(Some(&params(json!({"crLanguages": "en-GB, de-DE", "crTtsLanguage": "en-GB"}))), l, t);
        assert_eq!(
            got,
            CallLanguages { languages: vec!["en-GB".into(), "de-DE".into()], tts_language: Some("en-GB".into()), source: "call" }
        );
    }

    #[test]
    fn falls_back_to_config_tts_language_when_the_call_gives_languages_only() {
        let (l, t) = config();
        let got = resolve_call_languages(Some(&params(json!({"crLanguages": "en-GB"}))), l, t);
        assert_eq!(got, CallLanguages { languages: vec!["en-GB".into()], tts_language: Some("multi".into()), source: "call" });
    }

    #[test]
    fn falls_back_to_config_when_the_call_says_nothing_or_an_empty_list() {
        let (l, t) = config();
        let cfg = CallLanguages { languages: l.clone(), tts_language: t.clone(), source: "config" };
        assert_eq!(resolve_call_languages(None, l.clone(), t.clone()), cfg);
        assert_eq!(resolve_call_languages(Some(&params(json!({"crLanguages": " , "}))), l, t), cfg);
    }

    #[tokio::test]
    async fn drives_the_sessions_switching_an_undeclared_by_the_call_language_is_left_alone() {
        let (l, t) = config();
        let langs = resolve_call_languages(Some(&params(json!({"crLanguages": "en-GB,de-DE"}))), l, t);
        let mut h = make(Opts { silence_off: true, tts: Some("multi"), ..Default::default() });
        h.session = {
            let sent = h.sent.clone();
            Session::new(
                h.service.clone(),
                SessionOptions {
                    call_sid: None,
                    setup_data: json!({}),
                    parameter_data: json!({}),
                    silence: SilenceDetection { enabled: false, seconds_threshold: 20.0, messages: vec![] },
                    initial_listen_mode: false,
                    declared_languages: langs.languages,
                    initial_tts_language: langs.tts_language,
                },
                Box::new(move |f| sent.lock().unwrap().push(serde_json::to_value(&f).unwrap())),
                |_| {},
            )
        };
        h.say("bonjour", Some("fr"));
        h.say("hallo", Some("de"));
        // fr-FR is in the config but not this call's TwiML, so no switch; de resolves to the call's own de-DE.
        assert_eq!(h.languages(), ["de-DE"]);
    }

    // ---- call actions (service asks, transport builds the frame) ----------------------------------------------

    #[tokio::test]
    async fn builds_send_digits_play_and_language_frames_from_actions() {
        let mut h = make(Opts::default());
        h.act(CallAction::SendDigits { digits: "6".into() });
        h.act(CallAction::Play { source: "https://x/a.mp3".into(), loop_: Some(1.0), interruptible: None, preemptible: None });
        h.act(CallAction::Language { tts_language: Some("fr-FR".into()), transcription_language: None });
        assert_eq!(
            h.sent(),
            [
                json!({"type": "sendDigits", "digits": "6"}),
                json!({"type": "play", "source": "https://x/a.mp3", "loop": 1}),
                json!({"type": "language", "ttsLanguage": "fr-FR"}),
            ]
        );
    }

    #[tokio::test]
    async fn holds_end_call_until_the_farewell_has_been_spoken() {
        let mut h = make(Opts::default());
        h.act(CallAction::EndCall { handoff_data: Some(r#"{"conversationId":"c1"}"#.into()) });
        assert!(h.sent().is_empty());
        h.session.send_text("Transferring you now".into(), true);
        assert_eq!(h.types(), ["text", "end"]);
        assert_eq!(h.sent()[1], json!({"type": "end", "handoffData": r#"{"conversationId":"c1"}"#}));
    }

    #[tokio::test]
    async fn speaks_a_say_action_verbatim_as_a_non_final_text_frame_and_reports_it_spoken() {
        let mut h = make(Opts::default());
        let outcome = h.act(CallAction::Say { text: "Here's your balance.".into() });
        assert_eq!(h.sent(), [json!({"type": "text", "token": " Here's your balance.", "last": false})]);
        assert_eq!(outcome, Some(ActionOutcome { applied: true, terminal: false, spoken: Some(true), detail: None }));
    }

    #[tokio::test]
    async fn does_not_apply_a_say_action_with_empty_text() {
        let mut h = make(Opts::default());
        let outcome = h.act(CallAction::Say { text: "  ".into() }).unwrap();
        assert!(h.sent().is_empty());
        assert!(!outcome.applied && !outcome.terminal);
    }

    #[tokio::test]
    async fn does_not_report_a_say_action_as_spoken_in_listen_mode() {
        let mut h = make(Opts { listen: true, ..Default::default() });
        let outcome = h.act(CallAction::Say { text: "Here's your balance.".into() }).unwrap();
        assert!(h.sent().is_empty());
        assert!(!outcome.applied && !outcome.terminal);
        assert_eq!(outcome.spoken, None);
        assert!(outcome.detail.is_some());
    }

    #[tokio::test]
    async fn toggles_listen_mode_from_an_action() {
        let mut h = make(Opts::default());
        h.act(CallAction::ListenMode { enabled: true });
        assert!(h.session.is_listen_mode());
    }

    #[tokio::test]
    async fn maps_an_undeclared_code_to_the_declared_one_with_the_same_tag() {
        let mut h = make(Opts { declared: vec!["en-AU", "fr-FR"], ..Default::default() });
        h.act(CallAction::Language { tts_language: Some("en-US".into()), transcription_language: Some("en-GB".into()) });
        h.act(CallAction::Language { tts_language: Some("fr-FR".into()), transcription_language: Some("multi".into()) });
        assert_eq!(
            h.sent(),
            [
                json!({"type": "language", "ttsLanguage": "en-AU", "transcriptionLanguage": "en-AU"}),
                json!({"type": "language", "ttsLanguage": "fr-FR", "transcriptionLanguage": "multi"}),
            ]
        );
    }

    #[tokio::test]
    async fn drops_a_language_action_with_no_declared_match() {
        let mut h = make(Opts { declared: vec!["en-AU", "fr-FR"], ..Default::default() });
        h.act(CallAction::Language { tts_language: Some("de-DE".into()), transcription_language: None });
        assert!(h.sent().is_empty());
    }

    #[tokio::test]
    async fn reports_what_it_did_end_call_is_terminal_a_dropped_language_is_not_applied() {
        let mut h = make(Opts { declared: vec!["en-AU", "fr-FR"], ..Default::default() });
        let lang = |t: &str| CallAction::Language { tts_language: Some(t.into()), transcription_language: None };
        assert_eq!(h.act(CallAction::EndCall { handoff_data: Some("{}".into()) }), Some(ActionOutcome::new(true, true)));
        assert_eq!(h.act(CallAction::SendDigits { digits: "6".into() }), Some(ActionOutcome::new(true, false)));
        assert_eq!(
            h.act(lang("en-US")),
            Some(ActionOutcome {
                applied: true,
                terminal: false,
                spoken: None,
                detail: Some("Used the call's language: en-US -> en-AU".into())
            })
        );
        assert_eq!(
            h.act(lang("de-DE")),
            Some(ActionOutcome {
                applied: false,
                terminal: false,
                spoken: None,
                detail: Some("This call only supports: en-AU, fr-FR".into())
            })
        );
        assert_eq!(h.act(CallAction::SendDigits { digits: "abc".into() }), Some(ActionOutcome::new(false, false)));
    }

    #[tokio::test]
    async fn drops_an_action_whose_frame_is_invalid() {
        let mut h = make(Opts::default());
        h.act(CallAction::SendDigits { digits: "abc".into() });
        assert!(h.sent().is_empty());
    }

    #[tokio::test]
    async fn a_result_without_an_action_changes_nothing() {
        let mut h = make(Opts::default());
        let none = ToolResult { success: true, message: "ok".into(), action: None, extra: Map::new() };
        assert_eq!(h.session.tool_result("t", &none), None);
        assert!(h.sent().is_empty());
    }

    // ---- tool calls in flight: the last text waits for them ---------------------------------------------------

    #[tokio::test]
    async fn a_last_token_waits_for_the_tool_calls_in_flight_and_then_flushes_the_end_frame() {
        let mut h = make(Opts::default());
        h.session.tool_call_start(1);
        h.session.send_text("Goodbye".into(), true);
        assert!(h.sent().is_empty(), "held while a tool is running");
        // The tool lands its terminal action, then finishes.
        h.act(CallAction::EndCall { handoff_data: None });
        h.session.tool_call_done(1);
        assert_eq!(h.types(), ["text", "end"]);
    }

    #[tokio::test]
    async fn a_non_final_token_does_not_wait() {
        let mut h = make(Opts::default());
        h.session.tool_call_start(1);
        h.session.send_text("so".into(), false);
        assert_eq!(h.texts(), ["so"]);
    }

    #[tokio::test]
    async fn a_last_token_waits_only_for_the_calls_in_flight_when_it_was_produced() {
        let mut h = make(Opts::default());
        h.session.tool_call_start(1);
        h.session.send_text("first".into(), true);
        h.session.tool_call_start(2);
        h.session.tool_call_done(1);
        assert_eq!(h.texts(), ["first"]);
    }

    // ---- call events (transport reports, service decides) -----------------------------------------------------

    #[tokio::test]
    async fn reports_setup_as_data_with_no_prompt_text_of_its_own() {
        let mut h = make(Opts::default());
        h.session.setup();
        assert_eq!(
            h.events(),
            [CallEvent::Setup { setup: json!({"callSid": "CAtest0000000000000000000000000000"}), parameters: json!({}) }]
        );
    }

    #[tokio::test]
    async fn maps_prompt_dtmf_and_interrupt_frames_onto_events() {
        let mut h = make(Opts::default());
        h.incoming(json!({"type": "prompt", "voicePrompt": "hi", "lang": "en-US"}));
        h.incoming(json!({"type": "dtmf", "digit": "5"}));
        h.incoming(json!({"type": "interrupt", "utteranceUntilInterrupt": "Hel"}));
        assert_eq!(
            h.events(),
            [
                CallEvent::Prompt { text: "hi".into(), lang: Some("en-US".into()) },
                CallEvent::Dtmf { digit: "5".into() },
                CallEvent::Interrupt { heard: Some("Hel".into()) },
            ]
        );
    }

    #[tokio::test]
    async fn reports_a_status_callback_as_an_event() {
        let mut h = make(Opts::default());
        h.session.handle_status(json!({"callStatus": "completed"}));
        assert_eq!(h.events(), [CallEvent::Status(json!({"callStatus": "completed"}))]);
    }

    #[tokio::test]
    async fn relays_an_operator_context_switch_as_an_event() {
        let mut h = make(Opts::default());
        h.session.switch_context("campaign".into());
        assert_eq!(h.events(), [CallEvent::Context { key: "campaign".into() }]);
    }

    #[tokio::test]
    async fn does_not_forward_info_or_error_frames_to_the_service() {
        let mut h = make(Opts::default());
        h.incoming(json!({"type": "info"}));
        h.incoming(json!({"type": "error", "description": "x"}));
        assert!(h.events().is_empty());
    }

    #[tokio::test]
    async fn a_second_setup_is_ignored() {
        let mut h = make(Opts::default());
        h.incoming(json!({"type": "setup", "callSid": "CA2"}));
        assert!(h.events().is_empty());
    }

    // ---- silence clock starts when the agent stops speaking (v4.16.5 / v4.16.6) -------------------------------
    // Each test mirrors a case of `ConversationRelaySession.test.ts`, 'silence clock starts when the agent stops speaking'.

    /// TS: 'does not remind while the reply is still being spoken, then reminds 20s after agentSpeaking off'
    #[tokio::test(start_paused = true)]
    async fn does_not_remind_while_the_reply_is_still_being_spoken_then_reminds_20s_after_agent_speaking_off() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.speaker(true);
        h.speaker(false);
        h.prompt();
        h.speaker(true);
        h.end_reply();
        h.advance(40_000).await;
        assert!(h.reminders().is_empty());
        h.speaker(false);
        h.advance(19_000).await;
        assert!(h.reminders().is_empty());
        h.advance(1_500).await;
        assert_eq!(h.reminders(), ["Still there?"]);
    }

    /// TS: 'without speaker events, reminds 20s after last:true' (v4.16.6: no 20 s cap)
    #[tokio::test(start_paused = true)]
    async fn without_speaker_events_reminds_20s_after_last_true() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.prompt();
        h.end_reply();
        h.advance(19_000).await;
        assert!(h.reminders().is_empty());
        h.advance(2_500).await;
        assert_eq!(h.reminders(), ["Still there?"]);
    }

    /// TS: 'without speaker events, reminds 20s after setup'
    #[tokio::test(start_paused = true)]
    async fn without_speaker_events_reminds_20s_after_setup() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.advance(19_000).await;
        assert!(h.texts().is_empty());
        h.advance(2_500).await;
        assert_eq!(h.texts(), ["Still there?"]);
    }

    /// TS: 'enabled without a secondsThreshold: no silence detection'
    #[tokio::test(start_paused = true)]
    async fn enabled_without_a_seconds_threshold_means_no_silence_detection() {
        for threshold in [f64::NAN, 0.0, -5.0] {
            let mut h = make(Opts { threshold: Some(threshold), ..Default::default() });
            h.session.setup();
            h.advance(120_000).await;
            assert!(!h.session.is_silence_enabled());
            assert!(h.sent().is_empty());
        }
    }

    /// TS: "a reminder's own agentSpeaking on/off does not reset the breach count"
    #[tokio::test(start_paused = true)]
    async fn a_reminders_own_agent_speaking_on_off_does_not_reset_the_breach_count() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.speaker(true);
        h.speaker(false);
        h.prompt();
        h.speaker(true);
        h.end_reply();
        h.speaker(false);
        for _ in 0..3 {
            h.advance(21_500).await;
            h.speaker(true);
            h.speaker(false);
        }
        assert_eq!(h.reminders(), ["Still there?", "Just checking you are still there?"]);
        assert!(h.types().contains(&"end".to_string()));
    }

    /// TS: "a reply's agentSpeaking on arriving after last:true stops the clock; the off restarts it"
    #[tokio::test(start_paused = true)]
    async fn a_replys_agent_speaking_on_arriving_after_last_true_stops_the_clock_and_the_off_restarts_it() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.speaker(true);
        h.speaker(false);
        h.prompt();
        h.end_reply(); // last:true goes out while the agent is quiet
        h.speaker(true); // the reply's TTS starts afterwards
        h.advance(40_000).await;
        assert!(h.reminders().is_empty());
        h.speaker(false);
        h.advance(19_000).await;
        assert!(h.reminders().is_empty());
        h.advance(1_500).await;
        assert_eq!(h.reminders(), ["Still there?"]);
    }

    /// TS: 'a prompt stops the clock while the LLM is slow'
    #[tokio::test(start_paused = true)]
    async fn a_prompt_stops_the_clock_while_the_llm_is_slow() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.speaker(true);
        h.speaker(false);
        h.advance(15_000).await;
        h.prompt();
        h.advance(60_000).await;
        assert!(h.sent().is_empty());
    }

    /// TS: 'setup + greeting: the clock starts on the greeting off, not at setup'
    #[tokio::test(start_paused = true)]
    async fn setup_and_greeting_the_clock_starts_on_the_greeting_off_not_at_setup() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.speaker(true);
        h.advance(30_000).await;
        assert!(h.texts().is_empty());
        h.speaker(false);
        h.advance(19_000).await;
        assert!(h.texts().is_empty());
        h.advance(1_500).await;
        assert_eq!(h.texts(), ["Still there?"]);
    }

    /// No TS counterpart (the TS arms after `await sendText`): a reply that waits for an in-flight tool arms the clock
    /// only once its `last` text has gone out.
    #[tokio::test(start_paused = true)]
    async fn a_reply_waiting_for_a_tool_arms_the_clock_only_when_its_last_text_goes_out() {
        let mut h = make(Opts::default());
        h.session.setup();
        h.prompt();
        h.session.tool_call_start(1);
        h.end_reply();
        h.advance(60_000).await;
        assert!(h.sent().is_empty(), "no text and no reminder while the tool runs");
        h.session.tool_call_done(1);
        h.advance(21_000).await;
        assert_eq!(h.texts(), ["", "Still there?"]);
    }
}
