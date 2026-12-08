//! TwiML over the kit's `twiml` module. The kit decides attribute escaping, boolean text and number formatting (byte
//! parity with twilio-node as installed on `main`); the server decides which values reach it (`twilio::build_connect_spec`).
use crate::twilio::ConnectSpec;
use conversation_relay_kit::twiml::{AttrValue, Connect, ConversationRelay, Language, Parameter, Play, VoiceResponse};
use serde_json::Value;

/// A JSON value as a twilio-node attribute: scalars as JS prints them, arrays space-joined, objects `[object Object]`.
fn attr(v: &Value) -> AttrValue {
    match v {
        Value::Object(_) => AttrValue::Str("[object Object]".into()),
        Value::Array(items) => AttrValue::List(items.iter().map(attr).collect()),
        other => AttrValue::try_from(other).unwrap_or(AttrValue::Null),
    }
}

pub fn render_connect(spec: &ConnectSpec) -> Result<String, String> {
    let mut relay = ConversationRelay::new(spec.relay_url.clone());
    for (name, value) in &spec.attributes {
        relay = relay.attr(name.clone(), attr(value));
    }
    for lang in &spec.languages {
        let mut l = Language::new(lang.code.clone());
        for (name, value) in &lang.attrs {
            l = l.attr(*name, attr(value));
        }
        relay = relay.language(l);
    }
    for (name, value) in &spec.parameters {
        relay = match value {
            None => relay.push(Parameter::without_value(name.clone())),
            Some(v) => relay.parameter(name.clone(), attr(v).render()),
        };
    }
    VoiceResponse::new()
        .connect(Connect::new().action(spec.action_url.clone()).conversation_relay(relay))
        .to_xml()
        .map_err(|e| e.to_string())
}

/// The reply to `/handoff`: hold music for a live-agent handoff, an empty response (hang up) otherwise.
pub fn render_handoff(live_agent: bool) -> Result<String, String> {
    let mut response = VoiceResponse::new();
    if live_agent {
        response = response.play(Play::new("https://demo.twilio.com/docs/classic.mp3").loop_(3));
    }
    response.to_xml().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::CachedAssets;
    use crate::twilio::connect_conversation_relay;
    use serde_json::json;

    #[test]
    fn handoff_twiml_is_empty_or_hold_music() {
        assert_eq!(render_handoff(false).unwrap(), "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response/>");
        assert_eq!(
            render_handoff(true).unwrap(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Play loop=\"3\">https://demo.twilio.com/docs/classic.mp3</Play></Response>"
        );
    }

    #[test]
    fn shipped_config_renders_the_recorded_twiml_shape() {
        let shipped: Value = serde_json::from_str(include_str!("../../../assets/serverConfig.json")).unwrap();
        let xml = connect_conversation_relay("scr.example.test", &CachedAssets::from_server_config(shipped), &json!({})).unwrap();
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Connect action=\"https://scr.example.test/handoff\"><ConversationRelay url=\"wss://scr.example.test/conversation-relay\" welcomeGreeting="));
        assert!(xml.contains("dtmfDetection=\"true\" partialPrompts=\"false\""));
        assert!(!xml.contains("hints=") && !xml.contains("debug="), "empty attributes are filtered");
    }
}
