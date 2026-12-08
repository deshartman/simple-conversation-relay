//! The `openai` response service against the fake Responses endpoint.
use crate::dsl::*;
use serde_json::json;

fn o(id: &str, desc: &str, llm: Vec<LlmResponse>, steps: Vec<Step>) -> Scenario {
    sc("openai", id, "openai", desc).openai(llm).steps(steps)
}
fn text(n: u32, parts: &[P]) -> LlmResponse {
    sse(st::openai_text(n, parts))
}
fn hello(n: u32) -> LlmResponse {
    text(n, &[P::Text("Hello"), P::Text(" there"), P::Text("!")])
}
fn tool(n: u32, pre: &[P], name: &str, args: &[&str]) -> LlmResponse {
    sse(st::openai_tools(n, pre, &[(name, args)]))
}
const SMS: &[&str] = &["{\"to\":\"+6140", "0000009\",\"message\"", ":\"Hello & welcome\"}"];
const END: &[&str] = &["{\"conversationSummary\":\"caller said goodbye\"}"];
const SALES: &str = "SALES CONTEXT: you are the sales agent.";

/// A scenario with one tool call, a follow-up text, and the usual call frame.
fn tool_case(id: &str, desc: &str, name: &str, args: &[&str]) -> Scenario {
    o(id, desc, vec![tool(1, &[], name, args), text(2, &[P::Text("Done."), P::Text(" Anything else?")])], call("please do it"))
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    let mut v = vec![
        o("plain_turn", "multi-token reply: text frames then one empty last frame", vec![hello(1)], call("hi")),
        o("tokens_without_spaces", "deltas are forwarded as they come", vec![text(1, &[P::Text("Hel"), P::Text("lo"), P::Text(" wor"), P::Text("ld")])], call("hi")),
        o("two_turns_history", "the second request carries the first exchange", vec![hello(1), text(2, &[P::Text("Second")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), prompt("c", "two"), expect_last("c")]),
        o("shipped_instructions", "the shipped default context plus the 4-space setup dump, byte for byte", vec![hello(1)], call("hi")).shipped(),
        o("setup_dump_passthrough", "setup fields, unknown fields and customParameters in the dump", vec![hello(1)], vec![ws("c"), send("c", json!({"type": "setup", "callSid": "CA0001", "from": "+61400000001", "futureField": {"nested": [1, 2.5, "x"], "empty": {}, "list": []}, "customParameters": {"callReference": "ref-9", "crLanguages": "en-AU", "name": "Zo\u{eb}"}})), prompt("c", "hi"), expect_last("c")]),
        o("setup_context_key", "customParameters.contextKey selects another context for the call", vec![hello(1)], vec![ws("c"), setup_custom("c", "CA0001", json!({"contextKey": "salesContext"})), prompt("c", "hi"), expect_last("c")]).asset("salesContext.md", SALES),
        o("setup_context_key_missing", "an unknown contextKey falls back to the default context", vec![hello(1)], vec![ws("c"), setup_custom("c", "CA0001", json!({"contextKey": "ghost"})), prompt("c", "hi"), expect_last("c")]),
        o("setup_context_key_bad_chars", "a contextKey with path characters is rejected by the store", vec![hello(1)], vec![ws("c"), setup_custom("c", "CA0001", json!({"contextKey": "../secret"})), prompt("c", "hi"), expect_last("c")]),
        o("status_callback_injection", "status callbacks are appended to the instructions", vec![hello(1)], vec![ws("c"), setup("c", "CA0001"), post_form("s1", "/twilioStatusCallback", &[("CallSid", "CA0001"), ("CallStatus", "in-progress"), ("Note", "caf\u{e9}")]), post_form("s2", "/twilioStatusCallback", &[("CallSid", "CA0001"), ("CallStatus", "completed")]), prompt("c", "hi"), expect_last("c")]),
        o("status_callback_other_call", "a status callback for another CallSid changes nothing", vec![hello(1)], vec![ws("c"), setup("c", "CA0001"), post_form("s1", "/twilioStatusCallback", &[("CallSid", "CA7777"), ("CallStatus", "completed")]), prompt("c", "hi"), expect_last("c")]),
        o("effort_env", "OPENAI_EFFORT adds reasoning.effort", vec![hello(1)], call("hi")).env("OPENAI_EFFORT", "high"),
        o("model_env", "OPENAI_MODEL", vec![hello(1)], call("hi")).env("OPENAI_MODEL", "gpt-5"),
        o("tools_with_bot", "HTTP_BOT_URL registers ask-chatbot", vec![hello(1)], call("hi")).with_bot(),
        o("tools_with_two_contexts", "a second .md registers change-context with the enum from disk", vec![hello(1)], call("hi")).asset("salesContext.md", SALES).asset("supportContext.md", "SUPPORT CONTEXT"),
        o("tools_with_everything", "both conditional tools", vec![hello(1)], call("hi")).asset("salesContext.md", SALES).with_bot(),
        o("tools_ignore_non_md_assets", "only .md files count as contexts", vec![hello(1)], call("hi")).asset("notes.txt", "not a context").asset("bad name.md", "space in the key"),
        // ---- base URL shapes ----
        o("base_bare", "OPENAI_BASE_URL is the bare host: the path the SDK requests", vec![hello(1)], call("hi")).base("bare"),
        o("base_v1", "OPENAI_BASE_URL ends in /v1", vec![hello(1)], call("hi")).base("v1"),
        o("base_v1_slash", "OPENAI_BASE_URL ends in /v1/", vec![hello(1)], call("hi")).base("v1_slash"),
        o("base_prefix", "OPENAI_BASE_URL with a LiteLLM-style prefix", vec![hello(1)], call("hi")).base("prefix"),
        // ---- tools ----
        tool_case("tool_send_dtmf", "send-dtmf: a sendDigits frame, then the follow-up", "send-dtmf", &["{\"dtmfDigit\":\"5\"}"]),
        tool_case("tool_send_dtmf_invalid", "send-dtmf with letters: the frame is invalid and the model is told", "send-dtmf", &["{\"dtmfDigit\":\"abc\"}"]),
        tool_case("tool_send_dtmf_wait_chars", "digits with w, * and #", "send-dtmf", &["{\"dtmfDigit\":\"1w2*#\"}"]),
        tool_case("tool_play_media", "play-media with every option", "play-media", &["{\"source\":\"https://example.test/a.mp3\",", "\"loop\":2,\"interruptible\":true,\"preemptible\":false}"]),
        tool_case("tool_play_media_minimal", "play-media with only a source", "play-media", &["{\"source\":\"https://example.test/a.mp3\"}"]),
        tool_case("tool_play_media_negative_loop", "a negative loop fails frame validation", "play-media", &["{\"source\":\"https://example.test/a.mp3\",\"loop\":-1}"]),
        tool_case("tool_play_media_no_source", "no source: the tool refuses", "play-media", &["{}"]),
        tool_case("tool_set_silence_detection", "set-silence-detection off: no reminders afterwards", "set-silence-detection", &["{\"enabled\":false}"]).config("silence_fast"),
        tool_case("tool_set_silence_detection_not_boolean", "a string instead of a boolean", "set-silence-detection", &["{\"enabled\":\"no\"}"]),
        tool_case("tool_set_silence_when_disabled_in_config", "silence off in the config: a no-op", "set-silence-detection", &["{\"enabled\":true}"]).config("silence_disabled"),
        tool_case("tool_send_sms", "send-sms: the Messages.json form body, then the follow-up", "send-sms", SMS),
        tool_case("tool_send_sms_edge_region", "send-sms with TWILIO_EDGE and TWILIO_REGION in the env", "send-sms", SMS).env("TWILIO_EDGE", "sydney").env("TWILIO_REGION", "au1"),
        tool_case("tool_send_sms_edge_only", "send-sms with only TWILIO_EDGE in the env", "send-sms", SMS).env("TWILIO_EDGE", "sydney"),
        tool_case("tool_send_sms_failure", "Twilio refuses the message: the model is told", "send-sms", SMS).twilio_messages(400, json!({"code": 21211, "message": "Invalid 'To' Phone Number", "status": 400})),
        tool_case("tool_send_sms_missing_args", "no arguments: Twilio is asked with undefined fields", "send-sms", &["{}"]),
        tool_case("tool_switch_language_declared", "a declared language: a language frame", "switch-language", &["{\"ttsLanguage\":\"fr-FR\",\"transcriptionLanguage\":\"fr-FR\"}"]).env("X", "1"),
        tool_case("tool_unknown_tool", "the model calls a tool that does not exist: no follow-up", "no-such-tool", &["{}"]),
        tool_case("tool_malformed_args", "arguments that are not JSON: no follow-up", "send-dtmf", &["{\"dtmfDigit\":"]),
        tool_case("tool_empty_args", "an empty argument string", "send-dtmf", &[""]),
        tool_case("tool_ask_chatbot_failure", "the bot fails: the model gets the failure text and answers", "ask-chatbot", &["{\"message\":\"what is my balance?\"}"]).with_bot().bot(vec![bot_status(500)]),
        tool_case("tool_ask_chatbot_timeout", "the bot is too slow", "ask-chatbot", &["{\"message\":\"slow one\"}"]).with_bot().bot(vec![bot_delayed(2000, "late")]).env("HTTP_BOT_TIMEOUT_MS", "300"),
        tool_case("tool_change_context", "change-context: history is cleared, the instructions switch, the summary is appended", "change-context", &["{\"newContext\":\"salesContext\",\"handoffSummary\":\"caller wants to buy\"}"]).asset("salesContext.md", SALES),
        tool_case("tool_change_context_unknown", "change-context to a context that is not on disk", "change-context", &["{\"newContext\":\"ghost\",\"handoffSummary\":\"x\"}"]).asset("salesContext.md", SALES),
        tool_case("tool_change_context_missing_summary", "no handoffSummary", "change-context", &["{\"newContext\":\"salesContext\"}"]).asset("salesContext.md", SALES),
        tool_case("tool_change_context_not_registered", "the model calls change-context with a single context: unknown tool", "change-context", &["{\"newContext\":\"defaultContext\",\"handoffSummary\":\"x\"}"]),
        tool_case("tool_ask_chatbot_not_registered", "ask-chatbot without HTTP_BOT_URL: unknown tool", "ask-chatbot", &["{\"message\":\"hi\"}"]),
    ];
    // tools whose follow-up depends on the call being declared
    v.push(o("tool_switch_language_in_call", "a declared language: a language frame, then the follow-up", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"fr-FR\",\"transcriptionLanguage\":\"fr-FR\"}"]), text(2, &[P::Text("Bien s\u{fb}r.")])], vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt("c", "parlez francais"), expect_last("c")]));
    v.push(o("tool_switch_language_substituted", "a bare fr is mapped to the declared fr-FR and the model is told", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"fr\"}"]), text(2, &[P::Text("Oui.")])], vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt("c", "x"), expect_last("c")]));
    v.push(o("tool_switch_language_undeclared", "an undeclared language is refused", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"de-DE\"}"]), text(2, &[P::Text("Sorry.")])], vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt("c", "x"), expect_last("c")]));
    v.push(o("tool_switch_language_multi", "'multi' passes through untouched", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"multi\",\"transcriptionLanguage\":\"multi\"}"]), text(2, &[P::Text("Ok.")])], vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt("c", "x"), expect_last("c")]));
    v.push(o("tool_switch_language_no_args", "no language given: the tool refuses", vec![tool(1, &[], "switch-language", &["{}"]), text(2, &[P::Text("Hm.")])], call("x")));
    v.push(o("tool_switch_language_then_auto", "a manual switch stops the automatic switching", vec![tool(1, &[], "switch-language", &["{\"ttsLanguage\":\"fr-FR\"}"]), text(2, &[P::Text("Ok.")]), text(3, &[P::Text("Fine.")])], vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR,es-ES", "crTtsLanguage": "en-AU"})), prompt("c", "x"), expect_last("c"), prompt_lang("c", "hola", "es-ES"), expect_last("c")]));
    v.push(o("tool_set_listen_mode_on", "listen mode on: the follow-up text is suppressed", vec![tool(1, &[], "set-listen-mode", &["{\"enabled\":true}"]), text(2, &[P::Text("Muted.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), wait_req("openai", 2), idle(300)]));
    v.push(o("tool_set_listen_mode_on_then_off", "listen mode on, then off again on a later turn", vec![tool(1, &[], "set-listen-mode", &["{\"enabled\":true}"]), text(2, &[P::Text("Muted.")]), tool(3, &[], "set-listen-mode", &["{\"enabled\":false}"]), text(4, &[P::Text("Back.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "mute"), wait_req("openai", 2), idle(300), prompt("c", "unmute"), expect_last("c")]));
    v.push(o("tool_set_listen_mode_not_boolean", "a string instead of a boolean", vec![tool(1, &[], "set-listen-mode", &["{\"enabled\":\"yes\"}"]), text(2, &[P::Text("Hm.")])], call("x")));
    v.push(o("tool_set_listen_mode_config_on_tool_off", "listen mode starts on from the config; the tool turns it off", vec![tool(1, &[], "set-listen-mode", &["{\"enabled\":false}"]), text(2, &[P::Text("Heard me?")])], call("x")).config("listen_mode_on"));
    v.push(o("tool_end_call_farewell", "end-call with nothing said: a farewell turn with tool_choice none, then the deferred end frame", vec![tool(1, &[], "end-call", END), text(2, &[P::Text("Goodbye!")])], call("bye")));
    v.push(o("tool_end_call_after_speech", "end-call after speaking: no follow-up; last, then end", vec![tool(1, &[P::Text("Goodbye.")], "end-call", END)], call("bye")));
    v.push(o("tool_end_call_missing_args", "end-call without a summary", vec![tool(1, &[P::Text("Bye.")], "end-call", &["{}"])], call("bye")));
    v.push(o("tool_live_agent_handoff", "live-agent-handoff after speaking: end frame with handoffData", vec![tool(1, &[P::Text("Transferring you.")], "live-agent-handoff", &["{\"summary\":\"wants a person\"}"])], call("agent please")));
    v.push(o("tool_live_agent_handoff_farewell", "live-agent-handoff with nothing said: a farewell turn", vec![tool(1, &[], "live-agent-handoff", &["{\"summary\":\"wants a person\"}"]), text(2, &[P::Text("One moment.")])], call("agent please")));
    v.push(o("tool_end_call_in_listen_mode", "terminal tool in listen mode: text suppressed, end still ships", vec![tool(1, &[P::Text("Bye.")], "end-call", END)], vec![ws("c"), setup("c", "CA0001"), prompt("c", "bye"), expect_type("c", "end")]).config("listen_mode_on"));
    v.push(o("tool_ask_chatbot", "ask-chatbot: the reply is spoken as written and there is no follow-up", vec![tool(1, &[P::Text("One moment.")], "ask-chatbot", &["{\"message\":\"what is my balance?\"}"])], call("balance?")).with_bot().bot(vec![bot_json("Your balance is ten dollars.")]));
    v.push(o("tool_ask_chatbot_no_preamble", "ask-chatbot with nothing said first", vec![tool(1, &[], "ask-chatbot", &["{\"message\":\"hello bot\"}"])], call("x")).with_bot());
    v.push(o("tool_ask_chatbot_empty_reply", "the bot says nothing: not spoken, the model follows up", vec![tool(1, &[], "ask-chatbot", &["{\"message\":\"x\"}"]), text(2, &[P::Text("It had nothing.")])], call("x")).with_bot().bot(vec![bot_json("   ")]));
    v.push(o("tool_ask_chatbot_listen_mode", "ask-chatbot in listen mode: the reply is not spoken", vec![tool(1, &[], "ask-chatbot", &["{\"message\":\"x\"}"]), text(2, &[P::Text("Muted.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), wait_req("openai", 2), idle(300)]).with_bot().config("listen_mode_on"));
    v.push(o("tool_preamble_then_tool_then_text", "text, a tool, then follow-up text: the join space between the two texts", vec![tool(1, &[P::Text("Sure.")], "send-sms", SMS), text(2, &[P::Text("Sent.")])], call("text me")));
    v.push(o("tool_parallel_calls", "two tool calls in one response: each runs and each triggers a follow-up", vec![sse(st::openai_tools(1, &[], &[("send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), ("set-silence-detection", &["{\"enabled\":false}"])])), text(2, &[P::Text("First.")]), text(3, &[P::Text("Second.")])], call("x")));
    v.push(o("tool_chain", "the follow-up calls another tool", vec![tool(1, &[], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), tool(2, &[], "send-dtmf", &["{\"dtmfDigit\":\"2\"}"]), text(3, &[P::Text("Both sent.")])], call("x")));
    v.push(o("tool_history_next_turn", "the function_call and its output are in the next request's input", vec![tool(1, &[P::Text("Texting.")], "send-sms", SMS), text(2, &[P::Text("Sent.")]), text(3, &[P::Text("You're welcome.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "text me"), expect_last("c"), prompt("c", "thanks"), expect_last("c")]));
    // ---- barge-in and ordering ----
    let held = |n| text(n, &[P::Text("Hello"), P::Text(" there"), P::Hold("g1"), P::Text(" friend"), P::Text(", how are you?")]);
    v.push(o("interrupt_midstream", "interrupt after two tokens: the rest is dropped and only the heard text is recorded", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), wait_req("openai", 1), interrupt("c", "Hello there"), idle(200), release("g1"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(o("interrupt_without_heard", "interrupt without utteranceUntilInterrupt records what was sent", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt_bare("c"), idle(200), release("g1"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(o("interrupt_heard_shorter", "the caller heard less than was sent", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt("c", "Hel"), idle(200), release("g1"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(o("interrupt_heard_empty", "an empty heard string records nothing", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt("c", ""), idle(200), release("g1"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(o("interrupt_after_complete", "interrupt after the turn finished changes nothing", vec![hello(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), interrupt("c", "Hello there!"), idle(200), prompt("c", "two"), expect_last("c")]));
    v.push(o("interrupt_with_no_turn", "interrupt before any prompt", vec![hello(1)], vec![ws("c"), setup("c", "CA0001"), interrupt("c", "x"), idle(200), prompt("c", "one"), expect_last("c")]));
    v.push(o("interrupt_twice", "two interrupts in a row", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), interrupt("c", "Hello there"), interrupt("c", "Hello"), idle(200), release("g1"), idle(300), prompt("c", "two"), expect_last("c")]));
    v.push(o("superseded_prompt", "a new prompt while streaming: the old stream is abandoned without a last frame", vec![held(1), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), prompt("c", "two"), expect_last("c"), release("g1"), idle(400)]));
    v.push(o("superseded_before_first_token", "the first stream has produced nothing when superseded", vec![sse(vec![st::hold("g1"), st::ev("response.created", json!({"type": "response.created", "response": {"id": "r"}}))]), text(2, &[P::Text("Second.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), wait_req("openai", 1), prompt("c", "two"), expect_last("c"), release("g1"), idle(300)]));
    v.push(o("close_mid_stream", "socket closes during a stream: no crash", vec![held(1)], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect("c", 2), close("c"), idle(200), release("g1"), idle(300), get("alive", "/")]));
    v.push(o("interrupt_during_tool", "interrupt while ask-chatbot is waiting: the late reply and the skipped follow-up", vec![tool(1, &[P::Text("Checking.")], "ask-chatbot", &["{\"message\":\"slow\"}"]), text(2, &[P::Text("After.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), expect("c", 1), wait_req("bot", 1), interrupt("c", "Checking."), idle(200), release("g2"), idle(500)]).with_bot().bot(vec![bot_held("g2", "Late answer.")]));
    v.push(o("superseded_during_tool", "a new prompt while a tool runs", vec![tool(1, &[P::Text("Checking.")], "ask-chatbot", &["{\"message\":\"slow\"}"]), text(2, &[P::Text("Second turn.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), expect("c", 1), wait_req("bot", 1), prompt("c", "y"), expect_last("c"), release("g2"), idle(500)]).with_bot().bot(vec![bot_held("g2", "Late answer.")]));
    v.push(o("close_during_tool", "socket closes while a tool runs", vec![tool(1, &[P::Text("Checking.")], "ask-chatbot", &["{\"message\":\"slow\"}"]), text(2, &[P::Text("After.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "x"), expect("c", 1), wait_req("bot", 1), close("c"), idle(200), release("g2"), idle(500), get("alive", "/")]).with_bot().bot(vec![bot_held("g2", "Late answer.")]));
    v.push(o("last_waits_for_inflight_tool", "the last frame waits for the tool that is still running", vec![sse(st::openai_tools(1, &[P::Text("Looking.")], &[("ask-chatbot", &["{\"message\":\"x\"}"])]))], call("x")).with_bot().bot(vec![bot_delayed(300, "Answer.")]));
    // ---- failures ----
    v.push(o("error_500_retried", "500 three times: the SDK retries twice, then the turn fails and nothing is spoken", vec![fail(500, st::openai_error_body("server error", "server_error")), fail(500, st::openai_error_body("server error", "server_error")), fail(500, st::openai_error_body("server error", "server_error"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 3), idle(400)]));
    v.push(o("error_429_then_ok", "429 then success: one retry", vec![fail(429, st::openai_error_body("rate limited", "rate_limit_exceeded")), hello(2)], call("hi")));
    v.push(o("error_400_not_retried", "400 is not retried", vec![fail(400, st::openai_error_body("bad request", "invalid_request"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 1), idle(400)]));
    v.push(o("error_401", "401 is not retried", vec![fail(401, st::openai_error_body("Incorrect API key", "invalid_api_key"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 1), idle(400)]));
    v.push(o("error_404", "404 (a base URL without /v1 behind a real gateway)", vec![fail(404, json!({"error": "not found"}))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 1), idle(400)]));
    v.push(o("error_409_retried", "409 is retried", vec![fail(409, st::openai_error_body("conflict", "conflict")), hello(2)], call("hi")));
    v.push(o("error_408_retried", "408 is retried", vec![fail(408, st::openai_error_body("timeout", "timeout")), hello(2)], call("hi")));
    v.push(o("error_no_scripted_reply", "the fake has nothing left to say (500 with a non-OpenAI body)", vec![], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 3), idle(400)]));
    v.push(o("error_in_followup", "the follow-up request fails after a tool ran", vec![tool(1, &[], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), fail(400, st::openai_error_body("bad", "x"))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 2), idle(400)]));
    v.push(o("stream_reset_midbody", "the connection drops after two tokens", vec![sse_end(vec![st::openai_text(1, &[P::Text("Part"), P::Text("ial")]).remove(0), st::openai_text(1, &[P::Text("Part")]).remove(2)], "reset")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 1), idle(500)]));
    v.push(o("stream_ends_without_completed", "the stream just ends: no last frame", vec![sse(st::openai_text(1, &[P::Text("Cut"), P::Text(" off")]).into_iter().take(7).collect())], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), expect("c", 2), idle(400)]));
    v.push(o("stream_error_event", "an error event mid-stream", vec![sse(st::openai_error_midstream(1, &["Partial", " text"]))], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), expect("c", 2), idle(400)]));
    v.push(o("stream_litellm_style", "no sequence_number, no in_progress, a [DONE] terminator", vec![sse(st::openai_litellm_text(1, &["Hello", " from", " LiteLLM"]))], call("hi")));
    v.push(o("stream_keepalive_and_unknown_events", "SSE comments and event types the service does not know", vec![sse(vec![st::comment("keep-alive"), st::ev("response.created", json!({"type": "response.created", "response": {"id": "r"}})), st::ev("response.reasoning_summary_text.delta", json!({"type": "response.reasoning_summary_text.delta", "delta": "thinking"})), st::comment("keep-alive"), st::ev("response.output_text.delta", json!({"type": "response.output_text.delta", "delta": "Hi"})), st::ev("response.something.new", json!({"type": "response.something.new"})), st::ev("response.completed", json!({"type": "response.completed", "response": {"id": "r"}}))])], call("hi")));
    v.push(o("stream_refusal", "a refusal: no text frames, one last", vec![sse(st::openai_refusal(1))], call("hi")));
    v.push(o("stream_empty_turn", "no output at all: one empty last frame", vec![sse(st::openai_empty(1))], call("hi")));
    v.push(o("stream_empty_delta", "an empty delta is ignored", vec![text(1, &[P::Text(""), P::Text("Hi"), P::Text("")])], call("hi")));
    v.push(o("stream_invalid_json_event", "an event whose data is not JSON", vec![sse(vec![st::raw("event: response.output_text.delta\ndata: {not json\n\n")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("openai", 1), idle(500)]));
    v.push(o("stream_crlf_and_split_lines", "CRLF line endings", vec![sse(vec![st::raw("event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\r\n\r\n"), st::raw("event: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\"}}\r\n\r\n")])], call("hi")));
    v.push(o("stream_u2028_in_delta", "U+2028 inside a delta", vec![text(1, &[P::Text("line\u{2028}break"), P::Text(" ok")])], call("hi")));
    v.push(o("stream_unicode_deltas", "multi-byte characters split across deltas", vec![text(1, &[P::Text("caf\u{e9} "), P::Text("\u{1F600}"), P::Text(" \u{65e5}\u{672c}")])], call("hi")));
    v.push(o("stream_text_after_tool_no_space", "follow-up text starting without a space after text that ended without one", vec![tool(1, &[P::Text("Sure")], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), text(2, &[P::Text("Done")])], call("x")));
    v.push(o("stream_text_after_tool_with_space", "follow-up text that already starts with a space", vec![tool(1, &[P::Text("Sure ")], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), text(2, &[P::Text(" Done")])], call("x")));
    // ---- the /conversation route and context updates ----
    v.push(o("conversation_text", "/conversation accumulates the streamed reply", vec![hello(1)], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(o("conversation_second_message", "a second message in the same session sends the history", vec![hello(1), text(2, &[P::Text("Again.")])], vec![save(post_json("one", "/conversation", json!({"message": "first"})), "sid", "/sessionId"), post_json("two", "/conversation", json!({"sessionId": "${sid}", "message": "second"}))]));
    v.push(o("conversation_tool_say", "ask-chatbot over /conversation: the say goes into the reply", vec![tool(1, &[P::Text("One sec.")], "ask-chatbot", &["{\"message\":\"x\"}"])], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]).with_bot().bot(vec![bot_json("Bot says hi.")]));
    v.push(o("conversation_llm_error", "the LLM fails: 500 with the error message", vec![fail(400, st::openai_error_body("bad request", "invalid_request"))], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(o("conversation_tool_without_say", "a tool with no say over /conversation", vec![tool(1, &[], "send-dtmf", &["{\"dtmfDigit\":\"1\"}"]), text(2, &[P::Text("Sent.")])], vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(o("update_context_switch", "/updateResponseService swaps the instructions mid-call", vec![hello(1), text(2, &[P::Text("Sales here.")])], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "salesContext"})), prompt("c", "two"), expect_last("c")]).asset("salesContext.md", SALES));
    v.push(o("update_context_unknown", "an unknown key is a 400 with the store's message", vec![], vec![ws("c"), setup("c", "CA0001"), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "ghost"}))]));
    v.push(o("update_context_bad_key", "a key with path characters", vec![], vec![ws("c"), setup("c", "CA0001"), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "../x"}))]));
    v.push(o("outbound_call_reference_in_prompt", "outbound properties reach the prompt through the callReference; the entry is removed when the socket closes", vec![hello(1), hello(2)], vec![bearer(post_json("out", "/outboundCall", json!({"properties": {"phoneNumber": "+61400000002", "callReference": "ref-77", "firstname": "Ada", "tier": "gold"}})), "fake-outbound-key"), ws("a"), setup_custom("a", "CA0001", json!({"callReference": "ref-77"})), prompt("a", "hi"), expect_last("a"), close("a"), idle(200), ws("b"), setup_custom("b", "CA0002", json!({"callReference": "ref-77"})), prompt("b", "hi"), expect_last("b")]));
    v.push(o("outbound_call_reference_unknown", "an unknown callReference gives an empty requestData", vec![hello(1)], vec![ws("a"), setup_custom("a", "CA0001", json!({"callReference": "never-seen"})), prompt("a", "hi"), expect_last("a")]));
    v
}
