//! Builders for the stream scripts: the documented OpenAI Responses and Anthropic Messages SSE event shapes.
//! Used by the scenario generator and to seed `tests/fixtures/sse/` (real captures replace the seeds later, 5.3).
use super::scenario::Item;
use serde_json::{Value, json};

/// A piece of a text turn: a delta, a gate the scenario releases, or a pause.
#[derive(Clone, Copy)]
pub enum P {
    Text(&'static str),
    Hold(&'static str),
    Delay(u64),
}

pub fn ev(event: &str, data: Value) -> Item {
    Item { event: Some(event.into()), data: Some(data), ..Item::default() }
}
pub fn hold(gate: &str) -> Item {
    Item { hold: Some(gate.into()), ..Item::default() }
}
pub fn delay(ms: u64) -> Item {
    Item { delay_ms: Some(ms), ..Item::default() }
}
pub fn raw(s: &str) -> Item {
    Item { raw: Some(s.into()), ..Item::default() }
}
pub fn comment(s: &str) -> Item {
    Item { comment: Some(s.into()), ..Item::default() }
}
fn pieces(parts: &[P], mut on_text: impl FnMut(&str) -> Item) -> Vec<Item> {
    parts
        .iter()
        .map(|p| match p {
            P::Text(t) => on_text(t),
            P::Hold(g) => hold(g),
            P::Delay(ms) => delay(*ms),
        })
        .collect()
}
fn full_text(parts: &[P]) -> String {
    parts.iter().filter_map(|p| if let P::Text(t) = p { Some(*t) } else { None }).collect()
}

// ---------------------------------------------------------------------------------------------
// OpenAI Responses API
// ---------------------------------------------------------------------------------------------

pub const OPENAI_MODEL: &str = "gpt-4o";

fn oa_response(n: u32, status: &str, output: Value) -> Value {
    json!({"id": format!("resp_{n:03}"), "object": "response", "created_at": 1_700_000_000, "status": status,
           "model": OPENAI_MODEL, "output": output})
}

struct Seq(u32);
impl Seq {
    fn ev(&mut self, event: &str, mut data: Value) -> Item {
        data["type"] = json!(event);
        data["sequence_number"] = json!(self.0);
        self.0 += 1;
        ev(event, data)
    }
}

fn oa_open(s: &mut Seq, n: u32) -> Vec<Item> {
    vec![
        s.ev("response.created", json!({"response": oa_response(n, "in_progress", json!([]))})),
        s.ev("response.in_progress", json!({"response": oa_response(n, "in_progress", json!([]))})),
    ]
}

fn oa_text_block(s: &mut Seq, n: u32, index: u32, parts: &[P]) -> Vec<Item> {
    let item_id = format!("msg_{n:03}_{index}");
    let mut v = vec![
        s.ev("response.output_item.added", json!({"output_index": index, "item": {"id": item_id, "type": "message", "status": "in_progress", "role": "assistant", "content": []}})),
        s.ev("response.content_part.added", json!({"item_id": item_id, "output_index": index, "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": []}})),
    ];
    v.extend(pieces(parts, |t| {
        s.ev("response.output_text.delta", json!({"item_id": item_id, "output_index": index, "content_index": 0, "delta": t}))
    }));
    let text = full_text(parts);
    v.push(s.ev("response.output_text.done", json!({"item_id": item_id, "output_index": index, "content_index": 0, "text": text})));
    v.push(s.ev("response.content_part.done", json!({"item_id": item_id, "output_index": index, "content_index": 0, "part": {"type": "output_text", "text": text, "annotations": []}})));
    v.push(s.ev("response.output_item.done", json!({"output_index": index, "item": {"id": item_id, "type": "message", "status": "completed", "role": "assistant", "content": [{"type": "output_text", "text": text, "annotations": []}]}})));
    v
}

fn oa_call_block(s: &mut Seq, n: u32, index: u32, name: &str, chunks: &[&str]) -> Vec<Item> {
    let item_id = format!("fc_{n:03}_{index}");
    let call_id = format!("call_{n:03}_{index}");
    let args: String = chunks.concat();
    let mut v = vec![s.ev("response.output_item.added", json!({"output_index": index, "item": {"id": item_id, "type": "function_call", "status": "in_progress", "call_id": call_id, "name": name, "arguments": ""}}))];
    for c in chunks {
        v.push(s.ev("response.function_call_arguments.delta", json!({"item_id": item_id, "output_index": index, "delta": c})));
    }
    v.push(s.ev("response.function_call_arguments.done", json!({"item_id": item_id, "output_index": index, "arguments": args})));
    v.push(s.ev("response.output_item.done", json!({"output_index": index, "item": {"id": item_id, "type": "function_call", "status": "completed", "call_id": call_id, "name": name, "arguments": args}})));
    v
}

fn oa_close(s: &mut Seq, n: u32) -> Item {
    s.ev("response.completed", json!({"response": {"id": format!("resp_{n:03}"), "object": "response", "status": "completed", "model": OPENAI_MODEL, "output": [], "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}}))
}

/// A turn that only speaks.
pub fn openai_text(n: u32, parts: &[P]) -> Vec<Item> {
    let mut s = Seq(0);
    let mut v = oa_open(&mut s, n);
    v.extend(oa_text_block(&mut s, n, 0, parts));
    v.push(oa_close(&mut s, n));
    v
}

/// A turn that may speak first, then calls tools (each `(name, argument chunks)`), in parallel when more than one.
pub fn openai_tools(n: u32, pre: &[P], calls: &[(&str, &[&str])]) -> Vec<Item> {
    let mut s = Seq(0);
    let mut v = oa_open(&mut s, n);
    let mut index = 0;
    if !pre.is_empty() {
        v.extend(oa_text_block(&mut s, n, index, pre));
        index += 1;
    }
    for (name, chunks) in calls {
        v.extend(oa_call_block(&mut s, n, index, name, chunks));
        index += 1;
    }
    v.push(oa_close(&mut s, n));
    v
}

/// What LiteLLM actually sends: no `sequence_number`, no `response.in_progress`, a `[DONE]` terminator.
pub fn openai_litellm_text(n: u32, tokens: &[&str]) -> Vec<Item> {
    let mut v = vec![ev(
        "response.created",
        json!({"type": "response.created", "response": {"id": format!("resp_{n:03}"), "object": "response", "status": "in_progress", "output": []}}),
    )];
    v.push(ev("response.output_item.added", json!({"type": "response.output_item.added", "output_index": 0, "item": {"id": "msg_l", "type": "message", "role": "assistant", "content": []}})));
    for t in tokens {
        v.push(ev(
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "item_id": "msg_l", "output_index": 0, "content_index": 0, "delta": t}),
        ));
    }
    v.push(ev("response.completed", json!({"type": "response.completed", "response": {"id": format!("resp_{n:03}"), "object": "response", "status": "completed", "output": [], "usage": {"input_tokens": 10, "output_tokens": 5}}})));
    v.push(raw("data: [DONE]\n\n"));
    v
}

pub fn openai_error_midstream(n: u32, tokens: &[&'static str]) -> Vec<Item> {
    let mut s = Seq(0);
    let mut v = oa_open(&mut s, n);
    v.push(s.ev(
        "response.output_item.added",
        json!({"output_index": 0, "item": {"id": "msg_e", "type": "message", "status": "in_progress", "role": "assistant", "content": []}}),
    ));
    for t in tokens {
        v.push(s.ev("response.output_text.delta", json!({"item_id": "msg_e", "output_index": 0, "content_index": 0, "delta": t})));
    }
    v.push(
        s.ev("error", json!({"code": "server_error", "message": "The server had an error while processing your request", "param": null})),
    );
    v
}

pub fn openai_refusal(n: u32) -> Vec<Item> {
    let mut s = Seq(0);
    let mut v = oa_open(&mut s, n);
    v.push(s.ev(
        "response.output_item.added",
        json!({"output_index": 0, "item": {"id": "msg_r", "type": "message", "status": "in_progress", "role": "assistant", "content": []}}),
    ));
    v.push(s.ev(
        "response.refusal.delta",
        json!({"item_id": "msg_r", "output_index": 0, "content_index": 0, "delta": "I can't help with that."}),
    ));
    v.push(s.ev(
        "response.refusal.done",
        json!({"item_id": "msg_r", "output_index": 0, "content_index": 0, "refusal": "I can't help with that."}),
    ));
    v.push(oa_close(&mut s, n));
    v
}

pub fn openai_empty(n: u32) -> Vec<Item> {
    let mut s = Seq(0);
    let mut v = oa_open(&mut s, n);
    v.push(oa_close(&mut s, n));
    v
}

// ---------------------------------------------------------------------------------------------
// Anthropic Messages API
// ---------------------------------------------------------------------------------------------

pub const ANTHROPIC_MODEL: &str = "claude-sonnet-5-5";

fn an_open(n: u32, cache_read: u32) -> Vec<Item> {
    vec![ev(
        "message_start",
        json!({"type": "message_start", "message": {"id": format!("msg_{n:03}"), "type": "message", "role": "assistant", "model": ANTHROPIC_MODEL, "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 25, "output_tokens": 1, "cache_creation_input_tokens": 0, "cache_read_input_tokens": cache_read}}}),
    )]
}

fn an_text_block(index: u32, parts: &[P]) -> Vec<Item> {
    let mut v = vec![
        ev("content_block_start", json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}})),
        ev("ping", json!({"type": "ping"})),
    ];
    v.extend(pieces(parts, |t| {
        ev("content_block_delta", json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": t}}))
    }));
    v.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
    v
}

fn an_thinking_block(index: u32, thinking: &str, signature: &str) -> Vec<Item> {
    vec![
        ev(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        ),
        ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "thinking_delta", "thinking": thinking}}),
        ),
        ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "signature_delta", "signature": signature}}),
        ),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": index})),
    ]
}

fn an_tool_block(n: u32, index: u32, name: &str, chunks: &[&str]) -> Vec<Item> {
    let mut v = vec![ev(
        "content_block_start",
        json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": format!("toolu_{n:03}_{index}"), "name": name, "input": {}}}),
    )];
    for c in chunks {
        v.push(ev(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": c}}),
        ));
    }
    v.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
    v
}

fn an_close(stop: &str) -> Vec<Item> {
    vec![
        ev(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 12}}),
        ),
        ev("message_stop", json!({"type": "message_stop"})),
    ]
}

pub fn anthropic_text(n: u32, parts: &[P]) -> Vec<Item> {
    let mut v = an_open(n, 0);
    v.extend(an_text_block(0, parts));
    v.extend(an_close("end_turn"));
    v
}

/// Optional thinking, optional text, then tool_use blocks. `stop_reason` is `tool_use` unless `calls` is empty.
pub fn anthropic_tools(n: u32, thinking: Option<(&str, &str)>, pre: &[P], calls: &[(&str, &[&str])]) -> Vec<Item> {
    let mut v = an_open(n, 0);
    let mut index = 0;
    if let Some((t, sig)) = thinking {
        v.extend(an_thinking_block(index, t, sig));
        index += 1;
    }
    if !pre.is_empty() {
        v.extend(an_text_block(index, pre));
        index += 1;
    }
    for (name, chunks) in calls {
        v.extend(an_tool_block(n, index, name, chunks));
        index += 1;
    }
    v.extend(an_close(if calls.is_empty() { "end_turn" } else { "tool_use" }));
    v
}

pub fn anthropic_stop(n: u32, parts: &[P], stop: &str) -> Vec<Item> {
    let mut v = an_open(n, 0);
    v.extend(an_text_block(0, parts));
    v.extend(an_close(stop));
    v
}

pub fn anthropic_cached(n: u32, parts: &[P]) -> Vec<Item> {
    let mut v = an_open(n, 1024);
    v.extend(an_text_block(0, parts));
    v.extend(an_close("end_turn"));
    v
}

pub fn anthropic_error_midstream(n: u32, tokens: &[&'static str]) -> Vec<Item> {
    let mut v = an_open(n, 0);
    v.push(ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})));
    for t in tokens {
        v.push(ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}})));
    }
    v.push(ev("error", json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})));
    v
}

/// Error bodies for non-streaming failures.
pub fn openai_error_body(message: &str, code: &str) -> Value {
    json!({"error": {"message": message, "type": "invalid_request_error", "param": null, "code": code}})
}
pub fn anthropic_error_body(kind: &str, message: &str) -> Value {
    json!({"type": "error", "error": {"type": kind, "message": message}})
}

// ---------------------------------------------------------------------------------------------
// Seeds for tests/fixtures/sse/
// ---------------------------------------------------------------------------------------------

/// Serialise items as the SSE wire text (gates and delays are dropped: they are script directives, not wire bytes).
pub fn sse_text(items: &[Item]) -> String {
    let mut out = String::new();
    for it in items {
        if let Some(r) = &it.raw {
            out.push_str(r);
        } else if let Some(c) = &it.comment {
            out.push_str(&format!(": {c}\n\n"));
        } else if let Some(d) = &it.data {
            if let Some(e) = &it.event {
                out.push_str(&format!("event: {e}\n"));
            }
            match d {
                Value::String(s) => out.push_str(&format!("data: {s}\n\n")),
                other => out.push_str(&format!("data: {other}\n\n")),
            }
        }
    }
    out
}

pub struct Seed {
    pub provider: &'static str,
    pub case: &'static str,
    pub items: Vec<Item>,
}

#[rustfmt::skip]
pub fn seeds() -> Vec<Seed> {
    let t3: &[P] = &[P::Text("Hello"), P::Text(" there,"), P::Text(" how can I help?")];
    let sms: &[&str] = &["{\"to\":\"+6140", "0000000\",\"message\"", ":\"hi\"}"];
    let dtmf: &[&str] = &["{\"dtmfDigit\":\"1\"}"];
    vec![
        Seed { provider: "openai", case: "text_multi_token", items: openai_text(1, t3) },
        Seed { provider: "openai", case: "tool_call_arg_chunks", items: openai_tools(2, &[], &[("send-sms", sms)]) },
        Seed { provider: "openai", case: "parallel_tool_calls", items: openai_tools(3, &[P::Text("One moment.")], &[("send-dtmf", dtmf), ("send-sms", sms)]) },
        Seed { provider: "openai", case: "litellm_text_done", items: openai_litellm_text(4, &["Hello", " world"]) },
        Seed { provider: "openai", case: "error_midstream", items: openai_error_midstream(5, &["Partial", " text"]) },
        Seed { provider: "openai", case: "refusal", items: openai_refusal(6) },
        Seed { provider: "openai", case: "empty_turn", items: openai_empty(7) },
        Seed { provider: "anthropic", case: "text_multi_token", items: anthropic_text(1, t3) },
        Seed { provider: "anthropic", case: "tool_use_arg_chunks", items: anthropic_tools(2, None, &[], &[("send-sms", sms)]) },
        Seed { provider: "anthropic", case: "thinking_then_tool_use", items: anthropic_tools(3, Some(("The caller wants a text message.", "EqQBCkYIBRgCIkD-seeded-signature")), &[P::Text("Sending that now.")], &[("send-sms", sms)]) },
        Seed { provider: "anthropic", case: "parallel_tool_use", items: anthropic_tools(4, None, &[], &[("send-dtmf", dtmf), ("send-sms", sms)]) },
        Seed { provider: "anthropic", case: "cache_read_fields", items: anthropic_cached(5, t3) },
        Seed { provider: "anthropic", case: "error_midstream", items: anthropic_error_midstream(6, &["Partial", " text"]) },
        Seed { provider: "anthropic", case: "max_tokens", items: anthropic_stop(7, &[P::Text("Cut off")], "max_tokens") },
        Seed { provider: "anthropic", case: "refusal", items: anthropic_stop(8, &[P::Text("I can't help with that.")], "refusal") },
    ]
}

pub fn seed_file_text(seed: &Seed) -> String {
    let model = if seed.provider == "openai" { OPENAI_MODEL } else { ANTHROPIC_MODEL };
    format!(
        ": source: seeded (real capture pending user go-ahead)\n: provider: {}\n: case: {}\n: model: {}\n: date: 2026-12-08\n: generator: tests/support/streams.rs (documented event shapes, not real traffic)\n\n{}",
        seed.provider,
        seed.case,
        model,
        sse_text(&seed.items)
    )
}
