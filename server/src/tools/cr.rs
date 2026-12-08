//! The seven call-control tools: each returns an `action` for the transport and never builds a frame. They read their
//! arguments like the JS did: a missing key is `undefined` (left out of the JSON), a wrong type is passed through.
use super::{Tool, ToolCtx, ToolOutput};
use crate::js::{js_string, truthy};
use crate::relay::action::CallAction;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::Arc;

type Handler = fn(&Value) -> ToolOutput;

/// A tool whose handler is a plain function of its arguments.
struct FnTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    handler: Handler,
}

#[async_trait]
impl Tool for FnTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        self.description
    }
    fn parameters(&self) -> &Value {
        &self.parameters
    }
    async fn call(&self, args: Value, _ctx: &ToolCtx) -> Result<ToolOutput, String> {
        if args.is_null() {
            return Err(format!("Cannot read properties of null (reading '{}')", first_key(self.name)));
        }
        tracing::info!(target: "Tools", "{} called with: {args}", self.name);
        Ok((self.handler)(&args))
    }
}

fn first_key(name: &str) -> &'static str {
    match name {
        "end-call" => "conversationSummary",
        "live-agent-handoff" => "summary",
        "send-dtmf" => "dtmfDigit",
        "play-media" => "source",
        "switch-language" => "ttsLanguage",
        _ => "enabled",
    }
}

fn obj(pairs: Vec<(&str, Option<Value>)>) -> Map<String, Value> {
    pairs.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect()
}

fn failure(message: &str) -> ToolOutput {
    ToolOutput::new(obj(vec![("success", Some(json!(false))), ("message", Some(json!(message)))]), None)
}

fn string_of(v: Option<&Value>) -> String {
    v.map(js_string).unwrap_or_default()
}

fn end_call(args: &Value) -> ToolOutput {
    let summary = args.get("conversationSummary").cloned();
    let handoff = obj(vec![
        ("reasonCode", Some(json!("end-call"))),
        ("reason", Some(json!("Ending the call"))),
        ("conversationSummary", summary.clone()),
    ]);
    let handoff_data = Value::Object(handoff).to_string();
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!("Call ended successfully"))),
            ("summary", summary),
            ("action", Some(json!({"type": "endCall", "handoffData": handoff_data}))),
        ]),
        Some(CallAction::EndCall { handoff_data: Some(handoff_data) }),
    )
}

fn live_agent_handoff(args: &Value) -> ToolOutput {
    let summary = args.get("summary").cloned();
    let handoff = obj(vec![("reasonCode", Some(json!("live-agent-handoff"))), ("reason", summary.clone())]);
    let handoff_data = Value::Object(handoff).to_string();
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!("Live agent handoff initiated"))),
            ("summary", summary),
            ("action", Some(json!({"type": "endCall", "handoffData": handoff_data}))),
        ]),
        Some(CallAction::EndCall { handoff_data: Some(handoff_data) }),
    )
}

fn send_dtmf(args: &Value) -> ToolOutput {
    let digit = args.get("dtmfDigit").cloned();
    // A digit that is not a string cannot make a valid frame; an empty one is rejected by the same pattern check.
    let digits = digit.as_ref().and_then(Value::as_str).unwrap_or_default().to_string();
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!("DTMF digits sent successfully"))),
            ("digits", digit.clone()),
            ("action", Some(Value::Object(obj(vec![("type", Some(json!("sendDigits"))), ("digits", digit)])))),
        ]),
        Some(CallAction::SendDigits { digits }),
    )
}

fn play_media(args: &Value) -> ToolOutput {
    let source = args.get("source");
    if !source.is_some_and(truthy) {
        return ToolOutput::new(
            obj(vec![
                ("success", Some(json!(false))),
                ("message", Some(json!("Source URL is required to play media"))),
                ("source", Some(json!(""))),
            ]),
            None,
        );
    }
    let (loop_, preemptible, interruptible) = (args.get("loop"), args.get("preemptible"), args.get("interruptible"));
    let action = obj(vec![
        ("type", Some(json!("play"))),
        ("source", source.cloned()),
        ("loop", loop_.cloned()),
        ("preemptible", preemptible.cloned()),
        ("interruptible", interruptible.cloned()),
    ]);
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!("Media playback initiated successfully"))),
            ("source", source.cloned()),
            ("action", Some(Value::Object(action))),
        ]),
        Some(CallAction::Play {
            source: string_of(source),
            // A non-number is rejected by the frame's schema, like a negative one.
            loop_: loop_.map(|v| v.as_f64().unwrap_or(f64::NAN)),
            interruptible: interruptible.and_then(Value::as_bool),
            preemptible: preemptible.and_then(Value::as_bool),
        }),
    )
}

fn switch_language(args: &Value) -> ToolOutput {
    let tts = args.get("ttsLanguage").filter(|v| truthy(v));
    let stt = args.get("transcriptionLanguage").filter(|v| truthy(v));
    if tts.is_none() && stt.is_none() {
        return failure("At least one language parameter (ttsLanguage or transcriptionLanguage) must be provided");
    }
    let action = obj(vec![("type", Some(json!("language"))), ("ttsLanguage", tts.cloned()), ("transcriptionLanguage", stt.cloned())]);
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!("Language switched successfully"))),
            ("action", Some(Value::Object(action))),
            ("ttsLanguage", tts.cloned()),
            ("transcriptionLanguage", stt.cloned()),
        ]),
        Some(CallAction::Language { tts_language: tts.map(js_string), transcription_language: stt.map(js_string) }),
    )
}

fn set_listen_mode(args: &Value) -> ToolOutput {
    let Some(enabled) = args.get("enabled").and_then(Value::as_bool) else {
        return failure("enabled parameter is required and must be boolean");
    };
    let mode = if enabled { "listen-only mode (text responses suppressed)" } else { "normal mode (text responses enabled)" };
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!(format!("Listen mode set to {}. {mode}", if enabled { "enabled" } else { "disabled" })))),
            ("action", Some(json!({"type": "listenMode", "enabled": enabled}))),
        ]),
        Some(CallAction::ListenMode { enabled }),
    )
}

fn set_silence_detection(args: &Value) -> ToolOutput {
    let Some(enabled) = args.get("enabled").and_then(Value::as_bool) else {
        return failure("enabled parameter is required and must be boolean");
    };
    let mode = if enabled { "enabled (will monitor for silence and send reminders)" } else { "disabled (no silence monitoring)" };
    ToolOutput::new(
        obj(vec![
            ("success", Some(json!(true))),
            ("message", Some(json!(format!("Silence detection {mode}")))),
            ("action", Some(json!({"type": "silence", "enabled": enabled}))),
        ]),
        Some(CallAction::Silence { enabled }),
    )
}

/// The seven tools, in registration order.
pub fn tools() -> Vec<Arc<dyn Tool>> {
    let tool = |name, description, parameters, handler| -> Arc<dyn Tool> { Arc::new(FnTool { name, description, parameters, handler }) };
    vec![
        tool(
            "end-call",
            "end this call now",
            json!({
                "type": "object",
                "properties": {"conversationSummary": {"type": "string", "description": "A summary of the call"}},
                "required": ["conversationSummary"],
            }),
            end_call,
        ),
        tool(
            "live-agent-handoff",
            "Transfers the call to a human agent",
            json!({
                "type": "object",
                "properties": {"summary": {"type": "string", "description": "A summary of the call"}},
                "required": ["summary"],
            }),
            live_agent_handoff,
        ),
        tool(
            "send-dtmf",
            "This sends DTMF tones to the call",
            json!({
                "type": "object",
                "properties": {"dtmfDigit": {"type": "string", "description": "The DTMF digit value to send"}},
                "required": ["dtmfDigit"],
            }),
            send_dtmf,
        ),
        tool(
            "play-media",
            "Plays an audio file from a URL during the call",
            json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "Absolute URL of the audio file to play"},
                    "loop": {"type": "number", "description": "Number of times to loop. Default 1. 0 means play once without looping."},
                    "preemptible": {"type": "boolean", "description": "Whether subsequent outbound messages can preempt this playback"},
                    "interruptible": {"type": "boolean", "description": "Whether caller speech can interrupt this playback"},
                },
                "required": ["source"],
            }),
            play_media,
        ),
        tool(
            "switch-language",
            "Switches the TTS and/or transcription language for the conversation. At least one of ttsLanguage or transcriptionLanguage must be provided.",
            json!({
                "type": "object",
                "properties": {
                    "ttsLanguage": {"type": "string", "description": "Language code for text-to-speech (e.g., 'en-GB', 'en-US')"},
                    "transcriptionLanguage": {"type": "string", "description": "Language code for speech-to-text (e.g., 'en-GB', 'en-US')"},
                },
                "required": [],
                "additionalProperties": false,
            }),
            switch_language,
        ),
        tool(
            "set-listen-mode",
            "Enables or disables listen mode. When enabled, the agent listens but suppresses outgoing text/play/language frames (DTMF and end still ship). When disabled, normal outbound behavior resumes.",
            json!({
                "type": "object",
                "properties": {"enabled": {"type": "boolean", "description": "Set to true to enable listen-only mode, false to resume normal mode"}},
                "required": ["enabled"],
                "additionalProperties": false,
            }),
            set_listen_mode,
        ),
        tool(
            "set-silence-detection",
            "Enables or disables silence detection monitoring during the call. When enabled, the system monitors for periods of silence and sends reminder messages. When disabled, no silence monitoring occurs. Use this to temporarily disable silence detection during activities where the caller may not speak for extended periods (e.g., entering payment information, looking up documents).",
            json!({
                "type": "object",
                "properties": {"enabled": {"type": "boolean", "description": "Set to true to enable silence detection, false to disable it"}},
                "required": ["enabled"],
                "additionalProperties": false,
            }),
            set_silence_detection,
        ),
    ]
}
