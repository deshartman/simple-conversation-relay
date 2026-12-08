//! The `anthropic` response service against the fake Messages endpoint.
use crate::dsl::*;
use serde_json::json;

fn a(id: &str, desc: &str, llm: Vec<LlmResponse>, steps: Vec<Step>) -> Scenario {
    sc("anthropic", id, "anthropic", desc).anthropic(llm).steps(steps)
}
fn text(n: u32, parts: &[P]) -> LlmResponse {
    sse(st::anthropic_text(n, parts))
}
fn hello(n: u32) -> LlmResponse {
    text(n, &[P::Text("Hello"), P::Text(" there"), P::Text("!")])
}
fn tool(n: u32, pre: &[P], name: &str, args: &[&str]) -> LlmResponse {
    sse(st::anthropic_tools(n, None, pre, &[(name, args)]))
}
const SMS: &[&str] = &["{\"to\":\"+6140", "0000009\",\"message\"", ":\"Hello & welcome\"}"];
const END: &[&str] = &["{\"conversationSummary\":\"caller said goodbye\"}"];
const SALES: &str = "SALES CONTEXT: you are the sales agent.";
const FR: &[(&str, &str)] = &[];

fn tool_case(id: &str, desc: &str, name: &str, args: &[&str]) -> Scenario {
    a(id, desc, vec![tool(1, &[], name, args), text(2, &[P::Text("Done."), P::Text(" Anything else?")])], call("please do it"))
}
fn declared(conn: &str) -> Step {
    setup_custom(conn, "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"}))
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    let _ = FR;
    let held = |n| text(n, &[P::Text("Hello"), P::Text(" there"), P::Hold("g1"), P::Text(" friend"), P::Text(", how are you?")]);
    let err = |kind: &str| st::anthropic_error_body(kind, "scripted failure");
    let mut v = vec![
        a("plain_turn", "multi-token reply: text frames then one empty last frame", vec![hello(1)], call("hi")),
        a("tokens_without_spaces", "deltas are forwarded as they come", vec![text(1, &[P::Text("Hel"), P::Text("lo"), P::Text(" wor"), P::Text("ld")])], call("hi")),
        a("two_turns_history", "the second request carries the first exchange", vec![hello(1), text(2, &[P::Text("Second")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), prompt("c", "two"), expect_last("c")]),
        a("shipped_system", "the shipped context as system block 1 with cache_control, the setup dump as block 2", vec![hello(1)], call("hi")).shipped(),
        a("setup_dump_passthrough", "setup fields, unknown fields and customParameters in the second system block", vec![hello(1)], vec![ws("c"), send("c", json!({"type": "setup", "callSid": "CA0001", "futureField": {"nested": [1, 2.5, "x"], "empty": {}, "list": []}, "customParameters": {"callReference": "ref-9", "name": "Zo\u{eb}"}})), prompt("c", "hi"), expect_last("c")]),
        a("setup_context_key", "customParameters.contextKey selects another context", vec![hello(1)], vec![ws("c"), setup_custom("c", "CA0001", json!({"contextKey": "salesContext"})), prompt("c", "hi"), expect_last("c")]).asset("salesContext.md", SALES),
        a("status_callback_notes", "status callbacks are appended to the call notes block", vec![hello(1)], vec![ws("c"), setup("c", "CA0001"), post_form("s1", "/twilioStatusCallback", &[("CallSid", "CA0001"), ("CallStatus", "in-progress")]), post_form("s2", "/twilioStatusCallback", &[("CallSid", "CA0001"), ("CallStatus", "completed")]), prompt("c", "hi"), expect_last("c")]),
        a("effort_env", "ANTHROPIC_EFFORT in output_config", vec![hello(1)], call("hi")).env("ANTHROPIC_EFFORT", "high"),
        a("max_tokens_env", "ANTHROPIC_MAX_TOKENS", vec![hello(1)], call("hi")).env("ANTHROPIC_MAX_TOKENS", "256"),
        a("model_env", "ANTHROPIC_MODEL", vec![hello(1)], call("hi")).env("ANTHROPIC_MODEL", "claude-test-model"),
        a("tools_with_everything", "both conditional tools", vec![hello(1)], call("hi")).asset("salesContext.md", SALES).with_bot(),
        a("base_bare", "ANTHROPIC_BASE_URL is the bare host: /v1/messages", vec![hello(1)], call("hi")).base("bare"),
        a("base_v1", "ANTHROPIC_BASE_URL ends in /v1: the SDK does not de-duplicate", vec![hello(1)], call("hi")).base("v1"),
        a("base_v1_slash", "ANTHROPIC_BASE_URL ends in /v1/", vec![hello(1)], call("hi")).base("v1_slash"),
        a("base_prefix", "ANTHROPIC_BASE_URL with a prefix", vec![hello(1)], call("hi")).base("prefix"),
        tool_case("tool_send_dtmf", "send-dtmf: sendDigits frame, then the follow-up", "send-dtmf", &["{\"dtmfDigit\":\"5\"}"]),
        tool_case("tool_send_dtmf_invalid", "invalid digits: the model is told", "send-dtmf", &["{\"dtmfDigit\":\"abc\"}"]),
        tool_case("tool_play_media", "play-media with every option", "play-media", &["{\"source\":\"https://example.test/a.mp3\",", "\"loop\":2,\"interruptible\":true,\"preemptible\":false}"]),
        tool_case("tool_play_media_no_source", "no source", "play-media", &["{}"]),
        tool_case("tool_set_silence_detection", "silence off", "set-silence-detection", &["{\"enabled\":false}"]).config("silence_fast"),
        tool_case("tool_send_sms", "send-sms: the Messages.json form body", "send-sms", SMS),
        tool_case("tool_send_sms_failure", "Twilio refuses the message", "send-sms", SMS).twilio_messages(400, json!({"code": 21211, "message": "Invalid 'To' Phone Number", "status": 400})),
        tool_case("tool_unknown_tool", "an unknown tool: an is_error tool_result and the turn continues", "no-such-tool", &["{}"]),
        tool_case("tool_malformed_args", "truncated arguments: the SDK's lenient partial-JSON parse", "send-dtmf", &["{\"dtmfDigit\":"]),
        tool_case("tool_empty_args", "no argument deltas at all", "send-dtmf", &[]),
        tool_case("tool_change_context", "change-context", "change-context", &["{\"newContext\":\"salesContext\",\"handoffSummary\":\"caller wants to buy\"}"]).asset("salesContext.md", SALES),
        tool_case("tool_change_context_unknown", "change-context to a missing context", "change-context", &["{\"newContext\":\"ghost\",\"handoffSummary\":\"x\"}"]).asset("salesContext.md", SALES),
        tool_case("tool_ask_chatbot_failure", "the bot fails", "ask-chatbot", &["{\"message\":\"balance?\"}"]).with_bot().bot(vec![bot_status(500)]),
    ];
    v.push(a("tool_switch_language_in_call", "a declared language", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"fr-FR\",\"transcriptionLanguage\":\"fr-FR\"}"]), text(2, &[P::Text("Bien s\u{fb}r.")])], vec![ws("c"), declared("c"), prompt("c", "francais"), expect_last("c")]));
    v.push(a("tool_switch_language_undeclared", "an undeclared language is refused", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"de-DE\"}"]), text(2, &[P::Text("Sorry.")])], vec![ws("c"), declared("c"), prompt("c", "x"), expect_last("c")]));
    v.push(a("tool_set_listen_mode_on_then_off", "listen mode on then off", vec![tool(1, &[], "set-listen-mode", &["{\"enabled\":true}"]), text(2, &[P::Text("Muted.")]), tool(3, &[], "set-listen-mode", &["{\"enabled\":false}"]), text(4, &[P::Text("Back.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "mute"), wait_req("anthropic", 2), idle(300), prompt("c", "unmute"), expect_last("c")]));
    v.push(a("tool_end_call_farewell", "end-call with nothing said: a farewell request with tool_choice none, then the end frame", vec![tool(1, &[], "end-call", END), text(2, &[P::Text("Goodbye!")])], call("bye")));
    v.push(a("tool_end_call_after_speech", "end-call after speaking: no follow-up", vec![tool(1, &[P::Text("Goodbye.")], "end-call", END)], call("bye")));
    v.push(a("tool_live_agent_handoff", "live-agent-handoff after speaking", vec![tool(1, &[P::Text("Transferring you.")], "live-agent-handoff", &["{\"summary\":\"wants a person\"}"])], call("agent please")));
    v.push(a("tool_live_agent_handoff_farewell", "live-agent-handoff with nothing said", vec![tool(1, &[], "live-agent-handoff", &["{\"summary\":\"wants a person\"}"]), text(2, &[P::Text("One moment.")])], call("agent please")));
    v.push(a("tool_ask_chatbot", "ask-chatbot: spoken as written, no follow-up", vec![tool(1, &[P::Text("One moment.")], "ask-chatbot", &["{\"message\":\"balance?\"}"])], call("balance?")).with_bot().bot(vec![bot_json("Your balance is ten dollars.")]));
    v.push(a("tool_parallel_calls", "two tool_use blocks: both tool_results in ONE user message, one follow-up", vec![sse(st::anthropic_tools(1, None, &[], &[("send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), ("set-silence-detection", &["{\"enabled\":false}"])])), text(2, &[P::Text("Both done.")])], call("x")));
    v.push(a("tool_chain", "the follow-up calls another tool", vec![tool(1, &[], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), tool(2, &[], "send-dtmf", &["{\"dtmfDigit\":\"2\"}"]), text(3, &[P::Text("Both sent.")])], call("x")));
    v.push(a("thinking_tool_roundtrip", "thinking + tool_use: the thinking block is resent verbatim", vec![sse(st::anthropic_tools(1, Some(("The caller wants a text.", "EqQBseeded-signature-0001")), &[P::Text("Texting now.")], &[("send-sms", SMS)])), text(2, &[P::Text("Sent.")]), text(3, &[P::Text("Welcome.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "text me"), expect_last("c"), prompt("c", "thanks"), expect_last("c")]));
    v.push(a("tool_preamble_join", "text, a tool, follow-up text: the join space", vec![tool(1, &[P::Text("Sure")], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), text(2, &[P::Text("Done")])], call("x")));
    v.push(a("tool_history_next_turn", "tool_use and tool_result stay in history", vec![tool(1, &[P::Text("Texting.")], "send-sms", SMS), text(2, &[P::Text("Sent.")]), text(3, &[P::Text("You're welcome.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "text me"), expect_last("c"), prompt("c", "thanks"), expect_last("c")]));
    v.push(a("prompt_during_tool", "a prompt arrives while a tool runs: its text joins the tool_result user message", vec![tool(1, &[P::Text("Checking.")], "ask-chatbot", &["{\"message\":\"slow\"}"]), text(2, &[P::Text("Second turn.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), expect("c", 1), wait_req("bot", 1), prompt("c", "y"), idle(300), release("g2"), expect_last("c"), idle(400)]).with_bot().bot(vec![bot_held("g2", "Late answer.")]));
    // ---- barge-in ----
    v.push(a("interrupt_midstream", "interrupt after two tokens: the stream is aborted and the heard text recorded", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt("c", "Hello there"), idle(300), prompt("c", "two"), expect_last("c")]).aborts());
    v.push(a("interrupt_without_heard", "interrupt without a heard string records what was sent", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt_bare("c"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(a("interrupt_after_complete", "interrupt after the turn finished", vec![hello(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), interrupt("c", "Hello there!"), idle(200), prompt("c", "two"), expect_last("c")]));
    v.push(a("superseded_prompt", "a new prompt while streaming", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), prompt("c", "two"), expect_last("c"), idle(400)]));
    v.push(a("close_mid_stream", "socket closes during a stream", vec![held(1)], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), close("c"), idle(300), get("alive", "/")]));
    v.push(a("interrupt_during_tool", "interrupt while ask-chatbot waits", vec![tool(1, &[P::Text("Checking.")], "ask-chatbot", &["{\"message\":\"slow\"}"]), text(2, &[P::Text("After.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), expect("c", 1), wait_req("bot", 1), interrupt("c", "Checking."), idle(200), release("g2"), idle(600)]).with_bot().bot(vec![bot_held("g2", "Late answer.")]));
    // ---- failures ----
    v.push(a("error_500_retried_once", "500 twice: one retry, then the turn fails and nothing is spoken", vec![fail(500, err("api_error")), fail(500, err("api_error"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 2), idle(500)]));
    v.push(a("error_429_then_ok", "429 then success", vec![fail(429, err("rate_limit_error")), hello(2)], call("hi")));
    v.push(a("error_529_then_ok", "529 overloaded then success", vec![fail(529, err("overloaded_error")), hello(2)], call("hi")));
    v.push(a("error_400_not_retried", "400 is not retried", vec![fail(400, err("invalid_request_error"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 1), idle(500)]));
    v.push(a("error_401", "401", vec![fail(401, err("authentication_error"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 1), idle(500)]));
    v.push(a("error_404_wrong_base", "404 (base URL with an extra /v1)", vec![fail(404, json!({"error": "not found"}))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 1), idle(500)]));
    v.push(a("error_in_followup", "the follow-up fails after a tool ran: endTurn still sends last", vec![tool(1, &[], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), fail(400, err("invalid_request_error"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 2), idle(500)]));
    v.push(a("stream_reset_midbody", "the connection drops after a token", vec![sse_end(st::anthropic_text(1, &[P::Text("Part")]).into_iter().take(4).collect(), "reset")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("anthropic", 1), idle(600)]));
    v.push(a("stream_error_event", "an overloaded error event mid-stream", vec![sse(st::anthropic_error_midstream(1, &["Partial", " text"]))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), expect("c", 2), idle(500)]));
    v.push(a("stream_no_message_stop", "the stream ends without message_stop", vec![sse({ let mut s = st::anthropic_text(1, &[P::Text("Cut"), P::Text(" off")]); s.pop(); s })], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), expect("c", 2), idle(500)]));
    v.push(a("stream_max_tokens", "stop_reason max_tokens: still one last", vec![sse(st::anthropic_stop(1, &[P::Text("Cut off")], "max_tokens"))], call("hi")));
    v.push(a("stream_refusal", "stop_reason refusal", vec![sse(st::anthropic_stop(1, &[P::Text("I can't help with that.")], "refusal"))], call("hi")));
    v.push(a("stream_empty_content", "no content blocks at all", vec![sse(vec![st::ev("message_start", json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})), st::ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}})), st::ev("message_stop", json!({"type": "message_stop"}))])], call("hi")));
    v.push(a("stream_cache_read", "cache_read_input_tokens in usage", vec![sse(st::anthropic_cached(1, &[P::Text("Cached"), P::Text(" reply")]))], call("hi")));
    v.push(a("stream_keepalive_ping_and_unknown", "SSE comments, ping and unknown event types", vec![sse(vec![st::comment("keep-alive"), st::ev("message_start", json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 1}}})), st::ev("something_new", json!({"type": "something_new"})), st::ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})), st::ev("ping", json!({"type": "ping"})), st::ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hi"}})), st::ev("content_block_stop", json!({"type": "content_block_stop", "index": 0})), st::ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}})), st::ev("message_stop", json!({"type": "message_stop"}))])], call("hi")));
    v.push(a("stream_unicode_deltas", "multi-byte characters across deltas", vec![text(1, &[P::Text("caf\u{e9} "), P::Text("\u{1F600}"), P::Text(" \u{65e5}\u{672c}\u{2028}x")])], call("hi")));
    // ---- /conversation and context updates ----
    v.push(a("conversation_text", "/conversation accumulates the reply", vec![hello(1)], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(a("conversation_second_message", "a second message reuses the session", vec![hello(1), text(2, &[P::Text("Again.")])], vec![save(post_json("one", "/conversation", json!({"message": "first"})), "sid", "/sessionId"), post_json("two", "/conversation", json!({"sessionId": "${sid}", "message": "second"}))]));
    v.push(a("conversation_llm_error", "the LLM fails: 500 with the message", vec![fail(400, err("invalid_request_error"))], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(a("conversation_tool_say", "ask-chatbot over /conversation", vec![tool(1, &[P::Text("One sec.")], "ask-chatbot", &["{\"message\":\"x\"}"])], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]).with_bot().bot(vec![bot_json("Bot says hi.")]));
    v.push(a("update_context_switch", "/updateResponseService swaps the system block mid-call", vec![hello(1), text(2, &[P::Text("Sales here.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "salesContext"})), prompt("c", "two"), expect_last("c")]).asset("salesContext.md", SALES));
    v.push(a("update_context_unknown", "an unknown key is a 400", vec![], vec![ws("c"), setup("c", "CA0001"), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "ghost"}))]));
    v.push(a("outbound_call_reference_in_notes", "outbound properties reach the call notes through the callReference", vec![hello(1)], vec![bearer(post_json("out", "/outboundCall", json!({"properties": {"phoneNumber": "+61400000002", "callReference": "ref-77", "firstname": "Ada"}})), "fake-outbound-key"), ws("a"), setup_custom("a", "CA0001", json!({"callReference": "ref-77"})), prompt("a", "hi"), expect_last("a")]));
    v
}
