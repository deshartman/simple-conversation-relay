//! Relay frames: every documented example parses, round trips and keeps unknown fields and order.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::relay::{
    EndFrame, FrameError, IncomingFrame, LanguageFrame, OutgoingFrame, PlayFrame, SendDigitsFrame,
    TextFrame,
};
use serde_json::{Value, json};

fn dir(sub: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/relay")
        .join(sub)
}

fn read(sub: &str, name: &str) -> String {
    fs::read_to_string(dir(sub).join(format!("{name}.json")))
        .unwrap()
        .trim_end()
        .to_owned()
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

#[test]
fn every_incoming_fixture_parses_and_round_trips() {
    let mut n = 0;
    for entry in fs::read_dir(dir("incoming")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let text = read("incoming", &name);
        let (frame, raw) =
            IncomingFrame::parse_with_raw(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        // raw keeps the exact wire order: serialising it gives the input text back
        assert_eq!(serde_json::to_string(&raw).unwrap(), text, "{name} raw");
        // the typed frame carries everything: same JSON value (order aside)
        assert_eq!(serde_json::to_value(&frame).unwrap(), raw, "{name} typed");
        // and the type matches the file name prefix
        let expect = match name.split('_').next().unwrap() {
            "setup" | "prompt" | "interrupt" | "dtmf" | "info" | "error" => {
                name.split('_').next().unwrap()
            }
            "unknown" => "futureFrame",
            "no" => "",
            other => panic!("unexpected fixture {other}"),
        };
        assert_eq!(frame.type_name(), expect, "{name}");
        // parse and parse_with_raw agree
        assert_eq!(IncomingFrame::parse(&text).unwrap(), frame, "{name}");
        // serde Deserialize goes through the same path
        assert_eq!(
            serde_json::from_str::<IncomingFrame>(&text).unwrap(),
            frame,
            "{name}"
        );
        n += 1;
    }
    assert_eq!(n, 16);
}

#[test]
fn setup_fields_and_custom_parameters_order() {
    let (f, _) = IncomingFrame::parse_with_raw(&read("incoming", "setup_full")).unwrap();
    let IncomingFrame::Setup(s) = f else { panic!() };
    assert_eq!(
        s.session_id.as_deref(),
        Some("VX00000000000000000000000000000000")
    );
    assert_eq!(s.parent_call_sid.as_deref(), Some(""));
    assert_eq!(s.caller_name.as_deref(), Some("Jane Doe"));
    assert_eq!(s.call_status.as_deref(), Some("RINGING"));
    assert!(s.extra.is_empty());
    let cp = s.custom_parameters.as_ref().unwrap();
    assert_eq!(
        cp.iter().map(|(k, _)| k).collect::<Vec<_>>(),
        ["zeta", "alpha", "caseId"]
    );
    assert_eq!(cp.get("caseId"), Some("12345"));
    assert_eq!(cp.get("missing"), None);
}

#[test]
fn setup_extras_are_kept_in_wire_order() {
    let (f, _) =
        IncomingFrame::parse_with_raw(&read("incoming", "setup_reconnect_extras")).unwrap();
    let IncomingFrame::Setup(s) = f else { panic!() };
    assert_eq!(
        s.extra.keys().collect::<Vec<_>>(),
        ["connectionType", "reconnectAttempt", "futureField"]
    );
    assert_eq!(s.extra["reconnectAttempt"], json!(2));
    assert_eq!(s.extra["futureField"], json!({"nested": [1, 2, 3]}));
    // `type` never leaks into extra
    assert!(!s.extra.contains_key("type"));
}

#[test]
fn typed_serialisation_is_documented_order_but_raw_keeps_wire_order() {
    let text = read("incoming", "setup_wire_order_differs");
    let (f, raw) = IncomingFrame::parse_with_raw(&text).unwrap();
    assert_eq!(
        keys(&raw),
        [
            "type",
            "to",
            "from",
            "callSid",
            "customParameters",
            "sessionId",
            "zzz"
        ]
    );
    let typed = serde_json::to_value(&f).unwrap();
    assert_eq!(
        keys(&typed),
        [
            "type",
            "sessionId",
            "callSid",
            "from",
            "to",
            "customParameters",
            "zzz"
        ]
    );
    assert_eq!(typed, raw);
    assert_eq!(serde_json::to_string(&raw).unwrap(), text);
    let IncomingFrame::Setup(s) = f else { panic!() };
    assert_eq!(
        s.custom_parameters
            .unwrap()
            .iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>(),
        ["b", "a"]
    );
}

#[test]
fn prompt_extras_and_fields() {
    let (f, _) = IncomingFrame::parse_with_raw(&read("incoming", "prompt_turnstate")).unwrap();
    let IncomingFrame::Prompt(p) = f else {
        panic!()
    };
    assert_eq!(p.voice_prompt, "I would like");
    assert_eq!(p.last, Some(false));
    assert_eq!(p.extra["turnState"], json!("interim"));
    let (f, _) = IncomingFrame::parse_with_raw(&read("incoming", "prompt_unknown_fields")).unwrap();
    let IncomingFrame::Prompt(p) = f else {
        panic!()
    };
    assert_eq!(
        p.extra.keys().collect::<Vec<_>>(),
        ["confidence", "extraObject"]
    );
    assert_eq!(p.lang.as_deref(), Some("es-MX"));
    let (f, _) = IncomingFrame::parse_with_raw(&read("incoming", "prompt_minimal")).unwrap();
    let IncomingFrame::Prompt(p) = f else {
        panic!()
    };
    assert_eq!(p.voice_prompt, "");
    assert_eq!(p.lang, None);
}

#[test]
fn interrupt_duration_stays_an_integer() {
    let text = read("incoming", "interrupt");
    let (f, _) = IncomingFrame::parse_with_raw(&text).unwrap();
    let IncomingFrame::Interrupt(i) = &f else {
        panic!()
    };
    assert_eq!(
        i.utterance_until_interrupt.as_deref(),
        Some("Hi! I can help you")
    );
    assert_eq!(
        i.duration_until_interrupt_ms.as_ref().unwrap().to_string(),
        "460"
    );
    assert_eq!(serde_json::to_string(&f).unwrap(), text);
}

#[test]
fn info_name_and_value_land_in_extra() {
    let (f, _) = IncomingFrame::parse_with_raw(&read("incoming", "info_config_updated")).unwrap();
    let IncomingFrame::Info(i) = f else { panic!() };
    assert_eq!(i.description, None);
    assert_eq!(i.extra["name"], json!("configUpdated"));
    assert_eq!(i.extra["value"], json!({"language": "en-US"}));
}

#[test]
fn unknown_type_keeps_the_whole_object() {
    let text = read("incoming", "unknown_type");
    let IncomingFrame::Unknown(u) = IncomingFrame::parse(&text).unwrap() else {
        panic!()
    };
    assert_eq!(u.type_, "futureFrame");
    assert_eq!(u.fields.keys().collect::<Vec<_>>(), ["type", "b", "a"]);
    let IncomingFrame::Unknown(u) = IncomingFrame::parse(&read("incoming", "no_type")).unwrap()
    else {
        panic!()
    };
    assert_eq!(u.type_, "");
    assert_eq!(u.fields["voicePrompt"], json!("no type here"));
}

#[test]
fn incoming_error_cases() {
    let invalid = |text: &str, ty: &str| match IncomingFrame::parse(text) {
        Err(FrameError::Invalid { frame_type, .. }) => assert_eq!(frame_type, ty, "{text}"),
        other => panic!("{text}: {other:?}"),
    };
    invalid(r#"{"type":"prompt"}"#, "prompt");
    invalid(r#"{"type":"prompt","voicePrompt":7}"#, "prompt");
    invalid(
        r#"{"type":"prompt","voicePrompt":"x","last":"yes"}"#,
        "prompt",
    );
    invalid(r#"{"type":"prompt","voicePrompt":"x","lang":5}"#, "prompt");
    invalid(r#"{"type":"dtmf"}"#, "dtmf");
    invalid(r#"{"type":"dtmf","digit":1}"#, "dtmf");
    invalid(r#"{"type":"setup","customParameters":{"a":1}}"#, "setup");
    invalid(r#"{"type":"setup","customParameters":["a"]}"#, "setup");
    invalid(r#"{"type":"setup","callSid":5}"#, "setup");
    invalid(
        r#"{"type":"interrupt","durationUntilInterruptMs":"460"}"#,
        "interrupt",
    );
    invalid(r#"{"type":"error","description":{}}"#, "error");
    assert!(matches!(
        IncomingFrame::parse("not json"),
        Err(FrameError::Json(_))
    ));
    assert!(matches!(IncomingFrame::parse(""), Err(FrameError::Json(_))));
    assert!(matches!(
        IncomingFrame::parse("[]"),
        Err(FrameError::NotAnObject)
    ));
    assert!(matches!(
        IncomingFrame::parse("\"prompt\""),
        Err(FrameError::NotAnObject)
    ));
    assert!(matches!(
        IncomingFrame::parse(r#"{"type":3}"#),
        Err(FrameError::TypeNotString)
    ));
    assert!(matches!(
        IncomingFrame::parse(r#"{"type":null}"#),
        Err(FrameError::TypeNotString)
    ));
    // the error text is readable
    let e = IncomingFrame::parse(r#"{"type":"prompt"}"#)
        .unwrap_err()
        .to_string();
    assert!(e.contains("prompt") && e.contains("voicePrompt"), "{e}");
}

fn out(name: &str, frame: impl Into<OutgoingFrame>) {
    assert_eq!(frame.into().to_json(), read("outgoing", name), "{name}");
}

#[test]
fn outgoing_frames_match_the_documented_json() {
    out("text_minimal", TextFrame::new("Hello"));
    out(
        "text_full",
        TextFrame::new("Hello there.")
            .last(true)
            .lang("en-US")
            .interruptible(false)
            .preemptible(true),
    );
    out("text_empty_last", TextFrame::new("").last(true));
    out("play", PlayFrame::new("https://example.com/audio.mp3"));
    out(
        "play_full",
        PlayFrame::new("https://example.com/audio.mp3")
            .loop_(3)
            .interruptible(true)
            .preemptible(false),
    );
    out(
        "send_digits",
        SendDigitsFrame::new("9www4085551212").unwrap(),
    );
    out(
        "language_both",
        LanguageFrame::new(Some("sv-SE"), Some("en-US")).unwrap(),
    );
    out(
        "language_tts",
        LanguageFrame::new(Some("fr-FR"), None).unwrap(),
    );
    out("end", EndFrame::new());
    out(
        "end_handoff",
        EndFrame::with_handoff(
            &json!({"reasonCode": "live-agent-handoff", "reason": "Caller asked for an agent"}),
        )
        .unwrap(),
    );
    let custom: Value = serde_json::from_str(&read("outgoing", "custom_config")).unwrap();
    out(
        "custom_config",
        OutgoingFrame::Custom(custom.as_object().unwrap().clone()),
    );
}

#[test]
fn outgoing_frames_deserialise_back() {
    let t: TextFrame = serde_json::from_str(&read("outgoing", "text_full")).unwrap();
    assert_eq!(
        t,
        TextFrame::new("Hello there.")
            .last(true)
            .lang("en-US")
            .interruptible(false)
            .preemptible(true)
    );
    let p: PlayFrame = serde_json::from_str(&read("outgoing", "play_full")).unwrap();
    assert_eq!(p.loop_, Some(3));
    let e: EndFrame = serde_json::from_str(&read("outgoing", "end_handoff")).unwrap();
    let data: Value = serde_json::from_str(e.handoff_data.as_deref().unwrap()).unwrap();
    assert_eq!(data["reasonCode"], "live-agent-handoff");
}

#[test]
fn send_digits_validation() {
    for ok in ["1", "9www4085551212", "*#0w", "w"] {
        assert!(SendDigitsFrame::new(ok).is_ok(), "{ok}");
    }
    for bad in ["", "abc", "12 3", "1\n", "１２", "12W", "+1555"] {
        assert!(
            matches!(SendDigitsFrame::new(bad), Err(FrameError::InvalidDigits(d)) if d == bad),
            "{bad:?}"
        );
    }
}

#[test]
fn language_needs_one_language() {
    assert!(matches!(
        LanguageFrame::new(None, None),
        Err(FrameError::NoLanguage)
    ));
    assert!(LanguageFrame::new(None, Some("en-US")).is_ok());
}

#[test]
fn end_handoff_is_a_json_string() {
    let f = EndFrame::with_handoff(&vec![1, 2]).unwrap();
    assert_eq!(f.handoff_data.as_deref(), Some("[1,2]"));
    let v: Value = serde_json::from_str(&OutgoingFrame::from(f).to_json()).unwrap();
    assert!(v["handoffData"].is_string());
}

#[test]
fn custom_passes_through_untouched() {
    let m = json!({"type": "hints", "hints": "Twilio,SIP", "n": 1.5})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        OutgoingFrame::Custom(m).to_json(),
        r#"{"type":"hints","hints":"Twilio,SIP","n":1.5}"#
    );
}
