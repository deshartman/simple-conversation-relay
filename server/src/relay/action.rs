//! What a service asks the transport to do to the call (`CallAction`), what the transport did (`ActionOutcome`), and a
//! tool's result (`ToolResult`). Services never build Conversation Relay frames; the session owns what an action means
//! on the wire (`ResponseService.d.ts`).
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum CallAction {
    EndCall {
        handoff_data: Option<String>,
    },
    /// The pattern `^[0-9w*#]+$` is checked when the frame is built, not by the tool.
    SendDigits {
        digits: String,
    },
    Play {
        source: String,
        /// A JS number; the frame's schema (`int().min(0)`) is checked when the frame is built, not by the tool.
        loop_: Option<f64>,
        interruptible: Option<bool>,
        preemptible: Option<bool>,
    },
    Language {
        tts_language: Option<String>,
        transcription_language: Option<String>,
    },
    ListenMode {
        enabled: bool,
    },
    Silence {
        enabled: bool,
    },
    Say {
        text: String,
    },
}

/// What the transport did with a requested action, so the service can tell the model the truth.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionOutcome {
    /// False when the action was dropped (an undeclared language, an invalid frame).
    pub applied: bool,
    /// True when the action ends the call: nothing more should be said.
    pub terminal: bool,
    /// True when the transport already spoke this tool's answer, so the service must not generate a follow-up.
    pub spoken: Option<bool>,
    /// Why it was not applied, or what was substituted.
    pub detail: Option<String>,
}

impl ActionOutcome {
    pub fn new(applied: bool, terminal: bool) -> Self {
        Self { applied, terminal, spoken: None, detail: None }
    }
}

/// The result of one tool execution. `extra` keeps the passthrough fields (`digits`, `recipient`, ...) the model also sees.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub success: bool,
    pub message: String,
    /// Applied to the call by the transport.
    pub action: Option<CallAction>,
    pub extra: Map<String, Value>,
}
