//! `LlmProvider` over `responses-stream` (OpenAI Responses). Phase 1 is the stub plus the offline SSE decoding the
//! U+2028 check runs through; the live provider comes in Phase 5.
use crate::config::ServerConfig;
use crate::service::provider::{LlmError, LlmProvider, ToolChoice, TurnEvent, TurnRequest, TurnStream};
use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use responses_stream::error::DecodeSource;
use responses_stream::{
    Client, Error, Event, EventKind, OutputItem, Request, RetryConfig, Tool, ToolChoice as WireToolChoice, replay::decode_sse_bytes,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The retry and timeout values, in one place (plan 3.8). `PARITY` is what the Node server does (the SDK's defaults:
/// `maxRetries` 2, a 10 minute wait for headers, no idle timeout, no server-delay cap, and none of the crate's own
/// `Cache-Control` header). `DEVIATION` is what v5 ships (plan section 9, items 10 and 11).
struct Policy {
    max_retries: u32,
    response_headers_timeout: Duration,
    /// `None`: a stream that goes quiet after its first byte is never timed out, as in Node.
    idle_timeout: Option<Duration>,
    /// A server-requested retry delay above this is ignored and the computed backoff used.
    max_server_delay: Duration,
    send_cache_control: bool,
    /// Node never retries once headers arrived (a drop, an empty body or an idle gap after a 2xx is returned as is).
    retry_after_success_headers: bool,
}

#[allow(dead_code)]
const PARITY: Policy = Policy {
    max_retries: 2,
    response_headers_timeout: Duration::from_secs(600),
    idle_timeout: None,
    max_server_delay: Duration::from_millis(i32::MAX as u64),
    send_cache_control: false,
    retry_after_success_headers: false,
};

const DEVIATION: Policy = Policy {
    // Node: 10 min (SDK default); a live caller will not wait, the crate default is 30 s.
    response_headers_timeout: Duration::from_secs(30),
    // Node: none, so a stalled stream hangs the turn; 20 s, surfaced on the handler error path.
    idle_timeout: Some(IDLE_TIMEOUT),
    // Node: no cap (a server `retry-after` of hours is honoured); 2 s, a longer one is ignored for the backoff.
    max_server_delay: MAX_SERVER_DELAY,
    ..PARITY
};

/// Longest quiet gap in a response body before the turn fails.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest server-requested retry delay that is honoured.
pub const MAX_SERVER_DELAY: Duration = Duration::from_secs(2);

const POLICY: Policy = DEVIATION;

pub struct OpenAiProvider {
    client: Client,
    model: String,
}

impl OpenAiProvider {
    /// Like `new OpenAI({ baseURL })`: the base URL is used as given and the key, organisation and project come from the
    /// config (process env over env file).
    pub fn new(config: &ServerConfig) -> Result<Self, String> {
        // Node's `fetch` ignores proxy variables; so does this.
        let http = reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?;
        let mut builder = Client::builder()
            .base_url(config.openai_base_url.clone())
            .api_key(config.openai_api_key.clone())
            .http_client(http)
            .retry(RetryConfig::default().max_retries(POLICY.max_retries).max_server_delay(POLICY.max_server_delay))
            .response_headers_timeout(POLICY.response_headers_timeout)
            .send_cache_control(POLICY.send_cache_control)
            .retry_after_success_headers(POLICY.retry_after_success_headers);
        builder = match POLICY.idle_timeout {
            Some(idle) => builder.idle_timeout(idle),
            None => builder.no_idle_timeout(),
        };
        if let Some(org) = config.openai_org_id.clone() {
            builder = builder.organization(org);
        }
        if let Some(project) = config.openai_project_id.clone() {
            builder = builder.project(project);
        }
        Ok(Self { client: builder.build().map_err(|e| e.to_string())?, model: config.openai_model.clone() })
    }

    /// A provider over a prepared client (tests that point at a fake).
    pub fn with_client(client: Client, model: impl Into<String>) -> Self {
        Self { client, model: model.into() }
    }
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    async fn start_turn(&self, req: TurnRequest, cancel: CancellationToken) -> Result<TurnStream, LlmError> {
        let mut request = Request::new(self.model.clone()).input(req.history);
        request = match req.instructions {
            Value::String(s) => request.instructions(s),
            other => request.instructions(other.to_string()),
        };
        if !req.tools.is_empty() {
            request = request.tools(req.tools.into_iter().map(Tool::raw).collect());
        }
        if req.tool_choice == ToolChoice::None {
            request = request.tool_choice(WireToolChoice::None);
        }
        if let Some(effort) = req.effort {
            request = request.reasoning_effort(effort);
        }
        // `stream()` returns once the first body byte is in (it retries before that), so a barge-in during connect must
        // cancel this await, not wait for it.
        let stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(LlmError::Cancelled),
            s = self.client.stream(request) => s.map_err(|e| LlmError::Provider(sdk_message(&e)))?,
        };
        Ok(map_events(stream))
    }
}

// ---- the SDK's error texts (they reach `/conversation` replies) ------------------------------------------------------

/// `JSON.stringify` of a JSON value, as the SDK prints it.
fn stringify(v: &Value) -> String {
    v.to_string()
}

/// openai-node's `APIError.makeMessage` for a status, the parsed `error` of the body and the body text.
fn api_message(status: Option<u16>, error: Option<&Value>, text: Option<&str>) -> String {
    let truthy = |v: &Value| crate::js::truthy(v);
    let message_field = error.and_then(|e| e.get("message")).filter(|m| truthy(m));
    let msg = match (message_field, error.filter(|e| truthy(e))) {
        (Some(Value::String(m)), _) => Some(m.clone()),
        (Some(other), _) => Some(stringify(other)),
        (None, Some(e)) => Some(stringify(e)),
        (None, None) => text.filter(|t| !t.is_empty()).map(str::to_string),
    };
    match (status, msg) {
        (Some(status), Some(msg)) => format!("{status} {msg}"),
        (Some(status), None) => format!("{status} status code (no body)"),
        (None, Some(msg)) => msg,
        (None, None) => "(no status code or body)".into(),
    }
}

fn sdk_message(e: &Error) -> String {
    match e {
        Error::Http { status, raw_body, .. } => {
            // The SDK reads the body's `error` member; a body that is not JSON is the message itself.
            match serde_json::from_str::<Value>(raw_body) {
                Ok(json) => api_message(Some(*status), json.get("error"), None),
                Err(_) => api_message(Some(*status), None, Some(raw_body)),
            }
        }
        Error::Timeout(responses_stream::TimeoutKind::Headers) => "Request timed out.".into(),
        Error::Transport { .. } | Error::Timeout(_) => "Connection error.".into(),
        other => other.to_string(),
    }
}

// ---- events -----------------------------------------------------------------------------------------------------------

/// The function call being assembled: Node keeps exactly one (`currentToolCall`), so a second `added` replaces it.
struct ToolAcc {
    item_id: Option<String>,
    call_id: String,
    name: String,
    args: String,
}

struct Mapper<S> {
    events: S,
    queue: VecDeque<Result<TurnEvent, LlmError>>,
    current: Option<ToolAcc>,
    finished: bool,
}

impl<S: Stream<Item = Result<Event, Error>> + Unpin> Mapper<S> {
    fn on_event(&mut self, event: Event) {
        match event.into_kind() {
            EventKind::OutputTextDelta { delta, .. } => {
                if !delta.is_empty() {
                    self.queue.push_back(Ok(TurnEvent::TextDelta(delta)));
                }
            }
            EventKind::OutputItemAdded { item: OutputItem::FunctionCall { id, call_id, name, arguments }, .. } => {
                // `call_id || id || 'unknown'`
                let call_id =
                    if call_id.is_empty() { id.clone().filter(|i| !i.is_empty()).unwrap_or_else(|| "unknown".into()) } else { call_id };
                self.queue.push_back(Ok(TurnEvent::ToolCallStarted { id: call_id.clone(), name: name.clone() }));
                self.current = Some(ToolAcc {
                    item_id: Some(id.filter(|i| !i.is_empty()).unwrap_or_else(|| "unknown".into())),
                    call_id,
                    name,
                    args: arguments,
                });
            }
            EventKind::FunctionCallArgumentsDelta { delta, .. } => {
                if let Some(call) = self.current.as_mut().filter(|_| !delta.is_empty()) {
                    call.args.push_str(&delta);
                    self.queue.push_back(Ok(TurnEvent::ToolArgsDelta { id: call.call_id.clone(), json: delta }));
                }
            }
            // Node ignores the `arguments` of the done event and uses what the deltas built.
            EventKind::FunctionCallArgumentsDone { .. } => {
                if let Some(call) = self.current.take() {
                    self.queue.push_back(Ok(TurnEvent::ToolCallDone {
                        id: call.call_id,
                        item_id: call.item_id,
                        name: call.name,
                        args: call.args,
                    }));
                }
            }
            EventKind::Completed { .. } => {
                self.queue.push_back(Ok(TurnEvent::Completed { stop: None, raw_assistant: vec![] }));
            }
            // `response.failed`, `error`, `response.incomplete`, unknown types: Node logs "Unhandled event" and goes on.
            other => tracing::debug!(target: "OpenAIResponseService", "Unhandled event: {other:?}"),
        }
    }

    fn on_error(&mut self, error: Error) {
        match error {
            // The stream is not poisoned by a frame with a missing field; the SDK would have passed the event on.
            // A frame that is not JSON ends the turn with an error (the SDK throws from its parser).
            Error::Decode { source: DecodeSource::Json(e), .. } => {
                self.finished = true;
                self.queue.push_back(Err(LlmError::Provider(e.to_string())));
            }
            Error::Decode { raw_frame, source } => {
                tracing::warn!(target: "OpenAIResponseService", "Skipping a frame that could not be decoded ({source}): {raw_frame}");
            }
            // The SDK throws on a frame whose `error` member is truthy; one without it is just an unhandled event.
            Error::Api { error, raw } => {
                let nested = serde_json::from_str::<Value>(&raw).ok().and_then(|v| v.get("error").cloned()).filter(crate::js::truthy);
                self.finished = true;
                match nested {
                    Some(e) => self.queue.push_back(Err(LlmError::Provider(api_message(None, Some(&e), None)))),
                    None => tracing::debug!(target: "OpenAIResponseService", "Unhandled event: error ({error})"),
                }
            }
            // The stream stopped without `response.completed`: the loop just ends, and says nothing.
            Error::StreamEnded => self.finished = true,
            other => {
                self.finished = true;
                self.queue.push_back(Err(LlmError::Provider(sdk_message(&other))));
            }
        }
    }
}

/// Normalise a crate event stream. Dropping the result drops the response body.
fn map_events<S>(events: S) -> TurnStream
where
    S: Stream<Item = Result<Event, Error>> + Unpin + Send + 'static,
{
    let mapper = Mapper { events, queue: VecDeque::new(), current: None, finished: false };
    Box::pin(futures_util::stream::unfold(mapper, |mut m| async move {
        loop {
            if let Some(item) = m.queue.pop_front() {
                return Some((item, m));
            }
            if m.finished {
                return None;
            }
            match m.events.next().await {
                None => return None,
                Some(Ok(event)) => m.on_event(event),
                Some(Err(error)) => m.on_error(error),
            }
        }
    }))
}

/// Decode a recorded or canned SSE byte stream into normalised events, through the crate's own decoder.
pub fn decode_recorded_stream(bytes: &[u8]) -> Vec<Result<TurnEvent, LlmError>> {
    decode_sse_bytes(bytes)
        .into_iter()
        .filter_map(|item| match item {
            Ok(event) => match event.into_kind() {
                EventKind::OutputTextDelta { delta, .. } => Some(Ok(TurnEvent::TextDelta(delta))),
                _ => None,
            },
            Err(e) => Some(Err(LlmError::Provider(e.to_string()))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sse(frames: &[(&str, Value)]) -> String {
        frames.iter().map(|(event, data)| format!("event: {event}\ndata: {data}\n\n")).collect()
    }

    /// What the adapter turns a recorded stream into (through the crate's own decoder).
    fn run(bytes: &str) -> Vec<Result<TurnEvent, String>> {
        let events = stream::iter(decode_sse_bytes(bytes.as_bytes()));
        let mapped =
            futures_util::FutureExt::now_or_never(map_events(events).collect::<Vec<_>>()).expect("an offline stream does not wait");
        mapped.into_iter().map(|r| r.map_err(|e| e.to_string())).collect()
    }

    fn delta(text: &str) -> (&'static str, Value) {
        ("response.output_text.delta", json!({"type": "response.output_text.delta", "item_id": "m", "delta": text}))
    }

    fn done() -> (&'static str, Value) {
        ("response.completed", json!({"type": "response.completed", "response": {"id": "r", "status": "completed"}}))
    }

    fn call_added(id: &str, call: &str, args: &str) -> (&'static str, Value) {
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "id": id, "call_id": call, "name": "end-call", "arguments": args}}),
        )
    }

    fn args_delta(d: &str) -> (&'static str, Value) {
        ("response.function_call_arguments.delta", json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": d}))
    }

    fn args_done(a: &str) -> (&'static str, Value) {
        (
            "response.function_call_arguments.done",
            json!({"type": "response.function_call_arguments.done", "item_id": "fc_1", "arguments": a}),
        )
    }

    // ---- OpenAIResponseService.stream.test.ts: how the stream is read ----------------------------------------------------

    #[test]
    fn turns_text_deltas_and_the_completion_into_events() {
        let events = run(&sse(&[delta("Hel"), delta(""), delta("lo"), done()]));
        assert_eq!(
            events,
            [
                Ok(TurnEvent::TextDelta("Hel".into())),
                Ok(TurnEvent::TextDelta("lo".into())),
                Ok(TurnEvent::Completed { stop: None, raw_assistant: vec![] })
            ]
        );
    }

    #[test]
    fn builds_a_tool_call_from_the_added_item_and_its_deltas_not_from_the_done_event() {
        let events = run(&sse(&[call_added("fc_1", "call_1", "{\"a\""), args_delta(":1}"), args_done("{\"ignored\":true}"), done()]));
        assert_eq!(events[0], Ok(TurnEvent::ToolCallStarted { id: "call_1".into(), name: "end-call".into() }));
        assert_eq!(
            events[2],
            Ok(TurnEvent::ToolCallDone {
                id: "call_1".into(),
                item_id: Some("fc_1".into()),
                name: "end-call".into(),
                args: "{\"a\":1}".into()
            })
        );
    }

    #[test]
    fn empty_arguments_stay_empty_so_the_strict_parse_fails_like_node() {
        let events = run(&sse(&[call_added("fc_1", "call_1", ""), args_done(""), done()]));
        assert!(matches!(&events[1], Ok(TurnEvent::ToolCallDone { args, .. }) if args.is_empty()));
    }

    #[test]
    fn a_second_function_call_replaces_the_first_as_in_node() {
        let events =
            run(&sse(&[call_added("fc_1", "call_1", ""), call_added("fc_2", "call_2", ""), args_delta("{}"), args_done("{}"), done()]));
        let finished: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Ok(TurnEvent::ToolCallDone { id, .. }) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(finished, ["call_2"]);
    }

    #[test]
    fn a_stream_that_ends_without_completing_ends_quietly() {
        assert_eq!(run(&sse(&[delta("Hi")])), [Ok(TurnEvent::TextDelta("Hi".into()))]);
    }

    #[test]
    fn a_flat_error_event_or_a_failed_response_ends_quietly_like_an_unhandled_event() {
        let flat = sse(&[delta("Hi"), ("error", json!({"type": "error", "code": "server_error", "message": "boom"}))]);
        assert_eq!(run(&flat), [Ok(TurnEvent::TextDelta("Hi".into()))]);
        let failed = sse(&[
            delta("Hi"),
            (
                "response.failed",
                json!({"type": "response.failed", "response": {"id": "r", "status": "failed", "error": {"code": "x", "message": "y"}}}),
            ),
        ]);
        assert_eq!(run(&failed), [Ok(TurnEvent::TextDelta("Hi".into()))]);
    }

    #[test]
    fn an_error_event_with_a_nested_error_is_an_error_with_its_message() {
        let events =
            run(&sse(&[delta("Hi"), ("error", json!({"type": "error", "error": {"message": "rate limited", "code": "rate_limit"}}))]));
        assert_eq!(events, [Ok(TurnEvent::TextDelta("Hi".into())), Err("rate limited".into())]);
    }

    #[test]
    fn a_frame_that_is_not_json_is_an_error_and_a_frame_missing_a_field_is_skipped() {
        let events = run(&format!("{}data: {{not json\n\n{}", sse(&[delta("a")]), sse(&[done()])));
        assert_eq!(events[0], Ok(TurnEvent::TextDelta("a".into())));
        assert!(events[1].is_err());
        // A delta without its text is skipped, and the stream goes on.
        let events = run(&sse(&[("response.output_text.delta", json!({"type": "response.output_text.delta"})), delta("b"), done()]));
        assert_eq!(events[0], Ok(TurnEvent::TextDelta("b".into())));
    }

    #[test]
    fn incomplete_responses_and_unknown_events_are_ignored() {
        let events = run(&sse(&[
            ("response.created", json!({"type": "response.created", "response": {"id": "r"}})),
            ("response.reasoning_summary_text.delta", json!({"type": "response.reasoning_summary_text.delta", "delta": "thinking"})),
            delta("Hi"),
            ("response.incomplete", json!({"type": "response.incomplete", "response": {"id": "r"}})),
        ]));
        assert_eq!(events, [Ok(TurnEvent::TextDelta("Hi".into()))]);
    }

    #[test]
    fn describes_http_errors_as_the_sdk_does() {
        let body = |v: Value| v.to_string();
        let http = |status, raw: String| Error::Http {
            status,
            body: None,
            raw_body: raw,
            headers: Box::default(),
            request_id: None,
            retry_after: None,
            retryable: false,
        };
        assert_eq!(
            sdk_message(&http(400, body(json!({"error": {"message": "bad request", "type": "invalid_request_error"}})))),
            "400 bad request"
        );
        assert_eq!(sdk_message(&http(500, body(json!({"error": {"code": "x"}})))), "500 {\"code\":\"x\"}");
        assert_eq!(sdk_message(&http(502, "upstream down".into())), "502 upstream down");
        assert_eq!(sdk_message(&http(503, String::new())), "503 status code (no body)");
        assert_eq!(sdk_message(&http(404, body(json!({"detail": "x"})))), "404 status code (no body)");
    }

    // ---- the request on the wire, and how fast a barge-in lets go ---------------------------------------------------------

    type Gone = Arc<Mutex<Option<Instant>>>;

    struct Seen {
        head: String,
        body: String,
    }

    /// A one-shot loopback server: answers the first request with `reply` and then holds the connection open; `gone` is set
    /// the instant the client closes it.
    async fn serve(reply: Option<&'static str>) -> (String, Arc<Mutex<Option<Seen>>>, Gone) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Option<Seen>>> = Arc::default();
        let gone: Gone = Arc::default();
        let (s, g) = (seen.clone(), gone.clone());
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![];
            let mut chunk = [0u8; 4096];
            let (head, body) = loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..end]).to_string();
                    let length = head
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break (head, String::from_utf8_lossy(&buf[end + 4..end + 4 + length]).to_string());
                    }
                }
            };
            *s.lock().unwrap() = Some(Seen { head, body });
            if let Some(reply) = reply {
                sock.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{reply}\r\n",
                        reply.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            }
            // Hold the stream open until the client goes.
            let mut sink = [0u8; 64];
            while sock.read(&mut sink).await.unwrap_or(0) > 0 {}
            *g.lock().unwrap() = Some(Instant::now());
        });
        (url, seen, gone)
    }

    fn provider_at(url: &str) -> OpenAiProvider {
        let mut config = ServerConfig::for_testing();
        config.openai_base_url = url.into();
        OpenAiProvider::new(&config).unwrap()
    }

    fn request() -> TurnRequest {
        TurnRequest {
            history: vec![json!({"role": "user", "content": "hi"})],
            instructions: json!("Be brief."),
            tools: vec![json!({"type": "function", "name": "t", "description": "d", "parameters": {"type": "object"}, "strict": false})],
            tool_choice: ToolChoice::None,
            effort: Some("low".into()),
        }
    }

    #[tokio::test]
    async fn sends_the_request_the_sdk_would_without_cache_control_or_x_api_key() {
        let first = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n";
        let (url, seen, _) = serve(Some(first)).await;
        let mut stream = provider_at(&url).start_turn(request(), CancellationToken::new()).await.unwrap();
        assert!(matches!(stream.next().await, Some(Ok(TurnEvent::TextDelta(t))) if t == "Hi"));
        let seen = seen.lock().unwrap().take().unwrap();
        let head = seen.head.to_lowercase();
        assert!(head.starts_with("post /v1/responses "), "{head}");
        assert!(head.contains("authorization: bearer test-openai-key"), "{head}");
        assert!(!head.contains("cache-control") && !head.contains("x-api-key"), "{head}");
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["instructions"], "Be brief.");
        assert_eq!(body["tool_choice"], "none");
        assert_eq!(body["reasoning"], json!({"effort": "low"}));
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dropping_the_stream_closes_the_connection_at_once() {
        let first = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n";
        let (url, _, gone) = serve(Some(first)).await;
        let mut stream = provider_at(&url).start_turn(request(), CancellationToken::new()).await.unwrap();
        assert!(stream.next().await.is_some());
        let dropped = Instant::now();
        drop(stream);
        for _ in 0..200 {
            if let Some(at) = *gone.lock().unwrap() {
                let latency = at.duration_since(dropped);
                eprintln!("cancel latency through the adapter, mid-stream: {latency:?}");
                assert!(latency < Duration::from_millis(250), "{latency:?}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("the server never saw the connection close");
    }

    #[tokio::test]
    async fn a_barge_in_while_connecting_does_not_wait_for_the_response() {
        // The server takes the request and never answers.
        let (url, seen, gone) = serve(None).await;
        let cancel = CancellationToken::new();
        let provider = provider_at(&url);
        let token = cancel.clone();
        let started = tokio::spawn(async move { provider.start_turn(request(), token).await.map(|_| ()) });
        for _ in 0..200 {
            if seen.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let cancelled = Instant::now();
        cancel.cancel();
        let result = started.await.unwrap();
        let latency = cancelled.elapsed();
        eprintln!("cancel latency through the adapter, while connecting: {latency:?}");
        assert!(matches!(result, Err(LlmError::Cancelled)));
        assert!(latency < Duration::from_millis(250), "{latency:?}");
        for _ in 0..200 {
            if gone.lock().unwrap().is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("the connection stayed open after the cancel");
    }

    /// Phase 1 gate: a fixture delta containing U+2028 (a line separator in JavaScript, not in SSE) arrives intact.
    #[test]
    fn a_fixture_delta_containing_u2028_replays_through_the_adapter_intact() {
        let fixture = include_str!("../../tests/fixtures/sse/openai/text_multi_token.sse");
        let first_delta = fixture
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .find(|v| v["type"] == "response.output_text.delta")
            .expect("the fixture has a text delta");
        let original = first_delta["delta"].as_str().unwrap().to_string();
        let tricky = format!("{original}\u{2028}b\u{2029}c\u{85}d");
        let patched = fixture.replacen(
            &format!("\"delta\":{}", serde_json::to_string(&original).unwrap()),
            &format!("\"delta\":{}", serde_json::to_string(&tricky).unwrap()),
            1,
        );
        assert_ne!(patched, fixture, "the fixture's first delta was replaced");
        let texts: Vec<String> = decode_recorded_stream(patched.as_bytes())
            .into_iter()
            .filter_map(|e| match e {
                Ok(TurnEvent::TextDelta(t)) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts[0], tricky);
        // The same bytes with the separators written raw (not as JSON escapes) are not split either.
        let raw_json = patched.replacen("\\u2028", "\u{2028}", 1);
        assert!(decode_recorded_stream(raw_json.as_bytes()).iter().all(Result::is_ok));
    }
}
