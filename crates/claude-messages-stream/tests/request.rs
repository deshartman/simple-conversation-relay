//! Section 7.6: request building (no network).

use claude_messages_stream::{Client, Error, MessagesRequest, OutputConfig, Tool, ToolChoice};
use pretty_assertions::assert_eq;
use serde_json::json;

fn client() -> Client {
    Client::new("sk-ant-fake").unwrap()
}

fn typical() -> MessagesRequest {
    MessagesRequest::new(
        "claude-fake-model",
        64,
        vec![json!({"role": "user", "content": "hi"})],
    )
    .system_text("Be brief.")
    .tools(vec![Tool {
        name: "get_weather".into(),
        description: "Weather".into(),
        input_schema: json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}),
        strict: Some(true),
    }])
    .tool_choice(ToolChoice::None)
    .output_config(OutputConfig::effort(OutputConfig::LOW))
    .extra("metadata", json!({"user_id": "u1"}))
}

#[test]
fn golden_body() {
    let body = client().build_request_body(&typical()).unwrap();
    let expected = r#"{"model":"claude-fake-model","max_tokens":64,"messages":[{"role":"user","content":"hi"}],"system":[{"type":"text","text":"Be brief.","cache_control":{"type":"ephemeral"}}],"tools":[{"name":"get_weather","description":"Weather","input_schema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"strict":true}],"tool_choice":{"type":"none"},"output_config":{"effort":"low"},"stream":true,"metadata":{"user_id":"u1"}}"#;
    assert_eq!(std::str::from_utf8(&body).unwrap(), expected);
}

#[test]
fn minimal_body_omits_optional_fields() {
    let req = MessagesRequest::new("m", 1, vec![]);
    let body = client().build_request_body(&req).unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        r#"{"model":"m","max_tokens":1,"messages":[],"stream":true}"#
    );
}

#[test]
fn tool_strict_is_omitted_when_none_and_tool_choices_serialise() {
    let tool = Tool {
        name: "t".into(),
        description: "d".into(),
        input_schema: json!({}),
        strict: None,
    };
    let req = MessagesRequest::new("m", 1, vec![])
        .tools(vec![tool])
        .tool_choice(ToolChoice::Tool { name: "t".into() });
    let v = req.to_body_value().unwrap();
    assert_eq!(v["tools"][0].get("strict"), None);
    assert_eq!(v["tool_choice"], json!({"type":"tool","name":"t"}));
    for (choice, expect) in [
        (ToolChoice::Auto, json!({"type":"auto"})),
        (ToolChoice::Any, json!({"type":"any"})),
        (ToolChoice::None, json!({"type":"none"})),
    ] {
        let v = MessagesRequest::new("m", 1, vec![])
            .tool_choice(choice)
            .to_body_value()
            .unwrap();
        assert_eq!(v["tool_choice"], expect);
    }
}

#[test]
fn extra_overrides_typed_fields_and_stream_stays_true() {
    let v = MessagesRequest::new("m", 1, vec![])
        .extra("max_tokens", json!(99))
        .extra("stream", json!(true))
        .to_body_value()
        .unwrap();
    assert_eq!(v["max_tokens"], 99);
    assert_eq!(v["stream"], true);
    let err = MessagesRequest::new("m", 1, vec![])
        .extra("stream", json!(false))
        .to_body_value()
        .unwrap_err();
    assert!(matches!(err, Error::Config(_)), "{err:?}");
}

#[test]
fn messages_are_sent_verbatim() {
    let history = vec![
        json!({"role":"user","content":"x"}),
        json!({"role":"assistant","content":[{"type":"future_block","z":1,"a":[1,2]}]}),
    ];
    let v = MessagesRequest::new("m", 1, history.clone())
        .to_body_value()
        .unwrap();
    assert_eq!(v["messages"], json!(history));
}

#[test]
fn default_headers() {
    let h = client().build_headers(&typical());
    assert_eq!(h["x-api-key"], "sk-ant-fake");
    assert!(h["x-api-key"].is_sensitive());
    assert_eq!(h["anthropic-version"], "2026-10-21");
    assert_eq!(h["content-type"], "application/json");
    assert_eq!(h["accept"], "application/json");
    assert_eq!(
        h["user-agent"],
        format!("claude-messages-stream/{}", env!("CARGO_PKG_VERSION")).as_str()
    );
    assert!(h.keys().all(|k| !k.as_str().starts_with("x-stainless")));
    assert!(h.get("anthropic-dangerous-direct-browser-access").is_none());
    assert_eq!(h.len(), 5);
}

#[test]
fn header_overrides_and_extras() {
    let c = Client::builder()
        .api_key("k")
        .anthropic_version("2030-01-01")
        .user_agent("ua/1")
        .default_header("anthropic-beta", "b1")
        .build()
        .unwrap();
    let h = c.build_headers(&typical());
    assert_eq!(h["anthropic-version"], "2030-01-01");
    assert_eq!(h["user-agent"], "ua/1");
    assert_eq!(h["anthropic-beta"], "b1");
}

#[test]
fn builder_validates() {
    assert!(matches!(
        Client::builder().build().unwrap_err(),
        Error::Config(_)
    ));
    assert!(matches!(
        Client::builder()
            .api_key("k")
            .default_header("bad name", "v")
            .build()
            .unwrap_err(),
        Error::Config(_)
    ));
}
