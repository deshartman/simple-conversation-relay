//! `TwilioService`'s logic: which TwiML to build (from `serverConfig.json` and per-call parameters) and how an outbound
//! call is placed. The kit is only touched in `adapters/twilio/`.
use super::{CallRef, CallRequest, TwilioError, TwilioRest};
use crate::assets::CachedAssets;
use crate::js::{JsObject, js_string, truthy};
use serde_json::{Map, Value};

/// Parameter names the TwiML declares for the session's language allow-list.
pub const CALL_LANGUAGES_PARAM: &str = "crLanguages";
pub const CALL_TTS_LANGUAGE_PARAM: &str = "crTtsLanguage";
/// Attributes of a `<Language>` that are carried over from the config.
const LANGUAGE_ATTRS: [&str; 4] = ["ttsProvider", "voice", "transcriptionProvider", "speechModel"];

/// One `<Language>`: the code and the attributes present in the config (truthy values only).
#[derive(Debug, Clone, PartialEq)]
pub struct LanguageSpec {
    pub code: String,
    pub attrs: Vec<(&'static str, Value)>,
}

/// Everything the TwiML adapter needs to write the `<Connect><ConversationRelay>` document.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectSpec {
    pub action_url: String,
    pub relay_url: String,
    /// `ConversationRelay` attributes after `url`, in config order (unset values already filtered out).
    pub attributes: Vec<(String, Value)>,
    pub languages: Vec<LanguageSpec>,
    /// `<Parameter>`s in order; `None` is a parameter without a value.
    pub parameters: Vec<(String, Option<Value>)>,
}

/// `filterUnsetValues`: drop null, empty strings and empty arrays.
fn filter_unset(config: &Map<String, Value>) -> Vec<(String, Value)> {
    config
        .iter()
        .filter(|(_, v)| !(v.is_null() || v.as_str() == Some("") || v.as_array().is_some_and(Vec::is_empty)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Build the TwiML description for a call. `parameters` is the per-call `parameters` value (any JSON): its entries
/// override config parameters of the same name; anything else a JS `Object.assign` would copy is copied the same way.
pub fn build_connect_spec(server_base_url: &str, assets: &CachedAssets, parameters: &Value) -> ConnectSpec {
    let filtered = filter_unset(assets.conversation_relay_config());
    // languages and parameters are child elements, never attributes.
    let config_parameters = filtered.iter().find(|(k, _)| k == "parameters").map(|(_, v)| v.clone());
    let mut attributes: Vec<(String, Value)> = filtered.into_iter().filter(|(k, _)| k != "languages" && k != "parameters").collect();

    // Silence detection starts its clock on Twilio's agentSpeaking `off`, so it needs speaker events. Add them to
    // whatever `events` (a space-separated list) the config has. With silence off, `events` is sent as configured.
    if assets.silence_detection().is_ok_and(|s| s.is_on()) {
        let current = attributes.iter().position(|(k, _)| k == "events");
        let events = current.map(|i| js_string(&attributes[i].1)).unwrap_or_default();
        let mut list: Vec<&str> = events.split_whitespace().collect();
        if !list.contains(&"speaker-events") {
            list.push("speaker-events");
            let joined = Value::String(list.join(" "));
            match current {
                Some(i) => attributes[i].1 = joined,
                None => attributes.push(("events".into(), joined)),
            }
        }
    }

    let languages: Vec<LanguageSpec> = assets
        .languages()
        .iter()
        .map(|(code, cfg)| LanguageSpec {
            code: code.clone(),
            attrs: LANGUAGE_ATTRS.iter().filter_map(|a| cfg.get(*a).filter(|v| truthy(v)).map(|v| (*a, v.clone()))).collect(),
        })
        .collect();

    let mut out: Vec<(String, Option<Value>)> = vec![];
    // Tell the session what this TwiML declared, so its language allow-list matches the call rather than SCR's config.
    if !languages.is_empty() {
        let codes = languages.iter().map(|l| l.code.as_str()).collect::<Vec<_>>().join(",");
        out.push((CALL_LANGUAGES_PARAM.into(), Some(Value::String(codes))));
    }
    if let Some((_, tts)) = attributes.iter().find(|(k, _)| k == "ttsLanguage").filter(|(_, v)| truthy(v)) {
        out.push((CALL_TTS_LANGUAGE_PARAM.into(), Some(tts.clone())));
    }

    // Config parameters first, then per-call ones: a per-call value overrides a config value of the same name, and each
    // name is emitted once (in JS object order). Config entries without a name or value are skipped.
    let mut merged = JsObject::default();
    if let Some(Value::Array(entries)) = &config_parameters {
        for entry in entries {
            let (Some(name), Some(value)) = (entry.get("name").and_then(Value::as_str), entry.get("value")) else { continue };
            if name.is_empty() || value.is_null() || value.as_str() == Some("") {
                continue;
            }
            merged.set(name.to_string(), Value::String(js_string(value)));
        }
    }
    merged.assign(parameters);
    for (name, value) in merged.into_entries() {
        out.push((name, if value.is_null() { None } else { Some(value) }));
    }

    ConnectSpec {
        action_url: format!("https://{server_base_url}/handoff"),
        relay_url: format!("wss://{server_base_url}/conversation-relay"),
        attributes,
        languages,
        parameters: out,
    }
}

/// `connectConversationRelay`: the TwiML to connect a call, or `None` when it cannot be generated.
pub fn connect_conversation_relay(server_base_url: &str, assets: &CachedAssets, parameters: &Value) -> Option<String> {
    tracing::info!(target: "TwilioService", "Generating TwiML for call with parameters: {}", parameters_for_log(parameters));
    let spec = build_connect_spec(server_base_url, assets, parameters);
    match crate::adapters::twilio::twiml::render_connect(&spec) {
        Ok(xml) => Some(xml),
        Err(e) => {
            tracing::error!(target: "TwilioService", "Error generating call TwiML: {e}");
            None
        }
    }
}

fn parameters_for_log(parameters: &Value) -> String {
    if truthy(parameters) { parameters.to_string() } else { "{}".into() }
}

/// `makeOutboundCall`: place a recorded call that connects to Conversation Relay.
pub async fn make_outbound_call(
    rest: &dyn TwilioRest,
    from_number: &str,
    server_base_url: &str,
    to_number: &str,
    assets: &CachedAssets,
    parameters: &Value,
) -> Result<CallRef, TwilioError> {
    let twiml = connect_conversation_relay(server_base_url, assets, parameters).ok_or_else(|| {
        let e = TwilioError("Failed to generate TwiML for conversation relay".into());
        tracing::error!(target: "TwilioService", "Make Outbound call error: {e}");
        e
    })?;
    let request = CallRequest {
        to: to_number.into(),
        from: from_number.into(),
        twiml,
        record: true,
        // Without these there is no visibility into an outbound call that rings out, is busy, or fails.
        status_callback: format!("https://{server_base_url}/twilioStatusCallback"),
        status_callback_method: "POST".into(),
        status_callback_events: ["initiated", "ringing", "answered", "completed"].map(String::from).to_vec(),
    };
    match rest.create_call(request).await {
        Ok(call) => {
            tracing::info!(target: "TwilioService", "Made a call from: {from_number} to: {to_number}");
            Ok(call)
        }
        Err(e) => {
            tracing::error!(target: "TwilioService", "Make Outbound call error: {e}");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assets(config: Value, languages: Value) -> CachedAssets {
        let mut cfg = config;
        if let Value::Object(langs) = languages {
            let list: Vec<Value> = langs
                .into_iter()
                .map(|(code, v)| {
                    let mut o = v.as_object().cloned().unwrap_or_default();
                    o.insert("code".into(), Value::String(code));
                    Value::Object(o)
                })
                .collect();
            if !list.is_empty() {
                cfg["languages"] = Value::Array(list);
            }
        }
        CachedAssets::from_server_config(json!({"ConversationRelay": {"Configuration": cfg}}))
    }

    fn xml(config: Value, languages: Value, params: Value) -> String {
        connect_conversation_relay("example.ngrok.dev", &assets(config, languages), &params).unwrap()
    }

    #[test]
    fn advertises_its_declared_languages_and_opening_tts_language_as_parameters() {
        let xml = xml(
            json!({"ttsLanguage": "multi", "ttsProvider": "ElevenLabs", "voice": "v1"}),
            json!({"en-AU": {"voice": "v1"}, "fr-FR": {"voice": "v2"}}),
            json!({"callReference": "ref1"}),
        );
        assert!(xml.contains("<Parameter name=\"crLanguages\" value=\"en-AU,fr-FR\"/>"), "{xml}");
        assert!(xml.contains("<Parameter name=\"crTtsLanguage\" value=\"multi\"/>"));
        // Caller-supplied parameters are still emitted alongside.
        assert!(xml.contains("<Parameter name=\"callReference\" value=\"ref1\"/>"));
    }

    #[test]
    fn omits_the_language_parameters_when_none_are_configured() {
        let xml = xml(json!({"voice": "v1"}), json!({}), Value::Null);
        assert!(!xml.contains("crLanguages"));
        assert!(!xml.contains("crTtsLanguage"));
    }

    fn count(xml: &str, name: &str) -> usize {
        xml.matches(&format!("<Parameter name=\"{name}\"")).count()
    }

    #[test]
    fn config_parameters_emits_config_parameters_as_parameters() {
        let xml = xml(json!({"voice": "v1", "parameters": [{"name": "contextKey", "value": "sales"}]}), json!({}), Value::Null);
        assert!(xml.contains("<Parameter name=\"contextKey\" value=\"sales\"/>"));
    }

    #[test]
    fn config_parameters_lets_per_call_parameters_override_config_ones_emitting_each_name_once() {
        let xml = xml(
            json!({"voice": "v1", "parameters": [{"name": "contextKey", "value": "sales"}, {"name": "other", "value": "x"}]}),
            json!({}),
            json!({"contextKey": "support"}),
        );
        assert_eq!(count(&xml, "contextKey"), 1);
        assert!(xml.contains("<Parameter name=\"contextKey\" value=\"support\"/>"));
        assert!(xml.contains("<Parameter name=\"other\" value=\"x\"/>"));
    }

    #[test]
    fn config_parameters_skips_config_entries_with_an_empty_name_or_value() {
        let xml = xml(
            json!({"voice": "v1", "parameters": [{"name": "callReference", "value": ""}, {"name": "a", "value": null}, {"name": "b"}, {"name": "", "value": "v"}]}),
            json!({}),
            Value::Null,
        );
        assert!(!xml.contains("<Parameter"));
    }

    #[test]
    fn config_parameters_emits_no_parameter_when_there_are_no_parameters_at_all() {
        assert!(!xml(json!({"voice": "v1"}), json!({}), Value::Null).contains("<Parameter"));
    }

    #[test]
    fn config_parameters_tolerates_a_parameters_value_that_is_not_an_array() {
        let xml = xml(json!({"voice": "v1", "parameters": {"contextKey": "sales"}}), json!({}), json!({"callReference": "r"}));
        assert!(xml.contains("<Parameter name=\"callReference\" value=\"r\"/>"));
        assert!(!xml.contains("contextKey"));
    }

    #[test]
    fn non_object_per_call_parameters_follow_object_assign() {
        let xml = xml(json!({"voice": "v1"}), json!({}), json!("ab"));
        assert!(xml.contains("<Parameter name=\"0\" value=\"a\"/><Parameter name=\"1\" value=\"b\"/>"), "{xml}");
    }

    // ---- speaker events follow silence detection (TwilioService.twiml.test.ts) --------------------------------

    fn events_of(config: Value, silence: Value) -> Option<String> {
        let a = CachedAssets::from_server_config(json!({"ConversationRelay": {"Configuration": config, "SilenceDetection": silence}}));
        let xml = connect_conversation_relay("example.ngrok.dev", &a, &json!({})).unwrap();
        xml.split(" events=\"").nth(1).map(|rest| rest.split('"').next().unwrap().to_string())
    }

    fn silence_on() -> Value {
        json!({"enabled": true, "secondsThreshold": 20, "messages": ["Still there?"]})
    }

    fn silence_off() -> Value {
        json!({"enabled": false, "secondsThreshold": 0, "messages": []})
    }

    /// TS: 'adds speaker-events when silence detection is on and events is missing'
    #[test]
    fn adds_speaker_events_when_silence_detection_is_on_and_events_is_missing() {
        assert_eq!(events_of(json!({"voice": "v1"}), silence_on()).as_deref(), Some("speaker-events"));
    }

    /// TS: 'keeps the configured events and adds speaker-events to them'
    #[test]
    fn keeps_the_configured_events_and_adds_speaker_events_to_them() {
        assert_eq!(events_of(json!({"events": "tokens-played"}), silence_on()).as_deref(), Some("tokens-played speaker-events"));
    }

    /// TS: 'does not repeat speaker-events already in the config'
    #[test]
    fn does_not_repeat_speaker_events_already_in_the_config() {
        assert_eq!(
            events_of(json!({"events": "speaker-events tokens-played"}), silence_on()).as_deref(),
            Some("speaker-events tokens-played")
        );
    }

    /// TS: 'leaves events as configured when silence detection is off'
    #[test]
    fn leaves_events_as_configured_when_silence_detection_is_off() {
        assert_eq!(events_of(json!({"voice": "v1"}), silence_off()), None);
        assert_eq!(events_of(json!({"events": "tokens-played"}), silence_off()).as_deref(), Some("tokens-played"));
    }

    /// TS: 'treats enabled without a positive secondsThreshold as off'
    #[test]
    fn treats_enabled_without_a_positive_seconds_threshold_as_off() {
        let mut s = silence_on();
        s["secondsThreshold"] = json!(0);
        assert_eq!(events_of(json!({"voice": "v1"}), s), None);
        assert_eq!(events_of(json!({"voice": "v1"}), json!({"enabled": true, "messages": []})), None);
    }
}
