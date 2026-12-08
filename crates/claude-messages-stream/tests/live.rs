//! Live round trip against the real API. `#[ignore]`d; runs only when
//! `CLAUDE_MESSAGES_STREAM_LIVE=1` and `ANTHROPIC_API_KEY` are set:
//!
//! `CLAUDE_MESSAGES_STREAM_LIVE=1 ANTHROPIC_API_KEY=... cargo test --test live -- --ignored`
//!
//! Each case streams a reply, appends the assembled assistant message to the
//! history verbatim, and sends a second request to prove the API accepts the
//! round-tripped content (plan question Q6).

use claude_messages_stream::{Client, Message, MessagesRequest, Tool};
use serde_json::{Value, json};

fn live_client() -> Option<(Client, String)> {
    if std::env::var("CLAUDE_MESSAGES_STREAM_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: CLAUDE_MESSAGES_STREAM_LIVE is not 1");
        return None;
    }
    let key = std::env::var("ANTHROPIC_API_KEY").ok()?;
    let model = std::env::var("CLAUDE_MESSAGES_STREAM_LIVE_MODEL")
        .unwrap_or_else(|_| "claude-sonnet-4-5".into());
    Some((Client::new(key).unwrap(), model))
}

async fn run(client: &Client, req: &MessagesRequest) -> Message {
    client
        .stream(req)
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap()
}

async fn round_trip(client: &Client, req: MessagesRequest, follow_up: Value) -> Message {
    let first = run(client, &req).await;
    assert!(!first.content.is_empty());
    let mut history = req.messages.clone();
    history.push(first.to_assistant_param());
    history.push(follow_up);
    let mut second = req.clone();
    second.messages = history;
    let reply = run(client, &second).await;
    assert!(!reply.content.is_empty());
    first
}

#[tokio::test]
#[ignore = "live: needs CLAUDE_MESSAGES_STREAM_LIVE=1 and ANTHROPIC_API_KEY"]
async fn text_round_trip() {
    let Some((client, model)) = live_client() else {
        return;
    };
    let req = MessagesRequest::new(
        model,
        128,
        vec![json!({"role":"user","content":"Reply with one short sentence."})],
    );
    round_trip(
        &client,
        req,
        json!({"role":"user","content":"And one more."}),
    )
    .await;
}

#[tokio::test]
#[ignore = "live: needs CLAUDE_MESSAGES_STREAM_LIVE=1 and ANTHROPIC_API_KEY"]
async fn tool_use_round_trip() {
    let Some((client, model)) = live_client() else {
        return;
    };
    let req = MessagesRequest::new(
        model,
        256,
        vec![json!({"role":"user","content":"What is the weather in Paris? Use the tool."})],
    )
    .tools(vec![Tool {
        name: "get_weather".into(),
        description: "Get the weather for a city".into(),
        input_schema: json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}),
        strict: None,
    }]);
    let first = run(&client, &req).await;
    let tool_use = first
        .content
        .iter()
        .find(|b| b["type"] == "tool_use")
        .expect("the model should call the tool");
    let mut second = req.clone();
    second.messages.push(first.to_assistant_param());
    second.messages.push(json!({"role":"user","content":[
        {"type":"tool_result","tool_use_id":tool_use["id"],"content":"18C and sunny"}
    ]}));
    assert!(!run(&client, &second).await.content.is_empty());
}

#[tokio::test]
#[ignore = "live: needs CLAUDE_MESSAGES_STREAM_LIVE=1 and ANTHROPIC_API_KEY"]
async fn thinking_round_trip() {
    let Some((client, model)) = live_client() else {
        return;
    };
    let req = MessagesRequest::new(
        model,
        2048,
        vec![json!({"role":"user","content":"What is 17 * 23? Think it through."})],
    )
    .extra("thinking", json!({"type":"enabled","budget_tokens":1024}));
    let first = round_trip(
        &client,
        req,
        json!({"role":"user","content":"Now 18 * 23."}),
    )
    .await;
    assert!(first.content.iter().any(|b| b["type"] == "thinking"));
}
