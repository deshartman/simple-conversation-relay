//! TwiML bytes per serverConfig variant. The Twilio SDK decides attribute names, boolean text and escaping.
use crate::dsl::*;
use serde_json::json;

fn t(id: &str, desc: &str, config: Option<&str>, steps: Vec<Step>) -> Scenario {
    let s = sc("twiml", id, "http", desc).with_bot().steps(steps);
    match config {
        Some(c) => s.config(c),
        None => s,
    }
}

fn connect() -> Vec<Step> {
    vec![post_form("connect", "/connectConversationRelay", &[("CallSid", "CA0001")])]
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    let mut v = vec![t("default", "the shipped serverConfig.json", None, connect())];
    for (name, desc) in [
        ("tw_all_types", "every attribute type: strings, booleans, ints, floats, zero, negative, big, empty, null, arrays"),
        ("tw_hints", "hints attribute"),
        ("tw_intelligence", "intelligenceService attribute"),
        ("tw_no_languages", "no languages key: no Language elements and no crLanguages parameter"),
        ("tw_empty_languages", "empty languages array"),
        ("tw_language_partial", "Language elements with missing or extra attributes and one without a code"),
        ("tw_params_cfg", "parameters from the config"),
        ("tw_params_invalid", "config parameters entries that are skipped"),
        ("tw_escaping", "characters that need escaping in attribute values"),
        ("tw_unicode", "non-ASCII, emoji and U+2028 in an attribute"),
        ("tw_interrupt_true", "interruptible and welcomeGreetingInterruptible as boolean true"),
        ("tw_interrupt_false", "interruptible as boolean false"),
        ("tw_interrupt_speech", "interruptible speech"),
        ("tw_interrupt_dtmf", "interruptible dtmf"),
        ("tw_interrupt_none", "interruptible none"),
        ("tw_unknown_attr", "attributes the SDK does not know are passed through"),
        ("tw_attr_order", "attribute order follows the config key order"),
        ("tw_no_ttslanguage", "no ttsLanguage: no crTtsLanguage parameter"),
        ("tw_ttslanguage_en", "ttsLanguage en-US"),
        ("tw_empty_configuration", "Configuration is an empty object"),
        ("tw_no_configuration", "no Configuration key at all"),
        ("tw_languages_only_codes", "languages with only codes"),
        ("tw_duplicate_language_codes", "duplicate language codes: the later one wins in the map"),
    ] {
        v.push(t(&name.replacen("tw_", "", 1), desc, Some(name), connect()));
    }
    v.push(t("per_call_params", "per-call parameters appended after config parameters", Some("tw_params_cfg"), vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"newOne": "n", "another": "a"}}))]));
    v.push(t("per_call_overrides_config", "a per-call value replaces the config value of the same name and keeps its position", Some("tw_params_cfg"), vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"tier": "platinum", "callReference": "call-ref"}}))]));
    v.push(t("per_call_params_escaping", "special characters in per-call parameter values", None, vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"note": "a&b <c> \"d\" 'e'", "uni": "é\u{1F600}", "empty": "", "space name": "v"}}))]));
    v.push(t("per_call_params_reserved", "per-call parameters named crLanguages and crTtsLanguage", None, vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"crLanguages": "de-DE", "crTtsLanguage": "de-DE"}}))]));
    v.push(t("per_call_params_non_string", "numbers and booleans as per-call parameter values", None, vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"n": 5, "b": true, "z": null, "o": {"a": 1}, "l": [1, 2]}}))]));
    v.push(t("server_base_url_with_port", "SERVER_BASE_URL is a bare host; a port is used as given", None, connect()).env("SERVER_BASE_URL", "scr.example.test:8443"));
    v.push(t("server_base_url_with_scheme", "SERVER_BASE_URL given with a scheme (misconfiguration) is used verbatim", None, connect()).env("SERVER_BASE_URL", "https://scr.example.test"));
    v
}
