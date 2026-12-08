//! Scenario types: the *inputs* of a recording (`tests/fixtures/scenarios/**/*.json`).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub id: String,
    pub family: String,
    #[serde(default)]
    pub description: String,
    /// `openai`, `anthropic` or `http` (RESPONSE_SERVICE_TYPE).
    pub service: String,
    /// Extra or overriding env vars (fake values only). Placeholders: `{OPENAI_BASE}`, `{ANTHROPIC_BASE}`, `{BOT_URL}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Env vars from the harness defaults to leave unset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_remove: Vec<String>,
    /// Name of `tests/fixtures/configs/<name>.json` (a full serverConfig.json). Default: the shipped one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    /// Extra files written to the assets directory (`name.md` -> text). `defaultContext.md` overrides the shipped prompt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
    /// Keep the shipped `defaultContext.md` instead of the short test prompt.
    #[serde(default, skip_serializing_if = "is_false")]
    pub shipped_context: bool,
    /// How the LLM fakes' base URL is presented: `bare` (default), `v1`, `v1_slash`, `prefix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_base: Option<String>,
    #[serde(default)]
    pub llm: LlmScripts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot: Vec<BotResponse>,
    #[serde(default)]
    pub twilio: TwilioScript,
    /// The server is expected to exit during startup; the transcript records exit code and fatal log line.
    #[serde(default, skip_serializing_if = "is_false")]
    pub expect_startup_failure: bool,
    /// Occupy this many consecutive ports starting at the server's PORT before starting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupy_ports: Option<u16>,
    /// Record whether each LLM request was aborted by the client (only where the scenario makes that deterministic).
    #[serde(default, skip_serializing_if = "is_false")]
    pub record_aborts: bool,
    /// Quiet period after the last step before collecting, to catch stray frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct LlmScripts {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openai: Vec<LlmResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anthropic: Vec<LlmResponse>,
}

/// One scripted reply of a fake LLM, consumed in request order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmResponse {
    #[serde(default = "ok_status")]
    pub status: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Non-SSE body (error replies). When set, `items` is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Item>,
    /// How the stream ends: `close` (default), `hang` (stay open until the client leaves) or `reset` (abort mid-body).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
}
fn ok_status() -> u16 {
    200
}

/// A stream item. Exactly one of the action fields is normally set.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Item {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// JSON payload (compact) or, when a string, the literal `data:` text (e.g. `[DONE]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Block until the scenario releases this gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    /// SSE comment line (keep-alive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Literal bytes to write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotResponse {
    #[serde(default = "ok_status")]
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Generate a body of this many bytes ('a' repeated) instead of `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_len: Option<usize>,
    /// Send without Content-Length (chunked).
    #[serde(default, skip_serializing_if = "is_false")]
    pub chunked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    /// Never reply; wait until the client leaves.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hang: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TwilioScript {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<RestReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<RestReply>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestReply {
    pub status: u16,
    pub body: Value,
}

/// How the harness signs a request. Anything left out follows the "correct" value, so a case only states what it breaks.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Sign {
    /// Host in the signed URL. Default: SERVER_BASE_URL (HTTP) or the connect host (WS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `https` (default) or `http`; WS uses `wss`/`ws`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto: Option<String>,
    /// Path and query in the signed URL. Default: the request's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_and_query: Option<String>,
    /// Params to sign. Default: the form body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<(String, String)>>,
    /// Signing token. Default: AUTH_TOKEN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Flip a character of the finished signature.
    #[serde(default, skip_serializing_if = "is_false")]
    pub corrupt: bool,
    /// Sign over each distinct duplicate value (a naive signer) rather than Twilio's deduplicated list.
    #[serde(default, skip_serializing_if = "is_false")]
    pub naive_duplicates: bool,
    /// Header name to carry the signature (default `X-Twilio-Signature`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Raw(String),
    Form(Vec<(String, String)>),
    Json(Value),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Http {
        name: String,
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Body>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sign: Option<Sign>,
        /// Keep values from the JSON response for later steps: variable name -> JSON pointer. Use `${name}` afterwards.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save: Option<BTreeMap<String, String>>,
    },
    WsConnect {
        conn: String,
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sign: Option<Sign>,
        /// `Host` header / URI authority sent in the upgrade (default: the real address).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    WsSend {
        conn: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<Value>,
        /// Literal text (malformed JSON etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// Wait for `n` more frames, or until a frame whose fields include all of `until`. Never time-based.
    WsExpect {
        conn: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        n: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WsExpectClose {
        conn: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    WsClose {
        conn: String,
    },
    ReleaseGate {
        name: String,
    },
    /// Wait until a fake has received at least `count` requests (a causal edge for gates and barge-in).
    WaitRequests {
        target: String,
        count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    /// Only for "nothing more arrives" checks.
    WaitIdle {
        ms: u64,
    },
}

impl Step {
    pub fn is_http(&self) -> bool {
        matches!(self, Step::Http { .. })
    }
}

impl Default for BotResponse {
    fn default() -> Self {
        Self { status: 200, content_type: None, body: None, body_len: None, chunked: false, delay_ms: None, hold: None, hang: false }
    }
}
