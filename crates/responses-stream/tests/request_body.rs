use responses_stream::{Error, Request, Tool, ToolChoice};
use serde_json::{Value, json};

fn body(r: &Request) -> String {
    String::from_utf8(r.build_body().unwrap().to_vec()).unwrap()
}

#[test]
fn minimal_request_snapshot() {
    let r = Request::new("gpt-fake").input(vec![json!({"role": "user", "content": "hi"})]);
    assert_eq!(
        body(&r),
        r#"{"model":"gpt-fake","input":[{"role":"user","content":"hi"}],"stream":true}"#
    );
}

#[test]
fn full_request_snapshot_fixed_field_order() {
    let tool = Tool::function(
        "get_weather",
        "Get weather",
        json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}),
        true,
    );
    let r = Request::new("gpt-fake")
        .extra("temperature", json!(0.5))
        .reasoning_effort("low")
        .tool_choice(ToolChoice::Required)
        .tool(tool)
        .input(vec![json!({"role": "user", "content": "hi"})])
        .instructions("Be brief.")
        .extra("max_output_tokens", json!(200));
    assert_eq!(
        body(&r),
        concat!(
            r#"{"model":"gpt-fake","instructions":"Be brief.","input":[{"role":"user","content":"hi"}],"#,
            r#""tools":[{"type":"function","name":"get_weather","description":"Get weather","#,
            r#""parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"strict":true}],"#,
            r#""tool_choice":"required","reasoning":{"effort":"low"},"stream":true,"#,
            r#""temperature":0.5,"max_output_tokens":200}"#
        )
    );
}

#[test]
fn strict_false_and_flat_tool_shape() {
    let t = Tool::function("f", "d", json!({}), false);
    let v = t.as_value();
    assert_eq!(v["strict"], Value::Bool(false));
    assert_eq!(v["type"], "function");
    assert!(
        v.get("function").is_none(),
        "flat Responses shape, not nested"
    );
}

#[test]
fn tool_choice_variants() {
    let cases = [
        (ToolChoice::None, r#""tool_choice":"none""#),
        (ToolChoice::Auto, r#""tool_choice":"auto""#),
        (
            ToolChoice::Function("f".into()),
            r#""tool_choice":{"type":"function","name":"f"}"#,
        ),
        (
            ToolChoice::Raw(json!({"type": "allowed_tools"})),
            r#""tool_choice":{"type":"allowed_tools"}"#,
        ),
    ];
    for (c, expected) in cases {
        let b = body(&Request::new("m").tool_choice(c));
        assert!(b.contains(expected), "{b}");
    }
}

#[test]
fn unset_tool_choice_and_empty_tools_are_omitted() {
    let b = body(&Request::new("m").tools(vec![]));
    assert!(!b.contains("tool_choice") && !b.contains("tools"), "{b}");
}

#[test]
fn extra_collisions_are_rejected() {
    let cases: Vec<Request> = vec![
        Request::new("m").extra("model", json!("x")),
        Request::new("m").extra("stream", json!(false)),
        Request::new("m").extra("input", json!([])),
        Request::new("m")
            .instructions("i")
            .extra("instructions", json!("x")),
        Request::new("m")
            .tool(Tool::raw(json!({"type": "x"})))
            .extra("tools", json!([])),
        Request::new("m")
            .tool_choice(ToolChoice::Auto)
            .extra("tool_choice", json!("none")),
        Request::new("m")
            .reasoning_effort("low")
            .extra("reasoning", json!({})),
    ];
    for r in cases {
        assert!(matches!(r.build_body(), Err(Error::Config(_))), "{r:?}");
    }
}

#[test]
fn extra_may_use_unset_typed_names() {
    let b = body(&Request::new("m").extra("reasoning", json!({"summary": "auto"})));
    assert!(b.contains(r#""reasoning":{"summary":"auto"}"#), "{b}");
}

#[test]
fn stream_is_always_true() {
    assert!(body(&Request::new("m")).contains(r#""stream":true"#));
}

#[test]
fn input_key_order_is_preserved() {
    let text = r#"{"z":1,"a":2,"m":{"y":1,"b":[3,2,1]},"type":"message"}"#;
    let item: Value = serde_json::from_str(text).unwrap();
    let b = body(&Request::new("m").input(vec![item]));
    assert!(b.contains(&format!(r#""input":[{text}]"#)), "{b}");
}

#[test]
fn raw_body_is_sent_verbatim() {
    let raw = b"{ \"model\" : \"x\",\n \"stream\":true }".to_vec();
    let r = Request::new("ignored")
        .instructions("ignored")
        .raw_body(raw.clone());
    assert_eq!(r.build_body().unwrap().as_ref(), raw.as_slice());
}
