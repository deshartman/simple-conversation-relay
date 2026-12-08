//! The Anthropic turn loop (`AnthropicResponseService` in Node). One loop, one iteration per model request, over
//! `LlmProvider`; the wire is seen only through `TurnEvent` and the opaque content blocks of the final message.
//!
//! What differs from `openai.rs`, on purpose (plan 3.5, Phase 7 notes):
//! - History is Messages `{role, content}` with strictly alternating roles. An assistant turn is recorded as the final
//!   message's content blocks (thinking blocks included, verbatim); an interrupted one as `heard` (or what was streamed).
//! - Tool inputs run only after the final message, never mid-stream. All of a message's `tool_use` blocks run together and
//!   are answered in ONE user message, errors included, because the API rejects an unanswered `tool_use`.
//! - The per-call text (call details, status, handoff summary) is a second, uncached system block; the base context is the
//!   cached first block.
//! - A turn sends one `last: true`: from the final message of the request that ends it, or `end_turn` after tools.
//! - An interrupt or a newer prompt cancels the streams only, never a running tool. A prompt that lands while tools run
//!   waits for them before it requests, and its text joins the tool results' user message.
use super::common::setup_message;
use super::provider::{LlmError, LlmProvider, ToolChoice, TurnEvent, TurnRequest};
use super::{CallEvent, EventDone, OutputSink, Service, ServiceError, ServiceOutput};
use crate::assets::ContextStore;
use crate::js::{is_js_whitespace, js_trim, random_uuid, truthy};
use crate::relay::action::{ActionOutcome, CallAction};
use crate::tools::{ToolCtx, ToolHost, ToolRegistry};
use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::{BoxFuture, FutureExt, Shared, join_all};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type Barrier = Shared<BoxFuture<'static, ()>>;

pub struct AnthropicService(Arc<Inner>);

struct Inner {
    provider: Arc<dyn LlmProvider>,
    contexts: Arc<ContextStore>,
    tools: Arc<ToolRegistry>,
    effort: String,
    sink: Mutex<Option<OutputSink>>,
    state: Mutex<State>,
}

struct State {
    /// The base context; None until loaded (on setup, or on first use). It is the cached system block.
    instructions: Option<String>,
    /// Per-call text: the uncached second system block.
    call_notes: String,
    /// The Messages `messages` array.
    messages: Vec<Value>,
    generation: u64,
    /// Bumped whenever the history is cleared, so a tool that resets it is noticed.
    epoch: u64,
    interrupted: bool,
    /// Every token passed to `Content` for the stream in flight.
    spoken: String,
    /// The stream in flight: its id and the token that aborts it. Set before the request is sent, cleared when it ends.
    active: Option<(u64, CancellationToken)>,
    next_stream: u64,
    /// Resolves once the latest tool round's results are recorded.
    tools_settled: Option<Barrier>,
    /// The callSid once `setup` arrives; `/conversation` has no setup, so a unique id until then.
    session_id: String,
    /// Resolves when the setup, status and context events received so far have finished.
    barrier: Option<Barrier>,
}

impl State {
    /// Abort the stream in flight and record its partial assistant turn now, so a prompt that follows cannot be pushed
    /// ahead of it. A partial `tool_use` is discarded: it was never executed.
    fn abort_active_stream(&mut self, heard: Option<&str>) {
        let Some((_, cancel)) = self.active.take() else { return };
        cancel.cancel();
        let spoken = std::mem::take(&mut self.spoken);
        let text = heard.map(str::to_string).unwrap_or(spoken);
        if !js_trim(&text).is_empty() {
            self.messages.push(json!({"role": "assistant", "content": text}));
        }
    }
}

struct ToolUse {
    id: String,
    name: String,
    input: Value,
}

struct Executed {
    content: String,
    is_error: bool,
    outcome: Option<ActionOutcome>,
}

/// What one turn (one prompt) has done so far.
struct Turn {
    generation: u64,
    /// Text emitted across every request of this turn.
    spoken: String,
    /// True once the single `last: true` went out.
    last_sent: bool,
    /// True once a tool round ran: a deferred `end` frame may be waiting for `last: true`.
    tools_ran: bool,
    /// The next request is a farewell (tools may not be called) after a terminal tool.
    farewell: bool,
}

impl AnthropicService {
    pub fn new(provider: Arc<dyn LlmProvider>, contexts: Arc<ContextStore>, tools: Arc<ToolRegistry>, effort: String) -> Self {
        Self(Arc::new(Inner {
            provider,
            contexts,
            tools,
            effort,
            sink: Mutex::new(None),
            state: Mutex::new(State {
                instructions: None,
                call_notes: String::new(),
                messages: vec![],
                generation: 0,
                epoch: 0,
                interrupted: false,
                spoken: String::new(),
                active: None,
                next_stream: 0,
                tools_settled: None,
                session_id: random_uuid(),
                barrier: None,
            }),
        }))
    }

    /// The conversation so far (tests).
    pub fn history(&self) -> Vec<Value> {
        self.0.state.lock().unwrap().messages.clone()
    }

    pub fn instructions(&self) -> Option<String> {
        self.0.state.lock().unwrap().instructions.clone()
    }

    pub fn call_notes(&self) -> String {
        self.0.state.lock().unwrap().call_notes.clone()
    }
}

impl Inner {
    fn emit(&self, output: ServiceOutput) {
        let sink = self.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            sink(output);
        }
    }

    fn is_stale(&self, generation: u64) -> bool {
        let st = self.state.lock().unwrap();
        st.interrupted || generation != st.generation
    }

    /// A slot in the order of the events that build the prompt: wait for `prev`, and finish by dropping the sender.
    fn begin_serial(&self) -> (Option<Barrier>, oneshot::Sender<()>) {
        let (tx, rx) = oneshot::channel::<()>();
        let mine: BoxFuture<'static, ()> = Box::pin(async move {
            let _ = rx.await;
        });
        let mut st = self.state.lock().unwrap();
        (st.barrier.replace(mine.shared()), tx)
    }

    /// The current instructions, loading the default context on first use.
    async fn load_instructions(&self) -> Result<String, String> {
        if let Some(i) = self.state.lock().unwrap().instructions.clone() {
            return Ok(i);
        }
        let default = self.contexts.get_default().await?;
        let mut st = self.state.lock().unwrap();
        Ok(st.instructions.get_or_insert(default).clone())
    }

    /// Add to the per-call notes (not the base context). A failure is logged, not raised.
    async fn insert_system_message(&self, message: &str) {
        match self.load_instructions().await {
            Ok(_) => {
                let mut st = self.state.lock().unwrap();
                st.call_notes = if st.call_notes.is_empty() { message.to_string() } else { format!("{}\n\n{message}", st.call_notes) };
            }
            Err(e) => tracing::error!(target: "AnthropicResponseService", "Error inserting message: {e}"),
        }
    }

    fn update_context(&self, context: String) -> Result<(), String> {
        if context.is_empty() {
            return Err("Context must be a non-empty string".into());
        }
        let mut st = self.state.lock().unwrap();
        tracing::info!(target: "AnthropicResponseService", "Updated context ({} characters)", context.encode_utf16().count());
        st.instructions = Some(context);
        st.call_notes.clear();
        st.messages.clear();
        st.epoch += 1;
        Ok(())
    }

    async fn handle_setup(&self, setup: Value, parameters: Value) {
        // Per-call context selection; without it the active context is global.
        let key = setup
            .get("customParameters")
            .and_then(|p| p.get("contextKey"))
            .filter(|k| truthy(k))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(key) = key {
            match self.contexts.get(&key).await.filter(|c| !c.is_empty()) {
                Some(context) => {
                    self.state.lock().unwrap().instructions = Some(context);
                    tracing::info!(target: "AnthropicResponseService", "Using context '{key}' for this call");
                }
                None => {
                    tracing::error!(target: "AnthropicResponseService", "contextKey '{key}' not found - falling back to the default context")
                }
            }
        }
        self.insert_system_message(&setup_message(&setup, &parameters)).await;
    }

    /// The synchronous half of a prompt, run in event order: claim the next generation, abort and record the superseded
    /// stream, and add the prompt to the history.
    fn begin_prompt(&self, text: &str) -> (u64, Option<Barrier>) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        let generation = st.generation;
        st.abort_active_stream(None);
        st.interrupted = false;
        // After a barge-in during a tool the last message is a user message of `tool_result` blocks: the text follows them.
        match st.messages.last_mut() {
            Some(last) if last["role"] == "user" && last["content"].is_array() => {
                last["content"].as_array_mut().unwrap().push(json!({"type": "text", "text": text}));
            }
            _ => st.messages.push(json!({"role": "user", "content": text})),
        }
        (generation, st.barrier.clone())
    }

    fn interrupt(&self, heard: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        st.interrupted = true;
        st.abort_active_stream(heard);
    }

    fn request(&self, system: String, farewell: bool) -> TurnRequest {
        let st = self.state.lock().unwrap();
        // Per-call text goes in a second, uncached block so the base stays cacheable across calls.
        let mut blocks = vec![json!({"type": "text", "text": system, "cache_control": {"type": "ephemeral"}})];
        if !st.call_notes.is_empty() {
            blocks.push(json!({"type": "text", "text": st.call_notes}));
        }
        let tools = self.tools.list_for_anthropic();
        // Tools stay defined (the history holds tool_use blocks) but may not be called.
        let tool_choice = if farewell && !tools.is_empty() { ToolChoice::None } else { ToolChoice::Auto };
        TurnRequest {
            history: st.messages.clone(),
            instructions: Value::Array(blocks),
            tools,
            tool_choice,
            effort: Some(self.effort.clone()),
        }
    }

    /// One `last: true` per turn. A superseded turn leaves it to the newer one.
    fn end_turn(&self, t: &mut Turn) {
        if t.last_sent || t.generation != self.state.lock().unwrap().generation {
            return;
        }
        t.last_sent = true;
        self.emit(ServiceOutput::Content { token: String::new(), last: true });
    }

    /// What `generateResponse` does after its synchronous half.
    async fn run_turn(self: Arc<Self>, generation: u64, barrier: Option<Barrier>) -> Result<(), ServiceError> {
        if let Some(barrier) = barrier {
            barrier.await;
        }
        let mut turn = Turn { generation, spoken: String::new(), last_sent: false, tools_ran: false, farewell: false };
        let outcome = self.run_loop(&mut turn).await;
        match outcome {
            Ok(()) => Ok(()),
            Err(message) => {
                // A follow-up that failed must not strand a deferred `end` frame.
                if turn.tools_ran {
                    self.end_turn(&mut turn);
                }
                self.emit(ServiceOutput::Error(message.clone()));
                Err(ServiceError::Other(message))
            }
        }
    }

    /// One iteration per model request; ends when the model stops calling tools.
    async fn run_loop(self: &Arc<Self>, t: &mut Turn) -> Result<(), String> {
        loop {
            // A newer prompt must not request while an earlier turn's tools are running: their `tool_use` ids are
            // unanswered until then.
            let settled = self.state.lock().unwrap().tools_settled.clone();
            if let Some(settled) = settled {
                settled.await;
            }
            let system = self.load_instructions().await?;
            // A barge-in or newer prompt may land while a tool ran or the instructions loaded.
            if self.is_stale(t.generation) {
                if t.farewell {
                    self.end_turn(t);
                }
                return Ok(());
            }
            let request = self.request(system, t.farewell);
            let (id, cancel) = {
                let mut st = self.state.lock().unwrap();
                st.next_stream += 1;
                let id = st.next_stream;
                let cancel = CancellationToken::new();
                st.active = Some((id, cancel.clone()));
                st.spoken.clear();
                (id, cancel)
            };
            // A follow-up request continues the same spoken reply: keep a space between the filler and what follows.
            let mut needs_space = t.spoken.chars().next_back().is_some_and(|c| !is_js_whitespace(c));
            let opened = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                started = self.provider.start_turn(request, cancel.clone()) => match started {
                    Ok(stream) => Some(stream),
                    Err(LlmError::Cancelled) => None,
                    Err(e) => return Err(e.to_string()),
                },
            };
            // Aborted by a barge-in or a newer prompt, which recorded the partial turn themselves. A farewell must still
            // flush the deferred `end`.
            let Some(mut stream) = opened else {
                if t.farewell {
                    self.end_turn(t);
                }
                return Ok(());
            };
            let mut aborted = false;
            let mut finished: Option<(Option<String>, Vec<Value>)> = None;
            loop {
                let item = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => { aborted = true; break }
                    item = stream.next() => item,
                };
                let Some(item) = item else { break };
                let event = item.map_err(|e| e.to_string())?;
                if self.is_stale(t.generation) {
                    aborted = true;
                    break;
                }
                match event {
                    TurnEvent::TextDelta(delta) => {
                        let mut token = delta;
                        if needs_space && !token.is_empty() {
                            if !token.chars().next().is_some_and(is_js_whitespace) {
                                token = format!(" {token}");
                            }
                            needs_space = false;
                        }
                        self.state.lock().unwrap().spoken.push_str(&token);
                        t.spoken.push_str(&token);
                        self.emit(ServiceOutput::Content { token, last: false });
                    }
                    TurnEvent::Completed { stop, raw_assistant } => finished = Some((stop, raw_assistant)),
                    _ => {}
                }
            }
            drop(stream);
            let Some((stop, content)) = finished.filter(|_| !aborted) else {
                if aborted {
                    if t.farewell {
                        self.end_turn(t);
                    }
                    return Ok(());
                }
                return Err("stream ended without a final message".into());
            };
            let results_at = {
                let mut st = self.state.lock().unwrap();
                if st.active.as_ref().map(|a| a.0) != Some(id) {
                    drop(st);
                    if t.farewell {
                        self.end_turn(t);
                    }
                    return Ok(());
                }
                st.active = None;
                st.spoken.clear();
                // Pushed unchanged: thinking blocks, if any, must round-trip with tool use.
                if !content.is_empty() {
                    st.messages.push(json!({"role": "assistant", "content": content}));
                }
                st.messages.len()
            };
            let stop = stop.unwrap_or_default();
            // A farewell never runs tools: whatever it returns, the turn is over.
            if stop != "tool_use" || t.farewell {
                if stop == "max_tokens" || stop == "refusal" {
                    tracing::error!(target: "AnthropicResponseService", "Turn ended with stop_reason={stop}");
                }
                t.last_sent = true;
                self.emit(ServiceOutput::Content { token: String::new(), last: true });
                return Ok(());
            }
            let uses: Vec<ToolUse> = content
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| ToolUse {
                    id: b["id"].as_str().unwrap_or_default().to_string(),
                    name: b["name"].as_str().unwrap_or_default().to_string(),
                    input: b.get("input").cloned().unwrap_or(Value::Null),
                })
                .collect();
            let executed = self.run_tools(&uses, results_at).await;
            t.tools_ran = true;
            // `last: true` goes out only after `toolResult` has run: the session flushes a terminal tool's `end` frame
            // inside it. Exactly one per turn; when a follow-up request will follow, it owns the `last: true`.
            // - A `spoken` outcome never gets a follow-up.
            // - A terminal tool after the model spoke has nothing left to say.
            // - A terminal tool when nothing was said would hang up in silence, so one more request, tools disabled,
            //   speaks a farewell.
            // - A barge-in during the tool lets it finish and be recorded, but nothing more is requested.
            let spoken_outcome = executed.iter().any(|e| e.outcome.as_ref().is_some_and(|o| o.spoken == Some(true)));
            let terminal = executed.iter().position(|e| e.outcome.as_ref().is_some_and(|o| o.terminal));
            if spoken_outcome || (terminal.is_some() && (!js_trim(&t.spoken).is_empty() || self.is_stale(t.generation))) {
                tracing::info!(target: "AnthropicResponseService", "Terminal or spoken tool - skipping follow-up generation");
                self.end_turn(t);
                return Ok(());
            }
            if let Some(i) = terminal {
                tracing::info!(target: "AnthropicResponseService", "Tool '{}' is terminal and nothing was said - generating a farewell", uses[i].name);
                t.farewell = true;
                continue;
            }
            if self.is_stale(t.generation) {
                self.end_turn(t);
                return Ok(());
            }
        }
    }

    /// Execute the message's tool calls together and record their results. Parallel calls share one user message, which
    /// must follow the `tool_use` message.
    async fn run_tools(self: &Arc<Self>, uses: &[ToolUse], results_at: usize) -> Vec<Executed> {
        let (settled_tx, settled_rx) = oneshot::channel::<()>();
        let settled: BoxFuture<'static, ()> = Box::pin(async move {
            let _ = settled_rx.await;
        });
        let epoch = {
            let mut st = self.state.lock().unwrap();
            st.tools_settled = Some(settled.shared());
            st.epoch
        };
        let executed = join_all(uses.iter().map(|u| self.execute_tool_call(u))).await;
        {
            let mut st = self.state.lock().unwrap();
            if epoch != st.epoch {
                // A tool reset the history (change-context): the stale `tool_use` would be unanswered, so carry the results
                // as plain text.
                let text = executed.iter().map(|e| e.content.as_str()).collect::<Vec<_>>().join(" ");
                st.messages = vec![json!({"role": "user", "content": format!("Tool results: {text}")})];
            } else {
                let results: Vec<Value> = uses
                    .iter()
                    .zip(&executed)
                    .map(|(u, e)| {
                        let mut block = json!({"type": "tool_result", "tool_use_id": u.id, "content": e.content});
                        if e.is_error {
                            block["is_error"] = Value::Bool(true);
                        }
                        block
                    })
                    .collect();
                // A newer prompt may have landed while the tools ran; the results must come first in the user message that
                // follows the `tool_use`.
                match st.messages.get_mut(results_at) {
                    Some(next) if next["role"] == "user" => {
                        let existing = match next["content"].take() {
                            Value::String(s) => vec![json!({"type": "text", "text": s})],
                            Value::Array(items) => items,
                            _ => vec![],
                        };
                        next["content"] = Value::Array(results.into_iter().chain(existing).collect());
                    }
                    _ => st.messages.push(json!({"role": "user", "content": results})),
                }
            }
        }
        drop(settled_tx);
        executed
    }

    /// Execute one `tool_use` block via the registry. Always yields a payload for the block's `tool_result`.
    async fn execute_tool_call(self: &Arc<Self>, u: &ToolUse) -> Executed {
        let failed = |content: String| Executed { content, is_error: true, outcome: None };
        let Some(tool) = self.tools.get(&u.name) else {
            tracing::error!(target: "AnthropicResponseService", "Unknown tool: {}", u.name);
            return failed(format!("Unknown tool: {}", u.name));
        };
        // Tell the session before running, so its `last` text can wait for the tool.
        let (done_tx, done_rx) = oneshot::channel();
        self.emit(ServiceOutput::ToolCallStart { done: done_rx });
        let ctx = ToolCtx { session_id: self.state.lock().unwrap().session_id.clone(), host: self.clone() };
        let output = match tool.call(u.input.clone(), &ctx).await {
            Ok(output) => output,
            Err(e) => {
                tracing::error!(target: "AnthropicResponseService", "Tool call failed: {} with arguments: {} - {e}", u.name, u.input);
                return failed(format!("Tool failed: {e}"));
            }
        };
        let (reply, answer) = oneshot::channel();
        self.emit(ServiceOutput::ToolResult { tool_type: u.name.clone(), data: output.result.clone(), reply });
        let outcome = match answer.await {
            Ok(outcome) => outcome,
            // The socket closed first: sending the action's frame throws inside the tool call, which is answered as a failure.
            Err(_) if sends_a_frame(output.result.action.as_ref()) => {
                tracing::error!(target: "AnthropicResponseService", "Tool call failed: {} - the call is gone", u.name);
                return failed("Tool failed: WebSocket is not open: readyState 3 (CLOSED)".into());
            }
            Err(_) => None,
        };
        let _ = done_tx.send(());
        let mut json = output.json;
        // The model sees what actually happened to the call, not what the tool hoped would happen.
        if let Some(o) = &outcome {
            if !o.applied {
                json.insert("success".into(), Value::Bool(false));
                json.insert("message".into(), Value::String(o.detail.clone().unwrap_or_else(|| "The call could not do that".into())));
            } else if let Some(detail) = o.detail.as_deref().filter(|d| !d.is_empty()) {
                let message = json.get("message").and_then(Value::as_str).unwrap_or_default();
                json.insert("message".into(), Value::String(format!("{message}. {detail}")));
            }
        }
        Executed { content: Value::Object(json).to_string(), is_error: false, outcome }
    }
}

/// Whether applying the action writes a frame to the socket at once.
fn sends_a_frame(action: Option<&CallAction>) -> bool {
    matches!(action, Some(CallAction::Say { .. } | CallAction::SendDigits { .. } | CallAction::Play { .. } | CallAction::Language { .. }))
}

#[async_trait]
impl ToolHost for Inner {
    async fn change_context(&self, context: String, handoff_summary: String) -> Result<(), String> {
        self.update_context(context)?;
        self.insert_system_message(&format!("Context handoff summary: {handoff_summary}")).await;
        Ok(())
    }
}

impl Service for AnthropicService {
    fn create_response_handler(&self, sink: OutputSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }

    fn handle_event(&self, event: CallEvent) -> Option<EventDone> {
        let inner = self.0.clone();
        match event {
            CallEvent::Setup { setup, parameters } => {
                if let Some(sid) = setup.get("callSid").filter(|v| truthy(v)).and_then(Value::as_str) {
                    inner.state.lock().unwrap().session_id = sid.to_string();
                }
                let (prev, done) = inner.begin_serial();
                Some(tokio::spawn(async move {
                    if let Some(prev) = prev {
                        prev.await;
                    }
                    inner.handle_setup(setup, parameters).await;
                    drop(done);
                    Ok(())
                }))
            }
            CallEvent::Prompt { text, .. } => {
                let (generation, barrier) = inner.begin_prompt(&text);
                Some(tokio::spawn(inner.run_turn(generation, barrier)))
            }
            CallEvent::Dtmf { digit } => {
                // The model is not told about key presses.
                tracing::info!(target: "AnthropicResponseService", "DTMF '{digit}' ignored");
                None
            }
            CallEvent::Interrupt { heard } => {
                inner.interrupt(heard.as_deref());
                None
            }
            CallEvent::Status(status) => {
                let (prev, done) = inner.begin_serial();
                Some(tokio::spawn(async move {
                    if let Some(prev) = prev {
                        prev.await;
                    }
                    inner.insert_system_message(&status.to_string()).await;
                    drop(done);
                    Ok(())
                }))
            }
            CallEvent::Context { key } => {
                let (prev, done) = inner.begin_serial();
                Some(tokio::spawn(async move {
                    if let Some(prev) = prev {
                        prev.await;
                    }
                    let result = match inner.contexts.get(&key).await.filter(|c| !c.is_empty()) {
                        Some(context) => inner.update_context(context).map_err(ServiceError::Other),
                        None => Err(ServiceError::ContextNotFound(format!("Context not found for key: {key}"))),
                    };
                    drop(done);
                    result
                }))
            }
        }
    }

    /// Nothing: Node's `cleanup()` is empty, and a turn or tool in flight when the socket closes runs to its end.
    fn cleanup(&self) {}
}

#[cfg(test)]
mod tests {
    //! Ports of `AnthropicResponseService.test.ts` (plan test 15) and `AnthropicResponseService.stream.test.ts` (test 16):
    //! the SDK mock becomes a scripted `LlmProvider`, so these cover the loop; the adapter and the wire are covered by
    //! `adapters/anthropic.rs` and the replay.
    use super::*;
    use crate::relay::action::ToolResult;
    use crate::tools::cr;
    use futures_util::stream;
    use serde_json::Map;
    use std::collections::VecDeque;
    use std::time::Duration;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    type Item = Result<TurnEvent, LlmError>;

    enum Script {
        Events(Vec<Item>),
        /// A stream the test feeds by hand, so a turn can be held open.
        Held(UnboundedReceiver<Item>),
        StartError(&'static str),
    }

    #[derive(Default)]
    struct MockProvider {
        scripts: Mutex<VecDeque<Script>>,
        requests: Mutex<Vec<TurnRequest>>,
    }

    #[async_trait]
    impl LlmProvider for MockProvider {
        async fn start_turn(&self, req: TurnRequest, _cancel: CancellationToken) -> Result<super::super::provider::TurnStream, LlmError> {
            self.requests.lock().unwrap().push(req);
            match self.scripts.lock().unwrap().pop_front().expect("a script for this request") {
                Script::Events(items) => Ok(Box::pin(stream::iter(items))),
                Script::Held(rx) => Ok(Box::pin(stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|i| (i, rx)) }))),
                Script::StartError(m) => Err(LlmError::Provider(m.into())),
            }
        }
    }

    fn deltas(tokens: &[&str]) -> Vec<Item> {
        tokens.iter().map(|t| Ok(TurnEvent::TextDelta((*t).into()))).collect()
    }

    fn completed(stop: &str, content: Vec<Value>) -> Item {
        Ok(TurnEvent::Completed { stop: Some(stop.into()), raw_assistant: content })
    }

    fn text(tokens: &[&str]) -> Vec<Item> {
        let joined: String = tokens.concat();
        deltas(tokens).into_iter().chain([completed("end_turn", vec![json!({"type": "text", "text": joined})])]).collect()
    }

    /// A message that stops for tools: text first (if any), then one `tool_use` per `(id, name, input)`.
    fn tool_turn(before: &[&str], uses: &[(&str, &str, Value)]) -> Vec<Item> {
        let mut content = vec![];
        if !before.is_empty() {
            content.push(json!({"type": "text", "text": before.concat()}));
        }
        content.extend(uses.iter().map(|(id, name, input)| json!({"type": "tool_use", "id": id, "name": name, "input": input})));
        deltas(before).into_iter().chain([completed("tool_use", content)]).collect()
    }

    fn one_tool(before: &[&str], name: &str, input: Value) -> Vec<Item> {
        tool_turn(before, &[("tu_1", name, input)])
    }

    type Answer = Arc<dyn Fn(&ToolResult) -> Option<ActionOutcome> + Send + Sync>;

    struct Rig {
        service: AnthropicService,
        provider: Arc<MockProvider>,
        /// Content tokens and `last` flags, with `<tool>` marking each tool result.
        order: Arc<Mutex<Vec<(String, bool)>>>,
        errors: Arc<Mutex<Vec<String>>>,
        answer: Arc<Mutex<Answer>>,
    }

    fn temp_assets(tag: &str) -> Arc<ContextStore> {
        let dir = std::env::temp_dir().join(format!("anthropic-svc-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("defaultContext.md"), "Default prompt").unwrap();
        std::fs::write(dir.join("campaign.md"), "Campaign prompt").unwrap();
        Arc::new(ContextStore::new(dir, None))
    }

    /// Stands in for the transport: only an end call is terminal.
    fn transport() -> Answer {
        Arc::new(|r| r.action.as_ref().map(|a| ActionOutcome::new(true, matches!(a, CallAction::EndCall { .. }))))
    }

    enum Kind {
        /// Reports the session id; switches the context when given a `summary`.
        Probe(Arc<Mutex<Vec<String>>>),
        Boom,
        /// Waits for the gate before answering.
        Slow(Arc<tokio::sync::Mutex<Option<oneshot::Receiver<()>>>>),
    }

    struct Custom {
        name: &'static str,
        parameters: Value,
        kind: Kind,
    }

    #[async_trait]
    impl crate::tools::Tool for Custom {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "test tool"
        }
        fn parameters(&self) -> &Value {
            &self.parameters
        }
        async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<crate::tools::ToolOutput, String> {
            match &self.kind {
                Kind::Boom => return Err("boom".into()),
                Kind::Probe(seen) => {
                    seen.lock().unwrap().push(ctx.session_id.clone());
                    if let Some(summary) = args.get("summary").and_then(Value::as_str) {
                        ctx.host.change_context("Brand new context".into(), summary.into()).await?;
                    }
                }
                Kind::Slow(gate) => {
                    if let Some(rx) = gate.lock().await.take() {
                        let _ = rx.await;
                    }
                }
            }
            let json = Map::from_iter([("success".to_string(), json!(true)), ("message".to_string(), json!("ok"))]);
            Ok(crate::tools::ToolOutput::new(json, None))
        }
    }

    fn custom(name: &'static str, kind: Kind) -> Arc<dyn crate::tools::Tool> {
        Arc::new(Custom { name, parameters: json!({"type": "object"}), kind })
    }

    fn registry(extra: Vec<Arc<dyn crate::tools::Tool>>) -> Arc<ToolRegistry> {
        Arc::new(cr::tools().into_iter().chain(extra).fold(ToolRegistry::new(), |r, t| r.register(t)))
    }

    fn rig_with(tag: &str, scripts: Vec<Script>, tools: Arc<ToolRegistry>) -> Rig {
        let provider = Arc::new(MockProvider { scripts: Mutex::new(scripts.into()), requests: Mutex::default() });
        let service = AnthropicService::new(provider.clone(), temp_assets(tag), tools, "low".into());
        let order: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let errors: Arc<Mutex<Vec<String>>> = Arc::default();
        let answer = Arc::new(Mutex::new(transport()));
        let (o, e, a) = (order.clone(), errors.clone(), answer.clone());
        service.create_response_handler(Arc::new(move |output| match output {
            ServiceOutput::Content { token, last } => o.lock().unwrap().push((token, last)),
            ServiceOutput::ToolResult { data, reply, .. } => {
                o.lock().unwrap().push(("<tool>".into(), false));
                let answer = a.lock().unwrap().clone();
                let _ = reply.send(answer(&data));
            }
            ServiceOutput::Error(m) => e.lock().unwrap().push(m),
            ServiceOutput::ToolCallStart { .. } => {}
        }));
        Rig { service, provider, order, errors, answer }
    }

    fn rig(tag: &str, scripts: Vec<Script>) -> Rig {
        rig_with(tag, scripts, registry(vec![]))
    }

    impl Rig {
        async fn prompt(&self, text: &str) {
            self.service.handle_event(CallEvent::Prompt { text: text.into(), lang: None }).unwrap().await.unwrap().unwrap();
        }
        fn start_prompt(&self, text: &str) -> EventDone {
            self.service.handle_event(CallEvent::Prompt { text: text.into(), lang: None }).unwrap()
        }
        fn interrupt(&self, heard: Option<&str>) {
            self.service.handle_event(CallEvent::Interrupt { heard: heard.map(str::to_string) });
        }
        fn tokens(&self) -> Vec<String> {
            self.order.lock().unwrap().iter().map(|(t, _)| t.clone()).filter(|t| !t.is_empty() && t != "<tool>").collect()
        }
        fn lasts(&self) -> usize {
            self.order.lock().unwrap().iter().filter(|(_, last)| *last).count()
        }
        fn requests(&self) -> Vec<TurnRequest> {
            self.provider.requests.lock().unwrap().clone()
        }
        fn answer_with(&self, f: impl Fn(&ToolResult) -> Option<ActionOutcome> + Send + Sync + 'static) {
            *self.answer.lock().unwrap() = Arc::new(f);
        }
        async fn until(&self, what: &str, f: impl Fn(&Rig) -> bool) {
            for _ in 0..400 {
                if f(self) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("timed out waiting for {what}");
        }
    }

    fn held() -> (UnboundedSender<Item>, Script) {
        let (tx, rx) = unbounded_channel();
        (tx, Script::Held(rx))
    }

    fn roles(history: &[Value]) -> Vec<String> {
        history.iter().map(|m| m["role"].as_str().unwrap().to_string()).collect()
    }

    async fn event(rig: &Rig, e: CallEvent) {
        rig.service.handle_event(e).unwrap().await.unwrap().unwrap();
    }

    /// A tool that waits at a gate: returns the gate's opener and the registry holding the tool as `slow`.
    fn slow_tool() -> (oneshot::Sender<()>, Arc<ToolRegistry>) {
        let (open, rx) = oneshot::channel::<()>();
        (open, registry(vec![custom("slow", Kind::Slow(Arc::new(tokio::sync::Mutex::new(Some(rx)))))]))
    }

    fn last_content(history: &[Value]) -> Vec<Value> {
        history.last().unwrap()["content"].as_array().unwrap().clone()
    }

    // ---- AnthropicResponseService.test.ts: handleEvent ----------------------------------------------------------------------

    #[tokio::test]
    async fn setup_appends_the_call_details_to_the_call_notes_not_the_base() {
        let r = rig("setup", vec![]);
        event(
            &r,
            CallEvent::Setup {
                setup: json!({"type": "setup", "callSid": "CA1", "customParameters": {"a": "b"}}),
                parameters: json!({"requestData": {}}),
            },
        )
        .await;
        assert_eq!(r.service.instructions().unwrap(), "Default prompt");
        let notes = r.service.call_notes();
        assert!(notes.starts_with("These are all the details of the call: {\n    \"type\": \"setup\",\n    \"callSid\": \"CA1\","));
        assert!(notes.ends_with(
            "and the parameter data needed to complete your objective: {\n    \"requestData\": {}\n}. Use this to complete your objective"
        ));
    }

    #[tokio::test]
    async fn setup_swaps_in_the_context_key_override_and_falls_back_on_an_unknown_key() {
        let r = rig("ctxkey", vec![]);
        event(
            &r,
            CallEvent::Setup { setup: json!({"type": "setup", "customParameters": {"contextKey": "campaign"}}), parameters: json!({}) },
        )
        .await;
        assert_eq!(r.service.instructions().unwrap(), "Campaign prompt");
        let r = rig("ctxunknown", vec![]);
        event(&r, CallEvent::Setup { setup: json!({"type": "setup", "customParameters": {"contextKey": "nope"}}), parameters: json!({}) })
            .await;
        assert_eq!(r.service.instructions().unwrap(), "Default prompt");
    }

    #[tokio::test]
    async fn status_appends_to_the_call_notes_not_the_base() {
        let r = rig("status", vec![]);
        event(&r, CallEvent::Status(json!({"callStatus": "completed"}))).await;
        assert_eq!(r.service.instructions().unwrap(), "Default prompt");
        assert_eq!(r.service.call_notes(), "{\"callStatus\":\"completed\"}");
    }

    #[tokio::test]
    async fn prompt_generates_a_response_and_records_the_user_turn() {
        let r = rig("prompt", vec![Script::Events(text(&["Hi"]))]);
        r.prompt("hello").await;
        assert_eq!(r.tokens(), ["Hi"]);
        assert_eq!(
            r.service.history(),
            [json!({"role": "user", "content": "hello"}), json!({"role": "assistant", "content": [{"type": "text", "text": "Hi"}]})]
        );
    }

    #[tokio::test]
    async fn dtmf_is_ignored_and_the_service_supplies_no_silence_reminder() {
        let r = rig("dtmf", vec![]);
        assert!(r.service.handle_event(CallEvent::Dtmf { digit: "5".into() }).is_none());
        assert!(r.requests().is_empty());
        assert!(r.service.silence_reminder(1).is_none());
    }

    #[tokio::test]
    async fn loads_the_default_context_on_first_use() {
        let r = rig("lazy", vec![Script::Events(text(&["Hi"]))]);
        assert!(r.service.instructions().is_none());
        r.prompt("hello").await;
        assert_eq!(r.service.instructions().unwrap(), "Default prompt");
    }

    #[tokio::test]
    async fn context_swaps_the_prompt_and_clears_the_history_and_an_unknown_key_is_not_found() {
        let r = rig("ctx", vec![Script::Events(text(&["Hi"]))]);
        r.prompt("hello").await;
        event(&r, CallEvent::Status(json!({"a": 1}))).await;
        event(&r, CallEvent::Context { key: "campaign".into() }).await;
        assert_eq!(r.service.instructions().unwrap(), "Campaign prompt");
        assert!(r.service.history().is_empty());
        assert_eq!(r.service.call_notes(), "");
        let result = r.service.handle_event(CallEvent::Context { key: "nope".into() }).unwrap().await.unwrap();
        assert!(matches!(result, Err(ServiceError::ContextNotFound(m)) if m.contains("nope")));
    }

    // ---- tool context -----------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn exposes_the_call_sid_as_session_id_or_a_uuid_without_setup() {
        let seen = Arc::default();
        let tools = registry(vec![custom("probe", Kind::Probe(Arc::clone(&seen)))]);
        let r = rig_with("sid", vec![Script::Events(one_tool(&[], "probe", json!({}))), Script::Events(text(&["done"]))], tools.clone());
        event(&r, CallEvent::Setup { setup: json!({"type": "setup", "callSid": "CA42"}), parameters: json!({}) }).await;
        r.prompt("go").await;
        let r = rig_with("uuid", vec![Script::Events(one_tool(&[], "probe", json!({}))), Script::Events(text(&["done"]))], tools);
        r.prompt("go").await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], "CA42");
        assert_eq!(seen[1].len(), 36);
        assert_eq!(seen[1].matches('-').count(), 4);
    }

    #[tokio::test]
    async fn change_context_swaps_the_prompt_and_keeps_the_handoff_summary_in_the_notes() {
        let tools = registry(vec![custom("probe", Kind::Probe(Arc::default()))]);
        let r = rig_with(
            "changectx",
            vec![Script::Events(one_tool(&[], "probe", json!({"summary": "wants a refund"}))), Script::Events(text(&["ok"]))],
            tools,
        );
        r.prompt("go").await;
        assert_eq!(r.service.instructions().unwrap(), "Brand new context");
        assert_eq!(r.service.call_notes(), "Context handoff summary: wants a refund");
    }

    // ---- request shape and prompt caching -------------------------------------------------------------------------------

    #[tokio::test]
    async fn puts_the_system_prompt_in_a_cached_block_and_sends_tools_and_effort() {
        let r = rig("shape", vec![Script::Events(text(&["Hi"]))]);
        r.prompt("hello").await;
        let req = &r.requests()[0];
        assert_eq!(req.instructions, json!([{"type": "text", "text": "Default prompt", "cache_control": {"type": "ephemeral"}}]));
        assert_eq!(req.effort.as_deref(), Some("low"));
        assert_eq!(req.tool_choice, ToolChoice::Auto);
        let names: Vec<&str> = req.tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, r.service.0.tools.names());
        assert!(req.tools.iter().all(|t| t.get("input_schema").is_some() && t.get("parameters").is_none()));
    }

    #[tokio::test]
    async fn omits_tools_when_the_registry_is_empty() {
        let r = rig_with("notools", vec![Script::Events(text(&["Hi"]))], Arc::new(ToolRegistry::new()));
        r.prompt("hello").await;
        assert!(r.requests()[0].tools.is_empty());
    }

    #[tokio::test]
    async fn sends_an_identical_cached_first_block_for_two_calls_with_call_details_in_an_uncached_second() {
        let (a, b) = (rig("cache-a", vec![Script::Events(text(&["Hi"]))]), rig("cache-b", vec![Script::Events(text(&["Hi"]))]));
        event(&a, CallEvent::Setup { setup: json!({"type": "setup", "callSid": "CA1"}), parameters: json!({}) }).await;
        event(&b, CallEvent::Setup { setup: json!({"type": "setup", "callSid": "CA2"}), parameters: json!({}) }).await;
        a.prompt("hello").await;
        b.prompt("hello").await;
        let (ia, ib) = (a.requests()[0].instructions.clone(), b.requests()[0].instructions.clone());
        assert_eq!(ia[0], ib[0]);
        assert_eq!(ia[0]["cache_control"], json!({"type": "ephemeral"}));
        assert_ne!(ia[1], ib[1]);
        assert!(ia[1]["text"].as_str().unwrap().contains("CA1"));
        assert!(ia[1].get("cache_control").is_none());
    }

    #[tokio::test]
    async fn sends_one_block_when_nothing_per_call_was_added_and_joins_additions_with_a_blank_line() {
        let r = rig("blocks", vec![Script::Events(text(&["a"])), Script::Events(text(&["b"]))]);
        r.prompt("one").await;
        assert_eq!(r.requests()[0].instructions.as_array().unwrap().len(), 1);
        event(&r, CallEvent::Status(json!({"s": 1}))).await;
        event(&r, CallEvent::Status(json!({"s": 2}))).await;
        r.prompt("two").await;
        assert_eq!(r.requests()[1].instructions[1]["text"], "{\"s\":1}\n\n{\"s\":2}");
    }

    // ---- AnthropicResponseService.stream.test.ts ------------------------------------------------------------------------

    #[tokio::test]
    async fn streams_tokens_ends_with_exactly_one_last_and_sends_earlier_turns_on_the_next_request() {
        let r = rig("plain", vec![Script::Events(text(&["Hello", " there"])), Script::Events(text(&["Again"]))]);
        r.prompt("hi").await;
        assert_eq!(r.tokens(), ["Hello", " there"]);
        assert_eq!(r.lasts(), 1);
        r.prompt("more").await;
        let history = r.requests()[1].history.clone();
        assert_eq!(roles(&history), ["user", "assistant", "user"]);
        assert_eq!(history[1]["content"], json!([{"type": "text", "text": "Hello there"}]));
    }

    #[tokio::test]
    async fn a_terminal_tool_makes_one_request_and_last_follows_the_tool_result() {
        let r = rig("terminal", vec![Script::Events(one_tool(&["Bye."], "end-call", json!({"conversationSummary": "x"})))]);
        r.prompt("bye").await;
        assert_eq!(r.requests().len(), 1);
        let order: Vec<String> = r.order.lock().unwrap().iter().map(|(t, l)| if *l { "<last>".into() } else { t.clone() }).collect();
        assert_eq!(order, ["Bye.", "<tool>", "<last>"]);
        assert_eq!(roles(&r.service.history()), ["user", "assistant", "user"]);
    }

    #[tokio::test]
    async fn a_spoken_outcome_makes_no_follow_up_and_keeps_the_tool_result() {
        let r = rig("spoken", vec![Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "1"})))]);
        r.answer_with(|_| Some(ActionOutcome { spoken: Some(true), ..ActionOutcome::new(true, false) }));
        r.prompt("go").await;
        assert_eq!(r.requests().len(), 1);
        assert_eq!(r.lasts(), 1);
        assert_eq!(last_content(&r.service.history())[0]["type"], "tool_result");
    }

    #[tokio::test]
    async fn a_non_terminal_tool_gets_a_follow_up_with_matching_tool_use_and_tool_result_ids() {
        let r = rig("followup", vec![Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "1"}))), Script::Events(text(&["Sent."]))]);
        r.prompt("go").await;
        let second = &r.requests()[1].history;
        assert_eq!(roles(second), ["user", "assistant", "user"]);
        assert_eq!(second[1]["content"][0]["id"], "tu_1");
        let result = &second[2]["content"][0];
        assert_eq!((result["type"].as_str(), result["tool_use_id"].as_str()), (Some("tool_result"), Some("tu_1")));
        assert!(result.get("is_error").is_none());
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn tells_the_model_the_truth_when_the_transport_dropped_the_action_or_adds_its_detail() {
        let r = rig("dropped", vec![Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "1"}))), Script::Events(text(&["ok"]))]);
        r.answer_with(|_| Some(ActionOutcome { detail: Some("not supported".into()), ..ActionOutcome::new(false, false) }));
        r.prompt("go").await;
        let content: Value = serde_json::from_str(r.requests()[1].history[2]["content"][0]["content"].as_str().unwrap()).unwrap();
        assert_eq!((content["success"].clone(), content["message"].clone()), (json!(false), json!("not supported")));
        let r = rig("detail", vec![Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "1"}))), Script::Events(text(&["ok"]))]);
        r.answer_with(|_| Some(ActionOutcome { detail: Some("Sent as 1".into()), ..ActionOutcome::new(true, false) }));
        r.prompt("go").await;
        let content: Value = serde_json::from_str(r.requests()[1].history[2]["content"][0]["content"].as_str().unwrap()).unwrap();
        assert!(content["message"].as_str().unwrap().ends_with(". Sent as 1"));
    }

    #[tokio::test]
    async fn answers_an_unknown_tool_and_a_throwing_handler_with_is_error_keeping_the_history_valid() {
        let tools = registry(vec![custom("boom", Kind::Boom)]);
        let uses = [("tu_1", "nope", json!({})), ("tu_2", "boom", json!({}))];
        let r = rig_with("iserror", vec![Script::Events(tool_turn(&[], &uses)), Script::Events(text(&["ok"]))], tools);
        r.prompt("go").await;
        let results = last_content(&r.requests()[1].history[..3]);
        assert_eq!((results[0]["content"].as_str(), results[0]["is_error"].as_bool()), (Some("Unknown tool: nope"), Some(true)));
        assert_eq!((results[1]["content"].as_str(), results[1]["is_error"].as_bool()), (Some("Tool failed: boom"), Some(true)));
    }

    #[tokio::test]
    async fn runs_parallel_tool_use_blocks_together_and_answers_them_in_one_user_message() {
        let uses = [("tu_1", "send-dtmf", json!({"digits": "1"})), ("tu_2", "send-dtmf", json!({"digits": "2"}))];
        let r = rig("parallel", vec![Script::Events(tool_turn(&[], &uses)), Script::Events(text(&["ok"]))]);
        r.prompt("go").await;
        assert_eq!(r.requests().len(), 2);
        let second = &r.requests()[1].history;
        assert_eq!(roles(second), ["user", "assistant", "user"]);
        let ids: Vec<&str> = second[2]["content"].as_array().unwrap().iter().map(|b| b["tool_use_id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["tu_1", "tu_2"]);
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn sends_a_single_last_after_chained_tool_rounds() {
        let r = rig(
            "chain",
            vec![
                Script::Events(one_tool(&["One."], "send-dtmf", json!({"digits": "1"}))),
                Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "2"}))),
                Script::Events(text(&["Done."])),
            ],
        );
        r.prompt("go").await;
        assert_eq!(r.requests().len(), 3);
        assert_eq!(r.lasts(), 1);
        assert_eq!(r.order.lock().unwrap().last().unwrap(), &(String::new(), true));
        assert_eq!(r.tokens(), ["One.", " Done."]);
    }

    #[tokio::test]
    async fn sends_one_last_when_a_follow_up_request_fails() {
        let r =
            rig("followfail", vec![Script::Events(one_tool(&[], "send-dtmf", json!({"digits": "1"}))), Script::StartError("overloaded")]);
        let result = r.start_prompt("go").await.unwrap();
        assert!(result.is_err());
        assert_eq!((r.lasts(), r.errors.lock().unwrap().clone()), (1, vec!["overloaded".to_string()]));
    }

    // ---- farewell after a terminal tool ---------------------------------------------------------------------------------

    #[tokio::test]
    async fn asks_for_a_farewell_with_tools_disabled_when_nothing_was_said_and_ends_after_it() {
        let r = rig(
            "farewell",
            vec![Script::Events(one_tool(&[], "end-call", json!({"conversationSummary": "x"}))), Script::Events(text(&["Goodbye."]))],
        );
        r.prompt("bye").await;
        let requests = r.requests();
        assert_eq!((requests.len(), requests[1].tool_choice.clone()), (2, ToolChoice::None));
        assert_eq!(requests[0].tool_choice, ToolChoice::Auto);
        assert_eq!((r.tokens(), r.lasts()), (vec!["Goodbye.".to_string()], 1));
    }

    #[tokio::test]
    async fn makes_no_farewell_when_the_model_spoke_before_the_tool_or_an_earlier_round_did() {
        let r = rig("spokebefore", vec![Script::Events(one_tool(&["Bye."], "end-call", json!({"conversationSummary": "x"})))]);
        r.prompt("bye").await;
        assert_eq!((r.requests().len(), r.lasts()), (1, 1));
        let r = rig(
            "earlierround",
            vec![
                Script::Events(one_tool(&["Checking."], "send-dtmf", json!({"digits": "1"}))),
                Script::Events(one_tool(&[], "end-call", json!({"conversationSummary": "x"}))),
            ],
        );
        r.prompt("go").await;
        assert_eq!((r.requests().len(), r.lasts()), (2, 1));
    }

    #[tokio::test]
    async fn a_spoken_outcome_gets_no_farewell_even_when_nothing_was_said() {
        let r = rig("spokenfarewell", vec![Script::Events(one_tool(&[], "end-call", json!({"conversationSummary": "x"})))]);
        r.answer_with(|_| Some(ActionOutcome { spoken: Some(true), ..ActionOutcome::new(true, true) }));
        r.prompt("bye").await;
        assert_eq!((r.requests().len(), r.lasts()), (1, 1));
    }

    #[tokio::test]
    async fn sends_one_last_when_the_farewell_fails_and_ends_after_it_even_if_it_returns_tool_use() {
        let r = rig(
            "farewellfail",
            vec![Script::Events(one_tool(&[], "end-call", json!({"conversationSummary": "x"}))), Script::StartError("down")],
        );
        assert!(r.start_prompt("bye").await.unwrap().is_err());
        assert_eq!(r.lasts(), 1);
        let r = rig(
            "farewelltool",
            vec![
                Script::Events(one_tool(&[], "end-call", json!({"conversationSummary": "x"}))),
                Script::Events(one_tool(&["Bye."], "send-dtmf", json!({"digits": "1"}))),
            ],
        );
        r.prompt("bye").await;
        assert_eq!((r.requests().len(), r.lasts()), (2, 1));
    }

    // ---- cancel-previous --------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn aborts_the_first_stream_records_what_it_spoke_then_the_new_prompt() {
        let (tx, first) = held();
        let r = rig("cancel", vec![first, Script::Events(text(&["Two"]))]);
        let one = r.start_prompt("one");
        tx.send(Ok(TurnEvent::TextDelta("Hel".into()))).unwrap();
        r.until("the first token", |r| r.tokens() == ["Hel"]).await;
        r.prompt("two").await;
        one.await.unwrap().unwrap();
        let history = r.service.history();
        assert_eq!(roles(&history), ["user", "assistant", "user", "assistant"]);
        assert_eq!(history[1]["content"], "Hel");
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn does_not_request_while_an_earlier_turns_tools_run_and_merges_the_new_prompt_after_the_results() {
        let (open, tools) = slow_tool();
        let r = rig_with("slowprompt", vec![Script::Events(one_tool(&[], "slow", json!({}))), Script::Events(text(&["Two"]))], tools);
        let one = r.start_prompt("one");
        r.until("the first request", |r| r.requests().len() == 1).await;
        r.until("the tool_use recorded", |r| r.service.history().len() == 2).await;
        let two = r.start_prompt("two");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(r.requests().len(), 1, "the newer prompt waits for the tool");
        open.send(()).unwrap();
        one.await.unwrap().unwrap();
        two.await.unwrap().unwrap();
        let requests = r.requests();
        assert_eq!(requests.len(), 2);
        let content = last_content(&requests[1].history);
        assert_eq!((content[0]["type"].as_str(), content[1]["text"].as_str()), (Some("tool_result"), Some("two")));
        assert_eq!(roles(&requests[1].history), ["user", "assistant", "user"]);
    }

    // ---- interrupt --------------------------------------------------------------------------------------------------------

    async fn interrupted_with(tag: &str, heard: Option<&str>) -> Rig {
        let (tx, first) = held();
        let r = rig(tag, vec![first]);
        let one = r.start_prompt("hello");
        tx.send(Ok(TurnEvent::TextDelta("Hello there".into()))).unwrap();
        r.until("the token", |r| r.tokens() == ["Hello there"]).await;
        r.interrupt(heard);
        one.await.unwrap().unwrap();
        r
    }

    #[tokio::test]
    async fn records_what_the_caller_heard_not_what_was_streamed() {
        let r = interrupted_with("heard", Some("Hello")).await;
        assert_eq!(r.service.history()[1], json!({"role": "assistant", "content": "Hello"}));
    }

    #[tokio::test]
    async fn records_no_assistant_turn_when_the_caller_heard_nothing_and_falls_back_to_what_streamed() {
        let r = interrupted_with("heardnone", Some("")).await;
        assert_eq!(roles(&r.service.history()), ["user"]);
        let r = interrupted_with("heardunknown", None).await;
        assert_eq!(r.service.history()[1], json!({"role": "assistant", "content": "Hello there"}));
    }

    #[tokio::test]
    async fn sends_no_last_for_an_interrupted_turn() {
        let r = interrupted_with("nolast", Some("Hello")).await;
        assert_eq!(r.lasts(), 0);
    }

    #[tokio::test]
    async fn lets_a_barge_in_during_a_tool_finish_and_record_it_skipping_the_follow_up() {
        let (open, tools) = slow_tool();
        let r = rig_with("bargetool", vec![Script::Events(one_tool(&["Checking."], "slow", json!({})))], tools);
        let one = r.start_prompt("go");
        r.until("the filler", |r| r.tokens() == ["Checking."]).await;
        r.until("the tool_use recorded", |r| r.service.history().len() == 2).await;
        r.interrupt(Some("Checking."));
        open.send(()).unwrap();
        one.await.unwrap().unwrap();
        assert_eq!(r.requests().len(), 1);
        let history = r.service.history();
        assert_eq!(roles(&history), ["user", "assistant", "user"]);
        assert_eq!(history[2]["content"][0]["type"], "tool_result");
    }

    // ---- context reset by a tool ----------------------------------------------------------------------------------------

    #[tokio::test]
    async fn keeps_the_history_valid_when_a_tool_clears_it() {
        let tools = registry(vec![custom("probe", Kind::Probe(Arc::default()))]);
        let r = rig_with(
            "reset",
            vec![Script::Events(one_tool(&[], "probe", json!({"summary": "wants a refund"}))), Script::Events(text(&["ok"]))],
            tools,
        );
        r.prompt("go").await;
        let first = r.requests()[1].history[0].clone();
        assert_eq!(roles(&r.requests()[1].history), ["user"]);
        assert!(first["content"].as_str().unwrap().starts_with("Tool results: {"));
        assert_eq!(roles(&r.service.history()), ["user", "assistant"]);
    }

    // ---- filler spacing across requests -------------------------------------------------------------------------------------

    async fn filler_then(tag: &str, filler: &str, reply: &str) -> Vec<String> {
        let r = rig(tag, vec![Script::Events(one_tool(&[filler], "send-dtmf", json!({"digits": "1"}))), Script::Events(text(&[reply]))]);
        r.prompt("go").await;
        r.tokens()
    }

    #[tokio::test]
    async fn adds_a_space_between_a_filler_and_the_follow_up_reply_only_when_needed() {
        assert_eq!(filler_then("sp1", "Let me check.", "Done").await, ["Let me check.", " Done"]);
        assert_eq!(filler_then("sp2", "Let me check. ", "Done").await, ["Let me check. ", "Done"]);
        assert_eq!(filler_then("sp3", "Let me check.", " Done").await, ["Let me check.", " Done"]);
    }

    #[tokio::test]
    async fn leaves_the_first_request_alone_and_records_the_spaced_token_in_an_interrupted_partial_turn() {
        let (tx, second) = held();
        let r = rig("sp4", vec![Script::Events(one_tool(&["Hold on."], "send-dtmf", json!({"digits": "1"}))), second]);
        let one = r.start_prompt("go");
        r.until("the second request", |r| r.requests().len() == 2).await;
        tx.send(Ok(TurnEvent::TextDelta("Done".into()))).unwrap();
        r.until("the spaced token", |r| r.tokens() == ["Hold on.", " Done"]).await;
        r.interrupt(None);
        one.await.unwrap().unwrap();
        assert_eq!(r.service.history().last().unwrap()["content"], " Done");
    }

    // ---- errors -------------------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn reports_a_stream_error_to_the_handler_and_fails_the_turn_without_a_last() {
        let items = vec![Ok(TurnEvent::TextDelta("Hi".into())), Err(LlmError::Provider("boom".into()))];
        let r = rig("streamerr", vec![Script::Events(items)]);
        assert!(r.start_prompt("go").await.unwrap().is_err());
        assert_eq!((r.errors.lock().unwrap().clone(), r.lasts()), (vec!["boom".to_string()], 0));
        // The text spoken so far stays unrecorded until the next prompt records it.
        assert_eq!(roles(&r.service.history()), ["user"]);
    }
}
