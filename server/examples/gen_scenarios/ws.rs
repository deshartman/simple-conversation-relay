//! Transport and session behaviour on the WebSocket, driven through the `http` service so no LLM is involved.
use crate::dsl::*;
use serde_json::json;

fn w(id: &str, desc: &str, steps: Vec<Step>) -> Scenario {
    sc("ws", id, "http", desc).steps(steps).with_bot()
}

/// An `agentSpeaking` info frame from Twilio (needs `events="speaker-events"` in the TwiML).
fn speaker(conn: &str, value: &str) -> Step {
    send(conn, json!({"type": "info", "name": "agentSpeaking", "value": value}))
}
/// Wait for a text frame with this token (reminders also carry `last:true`, so `expect_last` cannot tell them apart).
fn expect_token(conn: &str, token: &str) -> Step {
    expect_token_within(conn, token, 15000)
}
fn expect_token_within(conn: &str, token: &str, timeout_ms: u64) -> Step {
    Step::WsExpect { conn: conn.into(), n: None, until: Some(json!({"type": "text", "token": token})), timeout_ms: Some(timeout_ms) }
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    vec![
        w("first_frame_not_setup_then_setup", "a prompt before setup is dropped; a later setup still creates the session", vec![ws("c"), prompt("c", "too early"), idle(150), setup("c", "CA0001"), prompt("c", "hello"), expect_last("c")]),
        w("several_non_setup_first_frames", "dtmf, interrupt and info before setup are all dropped", vec![ws("c"), dtmf("c", "1"), interrupt_bare("c"), send("c", json!({"type": "info"})), idle(150), setup("c", "CA0001"), prompt("c", "hello"), expect_last("c")]),
        w("malformed_json_dropped", "invalid JSON is logged and dropped", vec![ws("c"), send_text("c", "{not json"), setup("c", "CA0001"), send_text("c", "also not json"), prompt("c", "hello"), expect_last("c")]),
        w("unknown_type_dropped", "an unknown frame type fails validation and is dropped", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "bogus"})), prompt("c", "hello"), expect_last("c")]),
        w("missing_type_dropped", "a frame without a type", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"voicePrompt": "x"})), prompt("c", "hello"), expect_last("c")]),
        w("json_array_dropped", "a JSON array frame", vec![ws("c"), setup("c", "CA0001"), send_text("c", "[1,2,3]"), prompt("c", "hello"), expect_last("c")]),
        w("json_null_dropped", "the JSON null", vec![ws("c"), setup("c", "CA0001"), send_text("c", "null"), prompt("c", "hello"), expect_last("c")]),
        w("prompt_missing_voice_prompt", "prompt without voicePrompt is dropped", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "prompt"})), prompt("c", "hello"), expect_last("c")]),
        w("prompt_wrong_type", "voicePrompt is a number", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "prompt", "voicePrompt": 5})), prompt("c", "hello"), expect_last("c")]),
        w("dtmf_wrong_type", "digit is a number", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "dtmf", "digit": 5})), prompt("c", "hello"), expect_last("c")]),
        w("setup_custom_parameters_wrong_type", "customParameters with a non-string value fails validation: no session", vec![ws("c"), send("c", json!({"type": "setup", "callSid": "CA0001", "customParameters": {"a": 1}})), prompt("c", "hi"), idle(200), setup("c", "CA0001"), prompt("c", "hello"), expect_last("c")]),
        w("second_setup", "a second setup goes to the session and is ignored", vec![ws("c"), setup("c", "CA0001"), setup("c", "CA0002"), prompt("c", "hello"), expect_last("c")]),
        w("info_and_error_frames", "info and error frames produce no output", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "info", "description": "x"})), send("c", json!({"type": "error", "description": "boom"})), prompt("c", "hello"), expect_last("c")]),
        w("passthrough_extra_fields", "unknown fields on frames are accepted", vec![ws("c"), send("c", json!({"type": "setup", "callSid": "CA0001", "futureField": {"a": 1}})), send("c", json!({"type": "prompt", "voicePrompt": "hello", "extra": [1, 2], "last": true})), expect_last("c")]),
        w("prompt_without_lang", "prompt with no lang", vec![ws("c"), setup("c", "CA0001"), send("c", json!({"type": "prompt", "voicePrompt": "hello"})), expect_last("c")]),
        w("setup_without_call_sid", "no callSid: session works, nothing registered", vec![ws("c"), send("c", json!({"type": "setup"})), prompt("c", "hello"), expect_last("c")]),
        w("two_sockets_independent", "two sockets, two sessions", vec![ws("a"), ws("b"), setup("a", "CA000A"), setup("b", "CA000B"), prompt("a", "from a"), expect_last("a"), prompt("b", "from b"), expect_last("b")]),
        w("same_call_sid_twice_then_close_first", "a second socket with the same CallSid replaces the map entry; closing the first removes it", vec![ws("a"), setup("a", "CA0001"), ws("b"), setup("b", "CA0001"), close("a"), idle(200), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "defaultContext"}))]),
        w("update_after_close", "the session is gone after the socket closes", vec![ws("c"), setup("c", "CA0001"), post_json("before", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "defaultContext"})), close("c"), idle(200), post_json("after", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "defaultContext"}))]),
        w("silence_reminders_then_end", "greeting on/off starts the clock; two reminders then an unresponsive end frame", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), expect("c", 3)]).config("silence_fast"),
        w("silence_one_message", "greeting on/off starts the clock; one reminder then end", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), expect("c", 2)]).config("silence_one_message"),
        w("silence_no_messages", "greeting on/off starts the clock; no reminders: the first breach ends the call", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), expect("c", 1)]).config("silence_no_messages"),
        w("silence_disabled", "silence detection off: nothing arrives", vec![ws("c"), setup("c", "CA0001"), idle(900)]).config("silence_disabled"),
        w("silence_dtmf_resets_after_reminder", "a dtmf frame after the first reminder resets the breach count: the first reminder is spoken again", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), expect_token("c", "Still there?"), dtmf("c", "1"), expect_token("c", "Still there?"), close("c")]).config("silence_fast"),
        w("silence_info_does_not_reset", "info frames do not reset the clock: the first reminder still arrives on schedule after the greeting ends", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), idle(150), send("c", json!({"type": "info"})), idle(150), send("c", json!({"type": "info"})), expect("c", 1)]).config("silence_fast"),
        w("silence_dtmf_resets", "a dtmf frame restarts the clock", vec![ws("c"), setup("c", "CA0001"), idle(100), dtmf("c", "1"), expect("c", 1)]).config("silence_fast"),
        w("silence_stops_after_close", "the running timer is cancelled when the socket closes", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), close("c"), idle(900), get("alive", "/")]).config("silence_fast"),
        w("silence_not_started_before_setup", "no session, no timer", vec![ws("c"), idle(900)]).config("silence_fast"),
        // v4.16.5: the clock starts when the agent stops speaking. Each case that says "no reminder yet" ends with a probe
        // (a later prompt, answered in order) because the harness compares frame order, not time: a reminder that fired early
        // would sit before the probe's reply.
        w("silence_reply_still_speaking_then_off", "the reply's last:true goes out while the agent is still speaking: no clock until agentSpeaking off, then a reminder", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), prompt("c", "hello"), wait_req("bot", 1), speaker("c", "on"), release("g1"), expect_token("c", "Reply one."), idle(1200), prompt("c", "probe"), expect_token("c", "You said: probe"), speaker("c", "off"), expect_token("c", "Still there?"), close("c")]).config("silence_fast").bot(vec![bot_held("g1", "Reply one.")]),
        w("silence_reminder_speech_keeps_breach_count", "a reminder's own agentSpeaking on/off does not reset the breach count: reminder 1, reminder 2, then end", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), expect_token("c", "Still there?"), speaker("c", "on"), speaker("c", "off"), expect_token("c", "Just checking you are still there?"), speaker("c", "on"), speaker("c", "off"), expect_type("c", "end"), close("c")]).config("silence_fast"),
        w("silence_late_speaking_on_stops_clock", "agentSpeaking on arriving just after last:true stops the already-running clock; the off restarts it", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), prompt("c", "hello"), expect_token("c", "You said: hello"), speaker("c", "on"), idle(1200), prompt("c", "probe"), expect_token("c", "You said: probe"), speaker("c", "off"), expect_token("c", "Still there?"), close("c")]).config("silence_fast"),
        w("silence_prompt_stops_clock", "a prompt stops a running clock while the reply is slow: no reminder before the reply", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), speaker("c", "off"), idle(150), prompt("c", "hello"), wait_req("bot", 1), idle(1200), release("g1"), expect_token("c", "Slow reply."), close("c")]).config("silence_fast").bot(vec![bot_held("g1", "Slow reply.")]),
        w("silence_greeting_off_starts_clock", "no clock while the greeting plays; the clock starts at its off (here after a probe prompt shows nothing fired early)", vec![ws("c"), setup("c", "CA0001"), speaker("c", "on"), idle(1200), prompt("c", "probe"), expect_token("c", "You said: probe"), speaker("c", "off"), expect_token("c", "Still there?"), close("c")]).config("silence_fast"),
        // Frame order is the same on v4.16.5 and v4.16.6; only timing differs (v4.16.5 waits 20 s before the clock starts).
        // The expect has a generous timeout and no deadline is asserted. RE-CHECK at v4.16.6.
        w("silence_no_speaker_events", "no agentSpeaking frames at all: the reply's last:true arms the clock and a reminder still arrives", vec![ws("c"), setup("c", "CA0001"), prompt("c", "hello"), expect_token("c", "You said: hello"), expect_token_within("c", "Still there?", 45000), close("c")]).config("silence_fast"),
        w("listen_mode_silence_off", "listen mode disables silence detection", vec![ws("c"), setup("c", "CA0001"), idle(900)]).config("listen_mode_silence"),
        w("listen_mode_absent_section", "Server.ListenMode missing: defaults to off", vec![ws("c"), setup("c", "CA0001"), prompt("c", "hello"), expect_last("c")]).config("listen_mode_absent"),
        w("silence_section_absent", "no SilenceDetection: defaults (20 s) apply, nothing within the test", vec![ws("c"), setup("c", "CA0001"), prompt("c", "hello"), expect_last("c"), idle(300)]).config("silence_absent"),
        w("lang_switch_config_fallback", "no declared languages in the call: the config languages are the allow-list; fr-FR switches the voice", vec![ws("c"), setup("c", "CA0001"), prompt_lang("c", "bonjour", "fr-FR"), expect_last("c")]).config("lang_fallback"),
        w("lang_switch_declared_by_call", "crLanguages and crTtsLanguage in the setup", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt_lang("c", "bonjour", "fr-FR"), expect_last("c")]),
        w("lang_same_language_no_frame", "the active language is detected again: no frame", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt_lang("c", "hello", "en-AU"), expect_last("c")]),
        w("lang_tag_only", "a bare 'fr' resolves to fr-FR", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt_lang("c", "bonjour", "fr"), expect_last("c")]),
        w("lang_undeclared", "a language the call did not declare: no frame", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt_lang("c", "guten tag", "de-DE"), expect_last("c")]),
        w("lang_repeat_and_back", "fr then fr then en: one frame each time the language changes", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "en-AU,fr-FR", "crTtsLanguage": "en-AU"})), prompt_lang("c", "un", "fr-FR"), expect_last("c"), prompt_lang("c", "deux", "fr-FR"), expect_last("c"), prompt_lang("c", "three", "en-US"), expect_last("c")]),
        w("lang_declared_with_spaces", "crLanguages with spaces and empty items", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": " en-AU , ,fr-FR ", "crTtsLanguage": "en-AU"})), prompt_lang("c", "bonjour", "fr-FR"), expect_last("c")]),
        w("lang_declared_empty_falls_back", "an empty crLanguages falls back to the config", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": ""})), prompt_lang("c", "bonjour", "fr-FR"), expect_last("c")]).config("lang_fallback"),
        w("lang_first_declared_wins_per_tag", "en-AU and en-NZ declared: a bare 'en' resolves to the first", vec![ws("c"), setup_custom("c", "CA0001", json!({"crLanguages": "fr-FR,en-AU,en-NZ", "crTtsLanguage": "fr-FR"})), prompt_lang("c", "hello", "en"), expect_last("c")]),
    ]
}
