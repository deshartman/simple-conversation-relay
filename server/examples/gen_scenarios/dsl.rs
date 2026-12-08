//! Small builders so scenario definitions stay one line per step.
#![allow(dead_code)]
pub use crate::support::scenario::*;
pub use crate::support::streams::{self as st, P};
use serde_json::{Value, json};

pub fn sc(family: &str, id: &str, service: &str, description: &str) -> Scenario {
    let mut s =
        Scenario { id: id.into(), family: family.into(), description: description.into(), service: service.into(), ..Scenario::default() };
    // Most scenarios are not about signatures: validation is off unless the scenario removes this.
    s.env.insert("TWILIO_VALIDATE_WEBHOOKS".into(), "false".into());
    s
}

impl Scenario {
    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.insert(k.into(), v.into());
        self
    }
    pub fn env_remove(mut self, k: &str) -> Self {
        self.env.remove(k);
        self.env_remove.push(k.into());
        self
    }
    pub fn validate(mut self) -> Self {
        self.env.remove("TWILIO_VALIDATE_WEBHOOKS");
        self
    }
    pub fn config(mut self, name: &str) -> Self {
        self.config = Some(name.into());
        self
    }
    pub fn asset(mut self, name: &str, text: &str) -> Self {
        self.assets.insert(name.into(), text.into());
        self
    }
    pub fn base(mut self, shape: &str) -> Self {
        self.llm_base = Some(shape.into());
        self
    }
    pub fn shipped(mut self) -> Self {
        self.shipped_context = true;
        self
    }
    pub fn aborts(mut self) -> Self {
        self.record_aborts = true;
        self
    }
    pub fn settle(mut self, ms: u64) -> Self {
        self.settle_ms = Some(ms);
        self
    }
    pub fn openai(mut self, r: Vec<LlmResponse>) -> Self {
        self.llm.openai = r;
        self
    }
    pub fn anthropic(mut self, r: Vec<LlmResponse>) -> Self {
        self.llm.anthropic = r;
        self
    }
    pub fn bot(mut self, r: Vec<BotResponse>) -> Self {
        self.bot = r;
        self
    }
    pub fn with_bot(self) -> Self {
        self.env("HTTP_BOT_URL", "{BOT_URL}")
    }
    pub fn twilio_calls(mut self, status: u16, body: Value) -> Self {
        self.twilio.calls = Some(RestReply { status, body });
        self
    }
    pub fn twilio_messages(mut self, status: u16, body: Value) -> Self {
        self.twilio.messages = Some(RestReply { status, body });
        self
    }
    pub fn startup_failure(mut self) -> Self {
        self.expect_startup_failure = true;
        self
    }
    pub fn occupy(mut self, n: u16) -> Self {
        self.occupy_ports = Some(n);
        self
    }
    pub fn steps(mut self, s: Vec<Step>) -> Self {
        self.steps = s;
        self
    }
}

// --- LLM responses -------------------------------------------------------------------------
pub fn sse(items: Vec<Item>) -> LlmResponse {
    LlmResponse { status: 200, headers: vec![], body: None, items, end: None }
}
pub fn sse_end(items: Vec<Item>, end: &str) -> LlmResponse {
    LlmResponse { end: Some(end.into()), ..sse(items) }
}
pub fn fail(status: u16, body: Value) -> LlmResponse {
    LlmResponse { status, headers: vec![("retry-after-ms".into(), "10".into())], body: Some(body), items: vec![], end: None }
}
pub fn fail_no_retry(status: u16, body: Value) -> LlmResponse {
    LlmResponse { status, headers: vec![("x-should-retry".into(), "false".into())], body: Some(body), items: vec![], end: None }
}

// --- bot responses -------------------------------------------------------------------------
pub fn bot_json(text: &str) -> BotResponse {
    BotResponse { content_type: Some("application/json".into()), body: Some(json!({"text": text}).to_string()), ..BotResponse::default() }
}
pub fn bot_plain(text: &str) -> BotResponse {
    BotResponse { content_type: Some("text/plain".into()), body: Some(text.into()), ..BotResponse::default() }
}
pub fn bot_raw(ct: &str, body: &str) -> BotResponse {
    BotResponse { content_type: Some(ct.into()), body: Some(body.into()), ..BotResponse::default() }
}
pub fn bot_status(status: u16) -> BotResponse {
    BotResponse { status, content_type: Some("application/json".into()), body: Some("{}".into()), ..BotResponse::default() }
}
pub fn bot_held(gate: &str, text: &str) -> BotResponse {
    BotResponse { hold: Some(gate.into()), ..bot_json(text) }
}
pub fn bot_hang() -> BotResponse {
    BotResponse { hang: true, ..BotResponse::default() }
}
pub fn bot_delayed(ms: u64, text: &str) -> BotResponse {
    BotResponse { delay_ms: Some(ms), ..bot_json(text) }
}

// --- steps -----------------------------------------------------------------------------------
fn http(name: &str, method: &str, path: &str, body: Option<Body>) -> Step {
    Step::Http { name: name.into(), method: method.into(), path: path.into(), headers: vec![], body, sign: None, save: None }
}
pub fn get(name: &str, path: &str) -> Step {
    http(name, "GET", path, None)
}
pub fn req(name: &str, method: &str, path: &str) -> Step {
    http(name, method, path, None)
}
pub fn post_form(name: &str, path: &str, p: &[(&str, &str)]) -> Step {
    http(name, "POST", path, Some(Body::Form(p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())))
}
pub fn post_json(name: &str, path: &str, v: Value) -> Step {
    http(name, "POST", path, Some(Body::Json(v)))
}
pub fn post_raw(name: &str, path: &str, content_type: &str, body: &str) -> Step {
    let mut s = http(name, "POST", path, Some(Body::Raw(body.into())));
    if let Step::Http { headers, .. } = &mut s {
        headers.push(("content-type".into(), content_type.into()));
    }
    s
}
pub fn post_empty(name: &str, path: &str) -> Step {
    http(name, "POST", path, None)
}
pub fn with_header(mut s: Step, k: &str, v: &str) -> Step {
    match &mut s {
        Step::Http { headers, .. } | Step::WsConnect { headers, .. } => headers.push((k.into(), v.into())),
        _ => panic!("with_header on a non-request step"),
    }
    s
}
pub fn signed(mut s: Step, sign: Sign) -> Step {
    match &mut s {
        Step::Http { sign: slot, .. } | Step::WsConnect { sign: slot, .. } => *slot = Some(sign),
        _ => panic!("signed on a non-request step"),
    }
    s
}
pub fn ok_sign() -> Sign {
    Sign::default()
}
pub fn save(mut s: Step, var: &str, pointer: &str) -> Step {
    if let Step::Http { save, .. } = &mut s {
        save.get_or_insert_with(Default::default).insert(var.into(), pointer.into());
    }
    s
}
pub fn bearer(s: Step, key: &str) -> Step {
    with_header(s, "authorization", &format!("Bearer {key}"))
}
pub fn ws(conn: &str) -> Step {
    Step::WsConnect { conn: conn.into(), path: "/conversation-relay".into(), headers: vec![], sign: None, host: None }
}
pub fn ws_at(conn: &str, path: &str) -> Step {
    Step::WsConnect { conn: conn.into(), path: path.into(), headers: vec![], sign: None, host: None }
}
pub fn ws_host(mut s: Step, h: &str) -> Step {
    if let Step::WsConnect { host, .. } = &mut s {
        *host = Some(h.into());
    }
    s
}
pub fn send(conn: &str, frame: Value) -> Step {
    Step::WsSend { conn: conn.into(), frame: Some(frame), text: None }
}
pub fn send_text(conn: &str, text: &str) -> Step {
    Step::WsSend { conn: conn.into(), frame: None, text: Some(text.into()) }
}
pub fn setup(conn: &str, call_sid: &str) -> Step {
    send(
        conn,
        json!({"type": "setup", "sessionId": format!("VX{call_sid}"), "callSid": call_sid, "from": "+61400000001", "to": "+61400000002", "direction": "inbound", "callStatus": "RINGING", "accountSid": "AC00000000000000000000000000000001"}),
    )
}
pub fn setup_custom(conn: &str, call_sid: &str, custom: Value) -> Step {
    send(
        conn,
        json!({"type": "setup", "sessionId": format!("VX{call_sid}"), "callSid": call_sid, "from": "+61400000001", "to": "+61400000002", "direction": "inbound", "customParameters": custom}),
    )
}
pub fn prompt(conn: &str, text: &str) -> Step {
    send(conn, json!({"type": "prompt", "voicePrompt": text, "lang": "en-US", "last": true}))
}
pub fn prompt_lang(conn: &str, text: &str, lang: &str) -> Step {
    send(conn, json!({"type": "prompt", "voicePrompt": text, "lang": lang, "last": true}))
}
pub fn interrupt(conn: &str, heard: &str) -> Step {
    send(conn, json!({"type": "interrupt", "utteranceUntilInterrupt": heard, "durationUntilInterruptMs": 1200}))
}
pub fn interrupt_bare(conn: &str) -> Step {
    send(conn, json!({"type": "interrupt"}))
}
pub fn dtmf(conn: &str, digit: &str) -> Step {
    send(conn, json!({"type": "dtmf", "digit": digit}))
}
pub fn expect(conn: &str, n: usize) -> Step {
    Step::WsExpect { conn: conn.into(), n: Some(n), until: None, timeout_ms: None }
}
/// Wait for the frame that ends a turn.
pub fn expect_last(conn: &str) -> Step {
    Step::WsExpect { conn: conn.into(), n: None, until: Some(json!({"type": "text", "last": true})), timeout_ms: None }
}
pub fn expect_type(conn: &str, ty: &str) -> Step {
    Step::WsExpect { conn: conn.into(), n: None, until: Some(json!({"type": ty})), timeout_ms: None }
}
pub fn expect_close(conn: &str) -> Step {
    Step::WsExpectClose { conn: conn.into(), timeout_ms: None }
}
pub fn close(conn: &str) -> Step {
    Step::WsClose { conn: conn.into() }
}
pub fn release(g: &str) -> Step {
    Step::ReleaseGate { name: g.into() }
}
pub fn wait_req(target: &str, count: usize) -> Step {
    Step::WaitRequests { target: target.into(), count, timeout_ms: None }
}
pub fn idle(ms: u64) -> Step {
    Step::WaitIdle { ms }
}

/// The usual call: connect, setup, one prompt, wait for the turn to end.
pub fn call(prompt_text: &str) -> Vec<Step> {
    vec![ws("c"), setup("c", "CA0001"), prompt("c", prompt_text), expect_last("c")]
}
pub fn call_open() -> Vec<Step> {
    vec![ws("c"), setup("c", "CA0001")]
}
pub fn tool_args(json_text: &'static str) -> Vec<&'static str> {
    vec![json_text]
}
