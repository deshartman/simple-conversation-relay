//! The typed API against node's golden files, plus error behaviour.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::twiml::{
    AttrValue, Connect, ConversationRelay, Interruptible, Language, Node, Parameter, Play,
    TwimlError, VoiceResponse,
};

fn golden(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/twiml")
        .join(format!("{name}.xml"));
    fs::read_to_string(p).unwrap()
}

#[test]
fn empty_response() {
    assert_eq!(
        VoiceResponse::new().to_xml().unwrap(),
        golden("empty_response")
    );
    assert_eq!(VoiceResponse::new().to_string(), golden("empty_response"));
}

#[test]
fn play_loop() {
    let xml = VoiceResponse::new()
        .play(Play::new("https://demo.twilio.com/docs/classic.mp3").loop_(3))
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("play_loop"));
}

#[test]
fn play_empty_url_self_closes() {
    let xml = VoiceResponse::new().play(Play::new("")).to_xml().unwrap();
    assert_eq!(xml, golden("play_empty_text"));
}

#[test]
fn connect_self_closing() {
    let xml = VoiceResponse::new()
        .connect(Connect::new().action("u"))
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("connect_self_closing"));
}

#[test]
fn connect_relay_full() {
    let relay = ConversationRelay::new("wss://h/x")
        .attr("interruptible", Interruptible::Bool(true))
        .attr("dtmfDetection", false)
        .attr("hints", vec!["a", "b"])
        .attr("welcomeGreeting", "Hi \"there\" & <you> \u{e9} \n x\ttab")
        .attr("empty", "")
        .language(Language::new("en-US").tts_provider("Google"))
        .parameter("n", "it's 'q' > <")
        .parameter("e", "");
    let xml = VoiceResponse::new()
        .connect(
            Connect::new()
                .action("https://h/handoff?a=1&b=<2>")
                .conversation_relay(relay),
        )
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("connect_relay_full"));
}

#[test]
fn parameter_without_value_and_interleaved_children() {
    let relay = ConversationRelay::new("wss://h/x").push(Parameter::without_value("a"));
    let xml = VoiceResponse::new()
        .connect(Connect::new().conversation_relay(relay))
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("parameter_value_unset"));

    let relay = ConversationRelay::new("wss://h/x")
        .language(Language::new("a"))
        .parameter("p1", "v1")
        .language(Language::new("b"))
        .parameter("p2", "v2");
    let xml = VoiceResponse::new()
        .connect(Connect::new().conversation_relay(relay))
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("child_order_interleaved"));
}

#[test]
fn play_text_escapes() {
    let xml = VoiceResponse::new()
        .play(Play::new("a<b>c&d\"e\r\n\t'f"))
        .to_xml()
        .unwrap();
    assert_eq!(xml, golden("play_text_escapes"));
}

#[test]
fn interruptible_values() {
    let render = |v: Interruptible| AttrValue::from(v).render();
    assert_eq!(render(Interruptible::Bool(false)), "false");
    assert_eq!(render(Interruptible::None), "none");
    assert_eq!(render(Interruptible::Dtmf), "dtmf");
    assert_eq!(render(Interruptible::Speech), "speech");
    assert_eq!(render(Interruptible::Any), "any");
}

#[test]
fn bad_names_and_text_are_errors() {
    let bad_attr = VoiceResponse::new().push(Node::new("N").attr("bad name", "x"));
    assert!(matches!(bad_attr.to_xml(), Err(TwimlError::InvalidName(_))));
    let bad_element = VoiceResponse::new().push(Node::new("1a"));
    assert!(matches!(
        bad_element.to_xml(),
        Err(TwimlError::InvalidName(_))
    ));
    let bad_text = VoiceResponse::new().play(Play::new("a\u{1}b"));
    assert_eq!(bad_text.to_xml(), Err(TwimlError::InvalidText { index: 1 }));
    // null attribute values are skipped before the name is checked, like xmlbuilder
    let null_bad = VoiceResponse::new().push(Node::new("N").attr("bad name", AttrValue::Null));
    assert_eq!(
        null_bad.to_xml().unwrap(),
        r#"<?xml version="1.0" encoding="UTF-8"?><Response><N/></Response>"#
    );
}

#[cfg(feature = "json")]
#[test]
fn attrs_from_json_keeps_order_and_rejects_objects() {
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(r#"{"z":1.0,"a":[1,null,"x"],"m":null,"b":true,"c":1e21}"#).unwrap();
    let xml = VoiceResponse::new()
        .connect(
            Connect::new().conversation_relay(
                ConversationRelay::new("wss://h")
                    .attrs_from_json(&map)
                    .unwrap(),
            ),
        )
        .to_xml()
        .unwrap();
    assert_eq!(
        xml,
        r#"<?xml version="1.0" encoding="UTF-8"?><Response><Connect><ConversationRelay url="wss://h" z="1" a="1  x" b="true" c="1e+21"/></Connect></Response>"#
    );

    let bad: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(r#"{"languages":{"a":1}}"#).unwrap();
    assert_eq!(
        ConversationRelay::new("wss://h")
            .attrs_from_json(&bad)
            .unwrap_err(),
        TwimlError::ObjectAttribute("languages".into())
    );
}
