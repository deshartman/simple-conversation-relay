//! `LlmProvider` over `claude-messages-stream` (Anthropic Messages). It serialises the request, streams, and normalises
//! events; it never decides when to speak or what to record.
use crate::config::ServerConfig;
use crate::service::provider::{LlmError, LlmProvider, ToolChoice, TurnEvent, TurnRequest, TurnStream};
use async_trait::async_trait;
use claude_messages_stream::client::AuthScheme;
use claude_messages_stream::request::{OutputConfig, SystemBlock, Tool, ToolChoice as WireToolChoice};
use claude_messages_stream::{Client, Delta, Error, MessagesRequest, RetryConfig, StreamEvent};
use futures_util::StreamExt;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The `anthropic-version` the crate sends by default; the Phase 0 recordings assert `main` sends the same value.
pub const ANTHROPIC_VERSION: &str = claude_messages_stream::client::DEFAULT_ANTHROPIC_VERSION;

/// What `new Anthropic({ maxRetries: 1, timeout: 30_000 })` does (plan 3.8), plus the two v5 deviations (plan section 9,
/// items 10 and 11): one retry, 30 s to the response headers, `Authorization: Bearer` instead of `x-api-key`.
const MAX_RETRIES: u32 = 1;
const RESPONSE_HEADERS_TIMEOUT: Duration = Duration::from_secs(30);
/// Node: none, so a stalled stream hangs the turn (parity was a year, which the crate treats as off); 20 s, surfaced on
/// the handler error path.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Node: the SDK honours `retry-after` up to 2^31-1 ms (hours); 2 s, a longer server delay is ignored for the backoff.
pub const MAX_SERVER_DELAY: Duration = Duration::from_secs(2);

pub struct AnthropicProvider {
    client: Client,
    model: String,
    max_tokens: u32,
    /// The request path the SDK names in its error text: the base URL's own path, then `/v1/messages` (no de-dup).
    path: Arc<str>,
}

impl AnthropicProvider {
    /// Like `new Anthropic({ apiKey, baseURL, maxRetries: 1, timeout: 30_000 })`. The key, model and base URL come from the
    /// config (process env over env file); the crate reads no environment of its own.
    pub fn new(config: &ServerConfig) -> Result<Self, String> {
        // Node's `fetch` ignores proxy variables; so does this.
        let http = reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
        let client = Client::builder()
            .base_url(config.anthropic_base_url.clone())
            .api_key(config.anthropic_api_key.clone().unwrap_or_default())
            .auth_scheme(AuthScheme::Bearer)
            .http_client(http)
            .retry(RetryConfig::default().max_retries(MAX_RETRIES).max_server_delay(MAX_SERVER_DELAY))
            .response_headers_timeout(RESPONSE_HEADERS_TIMEOUT)
            .idle_timeout(IDLE_TIMEOUT)
            .lenient_tool_input(true)
            .retry_after_success_headers(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            model: config.anthropic_model.clone(),
            max_tokens: u32::try_from(config.anthropic_max_tokens).unwrap_or(u32::MAX),
            path: request_path(&config.anthropic_base_url).into(),
        })
    }

    /// A provider over a prepared client (tests that point at a fake).
    pub fn with_client(client: Client, model: impl Into<String>, max_tokens: u32) -> Self {
        Self { client, model: model.into(), max_tokens, path: "/v1/messages".into() }
    }
}

fn request_path(base_url: &str) -> String {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let path = rest.find('/').map_or("", |i| &rest[i..]);
    format!("{}/v1/messages", path.trim_end_matches('/'))
}

fn wire_request(model: &str, max_tokens: u32, req: TurnRequest) -> MessagesRequest {
    let blocks: Vec<SystemBlock> = match &req.instructions {
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| SystemBlock {
                text: b["text"].as_str().unwrap_or_default().to_string(),
                cache_control: b.get("cache_control").cloned(),
            })
            .collect(),
        other => vec![SystemBlock { text: other.as_str().unwrap_or_default().to_string(), cache_control: None }],
    };
    let tools: Vec<Tool> = req
        .tools
        .iter()
        .map(|t| Tool {
            name: t["name"].as_str().unwrap_or_default().to_string(),
            description: t["description"].as_str().unwrap_or_default().to_string(),
            input_schema: t["input_schema"].clone(),
            strict: t.get("strict").and_then(Value::as_bool),
        })
        .collect();
    let no_tool_calls = req.tool_choice == ToolChoice::None && !tools.is_empty();
    let mut request = MessagesRequest::new(model, max_tokens, req.history).system(blocks);
    if !tools.is_empty() {
        request = request.tools(tools);
    }
    if no_tool_calls {
        request = request.tool_choice(WireToolChoice::None);
    }
    if let Some(effort) = req.effort {
        request = request.output_config(OutputConfig::effort(effort));
    }
    request
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    async fn start_turn(&self, req: TurnRequest, cancel: CancellationToken) -> Result<TurnStream, LlmError> {
        let request = wire_request(&self.model, self.max_tokens, req);
        // `stream()` returns once the first body byte is in (it retries before that), so a barge-in during connect must
        // cancel this await, not wait for it.
        let stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(LlmError::Cancelled),
            s = self.client.stream(&request) => s.map_err(|e| LlmError::Provider(sdk_message(&e, &self.path)))?,
        };
        let path = self.path.clone();
        Ok(Box::pin(futures_util::stream::unfold(Some(stream), move |state| {
            let path = path.clone();
            async move {
                let mut stream = state?;
                loop {
                    match stream.next().await {
                        Some(Ok(StreamEvent::ContentBlockDelta { delta: Delta::Text(text), .. })) => {
                            return Some((Ok(TurnEvent::TextDelta(text)), Some(stream)));
                        }
                        Some(Ok(StreamEvent::Error { error, .. })) => {
                            return Some((Err(LlmError::Provider(format!("{} (type: {})", error.message, error.r#type))), None));
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => return Some((Err(LlmError::Provider(sdk_message(&e, &path))), None)),
                        None => {
                            let item = match stream.final_message() {
                                Ok(m) => {
                                    let cache_read = m.usage.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                    tracing::info!(target: "AnthropicResponseService", "stop_reason={} cache_read={cache_read}", m.stop_reason.as_deref().unwrap_or("null"));
                                    Ok(TurnEvent::Completed { stop: m.stop_reason.clone(), raw_assistant: m.content.clone() })
                                }
                                Err(e) => Err(LlmError::Provider(sdk_message(&e, &path))),
                            };
                            return Some((item, None));
                        }
                    }
                }
            }
        })))
    }
}

/// The SDK's error text. Only the HTTP-error form is in a recording (`/conversation` reports it); the rest follow the
/// Stainless SDKs' wording.
fn sdk_message(e: &Error, path: &str) -> String {
    match e {
        Error::Http { status, body: Some(body), .. } => format!("{status} {} (path: {path}, type: {})", body.message, body.r#type),
        Error::Http { status, raw_body, .. } if !raw_body.is_empty() => format!("{status} {raw_body}"),
        Error::Http { status, .. } => format!("{status} status code (no body)"),
        Error::Timeout(claude_messages_stream::error::TimeoutKind::Headers) => "Request timed out.".into(),
        Error::Transport { .. } | Error::Timeout(_) => "Connection error.".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    //! Plan test 16 at the wire: the request the adapter sends (headers, body) and the thinking-block round trip, against a
    //! loopback fake that answers each request with a canned reply and records what it was sent.
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct Fake {
        base: String,
        seen: Arc<Mutex<Vec<(String, Value)>>>,
    }

    /// Serves `replies` (status, body) in order, one connection each, and records the request head and parsed body.
    async fn fake(replies: Vec<(u16, String)>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            for (status, body) in replies {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let mut buf = vec![];
                let (head, body_start) = loop {
                    let mut chunk = [0u8; 4096];
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..i]).to_string(), i + 4);
                    }
                };
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0);
                while buf.len() < body_start + length {
                    let mut chunk = [0u8; 4096];
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let parsed = serde_json::from_slice(&buf[body_start..]).unwrap_or(Value::Null);
                log.lock().unwrap().push((head, parsed));
                let kind = if status == 200 { "text/event-stream" } else { "application/json" };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        Fake { base, seen }
    }

    fn sse(frames: &[Value]) -> String {
        frames.iter().map(|f| format!("event: {}\ndata: {f}\n\n", f["type"].as_str().unwrap())).collect()
    }

    fn message_start() -> Value {
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [], "stop_reason": null, "usage": {"input_tokens": 1, "output_tokens": 0}}})
    }

    fn block_start(index: usize, block: Value) -> Value {
        json!({"type": "content_block_start", "index": index, "content_block": block})
    }

    fn block_delta(index: usize, delta: Value) -> Value {
        json!({"type": "content_block_delta", "index": index, "delta": delta})
    }

    fn stop(index: usize) -> Value {
        json!({"type": "content_block_stop", "index": index})
    }

    fn end(reason: &str) -> Vec<Value> {
        vec![
            json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 5, "cache_read_input_tokens": 7}}),
            json!({"type": "message_stop"}),
        ]
    }

    fn provider(base: &str) -> AnthropicProvider {
        let mut config = ServerConfig::for_testing();
        config.anthropic_base_url = base.to_string();
        config.anthropic_api_key = Some("sk-test".into());
        AnthropicProvider::new(&config).unwrap()
    }

    fn request(history: Vec<Value>) -> TurnRequest {
        TurnRequest {
            history,
            instructions: json!([{"type": "text", "text": "Base", "cache_control": {"type": "ephemeral"}}, {"type": "text", "text": "Notes"}]),
            tools: vec![json!({"name": "t", "description": "d", "input_schema": {"type": "object"}})],
            tool_choice: ToolChoice::Auto,
            effort: Some("low".into()),
        }
    }

    async fn collect(provider: &AnthropicProvider, req: TurnRequest) -> Vec<Result<TurnEvent, String>> {
        let stream = provider.start_turn(req, CancellationToken::new()).await.unwrap();
        stream.map(|r| r.map_err(|e| e.to_string())).collect().await
    }

    #[test]
    fn the_crate_default_matches_the_recorded_anthropic_version() {
        let recorded = include_str!("../../tests/fixtures/recordings/anthropic/anthropic_base_bare.json");
        assert!(recorded.contains(&format!("\"anthropic-version\": \"{ANTHROPIC_VERSION}\"")), "{ANTHROPIC_VERSION}");
    }

    #[test]
    fn names_the_request_path_as_the_base_url_path_then_v1_messages_without_de_duplication() {
        assert_eq!(request_path("https://api.anthropic.com"), "/v1/messages");
        assert_eq!(request_path("http://h:1/v1/"), "/v1/v1/messages");
        assert_eq!(request_path("http://h:1/prefix"), "/prefix/v1/messages");
    }

    #[tokio::test]
    async fn sends_bearer_auth_the_recorded_version_and_the_request_body_the_service_built() {
        let mut frames = vec![
            message_start(),
            block_start(0, json!({"type": "text", "text": ""})),
            block_delta(0, json!({"type": "text_delta", "text": "Hi"})),
            stop(0),
        ];
        frames.extend(end("end_turn"));
        let f = fake(vec![(200, sse(&frames))]).await;
        let events = collect(&provider(&f.base), request(vec![json!({"role": "user", "content": "hello"})])).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], Ok(TurnEvent::TextDelta("Hi".into())));
        assert_eq!(
            events[1],
            Ok(TurnEvent::Completed { stop: Some("end_turn".into()), raw_assistant: vec![json!({"type": "text", "text": "Hi"})] })
        );
        let (head, body) = f.seen.lock().unwrap()[0].clone();
        let head = head.to_ascii_lowercase();
        assert!(head.starts_with("post /v1/messages "), "{head}");
        assert!(head.contains("authorization: bearer sk-test") && !head.contains("x-api-key"));
        assert!(head.contains(&format!("anthropic-version: {ANTHROPIC_VERSION}")));
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["output_config"], json!({"effort": "low"}));
        assert_eq!(
            body["system"],
            json!([{"type": "text", "text": "Base", "cache_control": {"type": "ephemeral"}}, {"type": "text", "text": "Notes"}])
        );
        assert_eq!(body["tools"], json!([{"name": "t", "description": "d", "input_schema": {"type": "object"}}]));
        assert!(body.get("tool_choice").is_none());
    }

    #[tokio::test]
    async fn disables_tool_calls_for_a_farewell_only_when_tools_are_defined() {
        let mut frames = vec![message_start()];
        frames.extend(end("end_turn"));
        let f = fake(vec![(200, sse(&frames)), (200, sse(&frames))]).await;
        let p = provider(&f.base);
        let mut farewell = request(vec![json!({"role": "user", "content": "x"})]);
        farewell.tool_choice = ToolChoice::None;
        collect(&p, farewell.clone()).await;
        farewell.tools.clear();
        collect(&p, farewell).await;
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen[0].1["tool_choice"], json!({"type": "none"}));
        assert!(seen[1].1.get("tool_choice").is_none() && seen[1].1.get("tools").is_none());
    }

    #[tokio::test]
    async fn a_thinking_block_round_trips_verbatim_into_the_next_request() {
        let mut frames = vec![
            message_start(),
            block_start(0, json!({"type": "thinking", "thinking": ""})),
            block_delta(0, json!({"type": "thinking_delta", "thinking": "Let me think."})),
            block_delta(0, json!({"type": "signature_delta", "signature": "sig-abc=="})),
            stop(0),
            block_start(1, json!({"type": "tool_use", "id": "tu_1", "name": "t", "input": {}})),
            block_delta(1, json!({"type": "input_json_delta", "partial_json": "{\"a\":"})),
            block_delta(1, json!({"type": "input_json_delta", "partial_json": "1}"})),
            stop(1),
        ];
        frames.extend(end("tool_use"));
        let mut second = vec![message_start()];
        second.extend(end("end_turn"));
        let f = fake(vec![(200, sse(&frames)), (200, sse(&second))]).await;
        let p = provider(&f.base);
        let events = collect(&p, request(vec![json!({"role": "user", "content": "go"})])).await;
        let Some(Ok(TurnEvent::Completed { stop, raw_assistant })) = events.last().cloned() else { panic!("{events:?}") };
        assert_eq!(stop.as_deref(), Some("tool_use"));
        assert_eq!(raw_assistant[0], json!({"type": "thinking", "thinking": "Let me think.", "signature": "sig-abc=="}));
        assert_eq!(raw_assistant[1], json!({"type": "tool_use", "id": "tu_1", "name": "t", "input": {"a": 1}}));
        let history = vec![
            json!({"role": "user", "content": "go"}),
            json!({"role": "assistant", "content": raw_assistant.clone()}),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu_1", "content": "{}"}]}),
        ];
        collect(&p, request(history)).await;
        let sent = f.seen.lock().unwrap()[1].1["messages"][1]["content"].clone();
        assert_eq!(sent, Value::Array(raw_assistant));
    }

    #[tokio::test]
    async fn a_stream_without_message_stop_is_an_error_and_an_error_status_reads_as_the_sdk_does() {
        let cut = sse(&[
            message_start(),
            block_start(0, json!({"type": "text", "text": ""})),
            block_delta(0, json!({"type": "text_delta", "text": "Cut"})),
        ]);
        let f = fake(vec![(200, cut)]).await;
        let events = collect(&provider(&f.base), request(vec![])).await;
        assert_eq!(events[0], Ok(TurnEvent::TextDelta("Cut".into())));
        assert!(events[1].is_err() && events.len() == 2);
        let body = json!({"type": "error", "error": {"type": "invalid_request_error", "message": "bad"}}).to_string();
        let f = fake(vec![(400, body)]).await;
        let err = provider(&f.base).start_turn(request(vec![]), CancellationToken::new()).await.err().unwrap();
        assert_eq!(err.to_string(), "400 bad (path: /v1/messages, type: invalid_request_error)");
    }

    #[tokio::test]
    async fn retries_a_server_error_once_and_no_more() {
        let err = json!({"type": "error", "error": {"type": "api_error", "message": "down"}}).to_string();
        let f = fake(vec![(500, err.clone()), (500, err.clone()), (500, err)]).await;
        let result = provider(&f.base).start_turn(request(vec![]), CancellationToken::new()).await;
        assert!(result.is_err());
        assert_eq!(f.seen.lock().unwrap().len(), 2, "one retry: two requests");
    }

    #[tokio::test]
    async fn cancelling_while_the_request_is_outstanding_returns_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            c.cancel();
        });
        let result = provider(&base).start_turn(request(vec![]), cancel).await;
        assert!(matches!(result, Err(LlmError::Cancelled)));
        drop(listener);
    }
}
