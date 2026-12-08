//! Transport and session behaviour on the WebSocket, driven through the `http` service so no LLM is involved.
use crate::dsl::*;
use serde_json::json;

fn w(id: &str, desc: &str, steps: Vec<Step>) -> Scenario {
    sc("ws", id, "http", desc).steps(steps).with_bot()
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
        w("silence_reminders_then_end", "two reminders then an unresponsive end frame", vec![ws("c"), setup("c", "CA0001"), expect("c", 3)]).config("silence_fast"),
        w("silence_one_message", "one reminder then end", vec![ws("c"), setup("c", "CA0001"), expect("c", 2)]).config("silence_one_message"),
        w("silence_no_messages", "no reminders: the first breach ends the call", vec![ws("c"), setup("c", "CA0001"), expect("c", 1)]).config("silence_no_messages"),
        w("silence_disabled", "silence detection off: nothing arrives", vec![ws("c"), setup("c", "CA0001"), idle(900)]).config("silence_disabled"),
        w("silence_reset_by_prompt", "a prompt restarts the silence clock: the reply comes first (after the language frame), then the first reminder", vec![ws("c"), setup("c", "CA0001"), idle(100), prompt("c", "hello"), expect("c", 3)]).config("silence_fast"),
        w("silence_info_does_not_reset", "info frames do not reset the clock: the first reminder still arrives on schedule", vec![ws("c"), setup("c", "CA0001"), idle(150), send("c", json!({"type": "info"})), idle(150), send("c", json!({"type": "info"})), expect("c", 1)]).config("silence_fast"),
        w("silence_dtmf_resets", "a dtmf frame restarts the clock", vec![ws("c"), setup("c", "CA0001"), idle(100), dtmf("c", "1"), expect("c", 1)]).config("silence_fast"),
        w("silence_stops_after_close", "the timer is cancelled when the socket closes", vec![ws("c"), setup("c", "CA0001"), close("c"), idle(900), get("alive", "/")]).config("silence_fast"),
        w("silence_not_started_before_setup", "no session, no timer", vec![ws("c"), idle(900)]).config("silence_fast"),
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
