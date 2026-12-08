//! The form encoder against twilio-node 6.4.0's `qs` output and the exact request bodies.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::rest::{CreateCall, CreateMessage, Endpoint, Form, HttpMethod};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/form")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn qs_cases() {
    let doc = fixture("qs.json");
    let cases = doc["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut form = Form::new();
        for pair in case["input_pairs"].as_array().unwrap() {
            let key = pair[0].as_str().unwrap();
            let value = &pair[1];
            // `undefined` in node is skipped; a JSON null is `Key=` like qs.
            if value.get("$undefined").is_some() {
                continue;
            }
            form.push(key, value);
        }
        assert_eq!(
            form.encode(),
            case["expected"].as_str().unwrap(),
            "case {name}"
        );
    }
}

/// Build the typed request for a recorded `params` object.
fn build(resource: &str, p: &Value) -> Form {
    let s = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_owned);
    match resource {
        "calls.create" => {
            let mut c = CreateCall::new(s("to").unwrap(), s("from").unwrap());
            if let Some(v) = s("twiml") {
                c = c.twiml(v);
            }
            if let Some(v) = s("url") {
                c = c.url(v);
            }
            if let Some(v) = p.get("record").and_then(Value::as_bool) {
                c = c.record(v);
            }
            if let Some(v) = s("statusCallback") {
                c = c.status_callback(v);
            }
            if let Some(v) = s("statusCallbackMethod") {
                assert_eq!(v, "POST");
                c = c.status_callback_method(HttpMethod::Post);
            }
            if let Some(v) = p.get("statusCallbackEvent").and_then(Value::as_array) {
                c = c.status_callback_event(v.iter().map(|e| e.as_str().unwrap()));
            }
            c.form()
        }
        "messages.create" => {
            CreateMessage::new(s("to").unwrap(), s("from").unwrap(), s("body").unwrap()).form()
        }
        other => panic!("unknown resource {other}"),
    }
}

#[test]
fn recorded_request_bodies_are_byte_equal_to_node() {
    let doc = fixture("requests.json");
    let reqs = doc["requests"].as_array().unwrap();
    assert!(reqs.len() >= 13);
    for r in reqs {
        let name = r["name"].as_str().unwrap();
        let form = build(r["resource"].as_str().unwrap(), &r["params"]);
        assert_eq!(
            form.encode(),
            r["request"]["data"].as_str().unwrap(),
            "request {name}"
        );
    }
}

#[test]
fn extra_fields_append_in_call_order_and_lists_repeat() {
    let body = CreateCall::new("+1", "+2")
        .url("https://h/v")
        .extra("Timeout", 20u32)
        .extra("MachineDetection", "Enable")
        .extra("Tag", vec!["a", "b"])
        .form()
        .encode();
    assert_eq!(
        body,
        "To=%2B1&From=%2B2&Url=https%3A%2F%2Fh%2Fv&Timeout=20&MachineDetection=Enable&Tag=a&Tag=b"
    );
}

/// serde_urlencoded joins nothing and writes `+` for space; this guards against swapping it in.
#[test]
fn space_is_percent20_and_lists_are_not_comma_joined() {
    let body = Form::new().with("a", "b c").with("e", ["x", "y"]).encode();
    assert_eq!(body, "a=b%20c&e=x&e=y");
    assert!(!body.contains('+') && !body.contains("%2C"));
}
