//! The `http` response service against the fake bot: reply parsing, limits, timeouts, auth headers and abort on interrupt.
use crate::dsl::*;
use serde_json::json;

fn h(id: &str, desc: &str, bot: Vec<BotResponse>, steps: Vec<Step>) -> Scenario {
    sc("http_bot", id, "http", desc).bot(bot).steps(steps)
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    vec![
        h("plain_turn_echo", "default fake bot echoes: one text frame with last true", vec![], call("hello there")),
        h("reply_plain_text", "text/plain reply", vec![bot_plain("A plain reply")], call("hi")),
        h("reply_json_charset", "application/json; charset=utf-8", vec![bot_raw("application/json; charset=utf-8", "{\"text\":\"with charset\"}")], call("hi")),
        h("reply_empty_text", "JSON text is the empty string", vec![bot_json("")], call("hi")),
        h("reply_no_text_field", "JSON without a text field: speaks nothing", vec![bot_raw("application/json", "{\"nope\":1}")], call("hi")),
        h("reply_text_not_string", "JSON text is a number", vec![bot_raw("application/json", "{\"text\":5}")], call("hi")),
        h("reply_json_null", "JSON null", vec![bot_raw("application/json", "null")], call("hi")),
        h("reply_invalid_json", "JSON content type with a broken body", vec![bot_raw("application/json", "{bad")], call("hi")),
        h("reply_html", "text/html is unusable", vec![bot_raw("text/html", "<p>hi</p>")], call("hi")),
        h("reply_empty_plain_text", "empty text/plain is unusable", vec![bot_plain("")], call("hi")),
        h("reply_no_content_type", "no content type", vec![BotResponse { body: Some("hi".into()), ..BotResponse::default() }], call("hi")),
        h("reply_multibyte", "multi-byte text round trips", vec![bot_json("caf\u{e9} \u{1F600} \u{2028}x")], call("hi")),
        h("status_500", "bot returns 500: the error message is spoken", vec![bot_status(500)], call("hi")),
        h("status_401", "bot returns 401", vec![bot_status(401)], call("hi")),
        h("status_204", "bot returns 204 with no body", vec![BotResponse { status: 204, ..BotResponse::default() }], call("hi")),
        h("oversize_declared", "Content-Length above 64 KB", vec![BotResponse { content_type: Some("text/plain".into()), body_len: Some(65537), ..BotResponse::default() }], call("hi")),
        h("oversize_chunked", "chunked body above 64 KB", vec![BotResponse { content_type: Some("text/plain".into()), body_len: Some(65537), chunked: true, ..BotResponse::default() }], call("hi")),
        h("at_limit_chunked", "chunked body of exactly 64 KB is accepted", vec![BotResponse { content_type: Some("text/plain".into()), body_len: Some(65536), chunked: true, ..BotResponse::default() }], call("hi")),
        h("timeout", "the bot answers after HTTP_BOT_TIMEOUT_MS: the error message is spoken", vec![bot_delayed(2000, "too late")], call("hi")).env("HTTP_BOT_TIMEOUT_MS", "300"),
        h("custom_error_message", "HTTP_BOT_ERROR_MESSAGE", vec![bot_status(500)], call("hi")).env("HTTP_BOT_ERROR_MESSAGE", "Custom failure wording."),
        h("auth_default_header", "HTTP_BOT_API_KEY goes in Authorization", vec![], call("hi")).env("HTTP_BOT_API_KEY", "fake-bot-credential"),
        h("auth_custom_header", "HTTP_BOT_AUTH_HEADER names the header", vec![], call("hi")).env("HTTP_BOT_API_KEY", "fake-bot-key").env("HTTP_BOT_AUTH_HEADER", "X-Bot-Key"),
        h("no_auth_header", "no key: no auth header", vec![], call("hi")),
        h("url_with_query", "query string on the bot URL is kept", vec![], call("hi")).env("HTTP_BOT_URL", "{BOT_URL}?token=abc&x=1"),
        h("request_body_shape", "the request body is {sessionId, text} with the call SID as the session", vec![], vec![ws("c"), setup("c", "CA0042"), prompt("c", "what is up"), expect_last("c")]),
        h("two_turns_same_session", "two prompts, same session id", vec![], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), expect_last("c"), prompt("c", "two"), expect_last("c")]),
        h("no_setup_session_id", "a setup without a callSid: the bot gets a generated session id", vec![], vec![ws("c"), send("c", json!({"type": "setup"})), prompt("c", "hi"), expect_last("c")]),
        h("dtmf_ignored", "dtmf events do nothing", vec![], vec![ws("c"), setup("c", "CA0001"), dtmf("c", "5"), idle(300)]),
        h("interrupt_aborts_request", "interrupt aborts the in-flight bot request (seen at the fake)", vec![bot_hang()], vec![ws("c"), setup("c", "CA0001"), prompt("c", "slow"), wait_req("bot", 1), interrupt("c", "partial"), idle(400)]).aborts(),
        h("interrupt_drops_late_reply", "a reply that arrives after an interrupt is not spoken", vec![bot_held("g1", "late")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "slow"), wait_req("bot", 1), interrupt("c", ""), release("g1"), idle(400)]),
        h("interrupt_without_request", "interrupt with nothing in flight", vec![], vec![ws("c"), setup("c", "CA0001"), interrupt("c", "x"), idle(200)]),
        h("superseded_prompt", "a newer prompt replaces the one in flight: only the newer reply is spoken", vec![bot_held("g1", "first"), bot_json("second")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), wait_req("bot", 1), prompt("c", "two"), expect_last("c"), release("g1"), idle(300)]),
        h("superseded_three_prompts", "three prompts in quick succession", vec![bot_held("g1", "first"), bot_held("g2", "second"), bot_json("third")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "one"), wait_req("bot", 1), prompt("c", "two"), wait_req("bot", 2), prompt("c", "three"), expect_last("c"), release("g1"), release("g2"), idle(300)]),
        h("close_mid_turn", "the socket closes while the bot is thinking: no crash, server keeps serving", vec![bot_held("g1", "ignored")], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("bot", 1), close("c"), release("g1"), idle(300), get("alive", "/")]),
        h("status_callback_event", "a status callback for a live call reaches the http service, which ignores it", vec![], vec![ws("c"), setup("c", "CA0001"), idle(100), post_form("status", "/twilioStatusCallback", &[("CallSid", "CA0001"), ("CallStatus", "in-progress")]), idle(200)]),
        h("empty_prompt_text", "an empty voicePrompt is passed on", vec![], call("")),
        h("listen_mode_suppresses_reply", "Server.ListenMode on: the reply is not sent", vec![], vec![ws("c"), setup("c", "CA0001"), prompt("c", "hi"), wait_req("bot", 1), idle(400)]).config("listen_mode_on"),
    ]
}
