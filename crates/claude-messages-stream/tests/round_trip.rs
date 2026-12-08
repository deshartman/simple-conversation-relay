//! Section 7.3 tests: the assembled content survives into the next request.
//! (The mock-server comparison of the request body belongs to phase 3, once
//! the request builder exists; here the history is serialised directly.)

mod common;

use common::{expected, run};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

const FIXTURES: &[&str] = &[
    "text_basic",
    "text_multi_blocks",
    "citations",
    "tool_use_interleaved",
    "server_tool_use",
    "thinking",
    "signature_replace",
    "redacted_thinking",
    "unknown_block",
    "usage_rules",
];

fn body(history: &[Value]) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"model":"claude-fake-model","max_tokens":100,"messages":history,"stream":true}),
    )
    .unwrap()
}

#[test]
fn assistant_param_is_byte_stable_through_a_json_round_trip() {
    for name in FIXTURES {
        let msg = run(name).finish().unwrap();
        let history = vec![
            json!({"role": "user", "content": "hi"}),
            msg.to_assistant_param(),
            json!({"role": "user", "content": "again"}),
        ];
        let first = body(&history);
        // before/after a serde_json round trip of the history
        let reparsed: Vec<Value> =
            serde_json::from_slice(&serde_json::to_vec(&history).unwrap()).unwrap();
        assert_eq!(first, body(&reparsed), "{name}");
        // the content bytes inside the body are exactly serde_json's output for the content
        let content_bytes = serde_json::to_vec(&msg.content).unwrap();
        assert!(
            first
                .windows(content_bytes.len())
                .any(|w| w == content_bytes.as_slice()),
            "{name}: content bytes appear verbatim in the request body"
        );
        // and match the expected fixture content
        assert_eq!(
            Value::Array(msg.content.clone()),
            expected(name)["content"],
            "{name}"
        );
    }
}

#[test]
fn opaque_fields_survive_untouched() {
    let sig = run("thinking").finish().unwrap().to_assistant_param();
    assert_eq!(sig["content"][0]["signature"], "EqQBCkYI-FAKE-SIG==");
    assert_eq!(
        sig["content"][0]["thinking"], "Let me think \u{2028} carefully.",
        "no unicode normalisation"
    );
    let red = run("redacted_thinking")
        .finish()
        .unwrap()
        .to_assistant_param();
    assert_eq!(
        red["content"][0],
        json!({"type":"redacted_thinking","data":"EmwKAhgB-FAKE-REDACTED=="})
    );
    let unk = run("unknown_block").finish().unwrap().to_assistant_param();
    assert_eq!(
        unk["content"][0],
        json!({"type":"future_block","x":1,"nested":{"k":[1,2,3]}})
    );
    let tool = run("tool_use_interleaved")
        .finish()
        .unwrap()
        .to_assistant_param();
    assert_eq!(
        tool["content"][1]["input"],
        json!({"location":"Sydney, AU","units":"metric","days":3.5})
    );
    assert_eq!(tool["role"], "assistant");
}

#[test]
fn key_order_is_preserved_in_serialised_content() {
    let msg = run("tool_use_interleaved").finish().unwrap();
    let s = serde_json::to_string(&msg.content[1]).unwrap();
    assert_eq!(
        s,
        r#"{"type":"tool_use","id":"toolu_01FAKEA","name":"get_weather","input":{"location":"Sydney, AU","units":"metric","days":3.5}}"#
    );
}

#[test]
fn history_with_many_tool_results_and_unknown_blocks_serialises_verbatim() {
    let history = vec![
        json!({"role":"user","content":"go"}),
        json!({"role":"assistant","content":[
            {"type":"tool_use","id":"toolu_01FAKEA","name":"a","input":{}},
            {"type":"tool_use","id":"toolu_01FAKEB","name":"b","input":{"z":1,"a":2}},
            {"type":"future_block","x":[1,{"y":null}]}]}),
        json!({"role":"user","content":[
            {"type":"tool_result","tool_use_id":"toolu_01FAKEA","content":"one"},
            {"type":"tool_result","tool_use_id":"toolu_01FAKEB","content":"two"},
            {"type":"future_user_block","k":"v"}]}),
    ];
    let a = serde_json::to_vec(&history).unwrap();
    let b = serde_json::to_vec(&serde_json::from_slice::<Vec<Value>>(&a).unwrap()).unwrap();
    assert_eq!(a, b);
    let text = String::from_utf8(a).unwrap();
    assert!(
        text.contains(r#""input":{"z":1,"a":2}"#),
        "key order kept (preserve_order)"
    );
    assert!(text.contains(r#"{"type":"future_block","x":[1,{"y":null}]}"#));
}
