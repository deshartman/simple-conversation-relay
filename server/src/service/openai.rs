//! The OpenAI turn loop (`OpenAIResponseService` in Node). It owns the conversation (`inputMessages`, never
//! `previous_response_id`), decides when to speak and what to record on a barge-in, runs the tool loop, and depends on the
//! wire only through `LlmProvider` and `TurnEvent`.
//!
//! The rules are Node's, recorded and kept:
//! - Each prompt claims the next *generation*; a stream of an older generation is abandoned (here: cancelled), so two prompts
//!   close together never interleave on the wire.
//! - On an interrupt only what the caller *heard* is recorded; a partial tool call is never executed or recorded.
//! - A tool's `function_call` + `function_call_output` pair is spliced in where the call began; a tool that reset the history
//!   (`change-context`) starts the new history with its pair (the *epoch* guard).
//! - Each completed function call gets its own follow-up request (parallel calls give several), unless the transport says the
//!   tool ended the call or already spoke its answer; a terminal tool with nothing said gets a farewell (`tool_choice: none`).
//! - A turn sends one `last: true`, from the stream that finishes it. An error, an interrupt or a newer prompt sends none.
//! - Closing the socket stops nothing: the turn and its tools run on (a late tool is still recorded and may still speak).
use super::common::setup_message;
use super::provider::{LlmError, LlmProvider, ToolChoice, TurnEvent, TurnRequest, TurnStream};
use super::{CallEvent, EventDone, OutputSink, Service, ServiceError, ServiceOutput};
use crate::assets::ContextStore;
use crate::js::{is_js_whitespace, js_trim, random_uuid, truthy};
use crate::relay::action::{ActionOutcome, CallAction};
use crate::tools::{ToolCtx, ToolHost, ToolRegistry};
use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type Barrier = Shared<BoxFuture<'static, ()>>;

pub struct OpenAiService(Arc<Inner>);

struct Inner {
    provider: Arc<dyn LlmProvider>,
    contexts: Arc<ContextStore>,
    tools: Arc<ToolRegistry>,
    /// Sent as `reasoning.effort` only when set; non-reasoning models reject it.
    effort: Option<String>,
    sink: Mutex<Option<OutputSink>>,
    state: Mutex<State>,
}

struct State {
    /// None until loaded: on setup (default or contextKey), or on first use.
    instructions: Option<String>,
    /// The Responses `input` items.
    input: Vec<Value>,
    generation: u64,
    /// Bumped wherever `input` is replaced, so a tool that outlives a history reset knows its pair no longer belongs.
    epoch: u64,
    interrupted: bool,
    /// Every token spoken by the stream in flight.
    spoken: String,
    /// Generation of the stream whose text is not yet recorded.
    streaming_generation: Option<u64>,
    /// Assistant text already recorded this turn (a turn can span several streams).
    recorded_this_turn: String,
    /// Everything spoken this turn, to keep streams from running together.
    emitted_this_turn: String,
    /// The callSid once `setup` arrives; `/conversation` has no setup, so a unique id until then.
    session_id: String,
    /// Cancels the streams of the turn in flight (never its tools).
    turn_cancel: CancellationToken,
    /// Resolves when the setup, status and context events received so far have finished, so a prompt reads the prompt they
    /// built (Node ran them concurrently and could race; the transport never sends a prompt that close to setup).
    barrier: Option<Barrier>,
}

impl State {
    fn record_assistant(&mut self, text: &str) {
        if js_trim(text).is_empty() {
            return;
        }
        self.input.push(json!({"role": "assistant", "content": text}));
        self.recorded_this_turn.push_str(text);
    }

    /// Record the partial assistant turn of the stream in flight now, so a prompt that follows cannot be pushed ahead of
    /// it. The stream loop then records nothing.
    fn abort_active_stream(&mut self, heard: Option<&str>) {
        if self.streaming_generation.take().is_none() {
            return;
        }
        let spoken = std::mem::take(&mut self.spoken);
        let mut text = heard.map(str::to_string).unwrap_or(spoken);
        // There is no `last: true` between pre-tool text and its follow-up, so `heard` can start with text already recorded.
        if heard.is_some() && !self.recorded_this_turn.is_empty() && text.starts_with(&self.recorded_this_turn) {
            text = js_trim(&text[self.recorded_this_turn.len()..]).to_string();
        }
        self.record_assistant(&text);
    }
}

/// One function call the model made.
struct ToolCall {
    id: String,
    call_id: String,
    name: String,
    args: String,
}

impl OpenAiService {
    pub fn new(provider: Arc<dyn LlmProvider>, contexts: Arc<ContextStore>, tools: Arc<ToolRegistry>, effort: Option<String>) -> Self {
        Self(Arc::new(Inner {
            provider,
            contexts,
            tools,
            effort,
            sink: Mutex::new(None),
            state: Mutex::new(State {
                instructions: None,
                input: vec![],
                generation: 0,
                epoch: 0,
                interrupted: false,
                spoken: String::new(),
                streaming_generation: None,
                recorded_this_turn: String::new(),
                emitted_this_turn: String::new(),
                session_id: random_uuid(),
                turn_cancel: CancellationToken::new(),
                barrier: None,
            }),
        }))
    }

    /// The conversation so far (tests).
    pub fn history(&self) -> Vec<Value> {
        self.0.state.lock().unwrap().input.clone()
    }

    pub fn instructions(&self) -> Option<String> {
        self.0.state.lock().unwrap().instructions.clone()
    }
}

fn is_non_space_at_end(s: &str) -> bool {
    s.chars().next_back().is_some_and(|c| !is_js_whitespace(c))
}

fn is_non_space_at_start(s: &str) -> bool {
    s.chars().next().is_some_and(|c| !is_js_whitespace(c))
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

    /// Append to the instructions. A failure is logged, not raised.
    async fn insert_system_message(&self, message: &str) {
        match self.load_instructions().await {
            Ok(current) => self.state.lock().unwrap().instructions = Some(format!("{current}\n\n{message}")),
            Err(e) => tracing::error!(target: "OpenAIResponseService", "Error inserting message: {e}"),
        }
    }

    fn update_context(&self, context: String) -> Result<(), String> {
        if context.is_empty() {
            return Err("Context must be a non-empty string".into());
        }
        let mut st = self.state.lock().unwrap();
        tracing::info!(target: "OpenAIResponseService", "Updated context ({} characters)", context.encode_utf16().count());
        st.instructions = Some(context);
        st.input.clear();
        st.epoch += 1;
        Ok(())
    }

    async fn handle_setup(&self, setup: Value, parameters: Value) {
        // Per-call context selection. Without this the active context is global, so an outbound campaign prompt would also be
        // served to inbound callers.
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
                    tracing::info!(target: "OpenAIResponseService", "Using context '{key}' for this call");
                }
                None => {
                    tracing::error!(target: "OpenAIResponseService", "contextKey '{key}' not found - falling back to the default context")
                }
            }
        }
        self.insert_system_message(&setup_message(&setup, &parameters)).await;
    }

    /// The synchronous half of a prompt, run in event order: claim the next generation, record what the superseded stream
    /// said, and add the prompt to the history.
    fn begin_prompt(&self, text: &str) -> (u64, CancellationToken, Option<Barrier>) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        let generation = st.generation;
        st.abort_active_stream(None);
        st.recorded_this_turn.clear();
        st.emitted_this_turn.clear();
        st.interrupted = false;
        st.input.push(json!({"role": "user", "content": text}));
        let token = CancellationToken::new();
        // The newer prompt supersedes whatever is in flight: its streams stop (its tools do not).
        std::mem::replace(&mut st.turn_cancel, token.clone()).cancel();
        (generation, token, st.barrier.clone())
    }

    fn interrupt(&self, heard: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        st.interrupted = true;
        st.abort_active_stream(heard);
        st.turn_cancel.cancel();
    }

    /// Open a stream, giving up quietly when the turn is cancelled meanwhile.
    async fn open(&self, request: TurnRequest, cancel: &CancellationToken) -> Result<Option<TurnStream>, String> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            started = self.provider.start_turn(request, cancel.clone()) => match started {
                Ok(stream) => Ok(Some(stream)),
                Err(LlmError::Cancelled) => Ok(None),
                Err(e) => Err(e.to_string()),
            },
        }
    }

    fn request(&self, instructions: String, tool_choice: ToolChoice) -> TurnRequest {
        TurnRequest {
            history: self.state.lock().unwrap().input.clone(),
            instructions: Value::String(instructions),
            tools: self.tools.list_for_openai(),
            tool_choice,
            effort: self.effort.clone(),
        }
    }

    /// What `generateResponse` does after its synchronous half.
    async fn run_turn(self: Arc<Self>, generation: u64, cancel: CancellationToken, barrier: Option<Barrier>) -> Result<(), ServiceError> {
        if let Some(barrier) = barrier {
            barrier.await;
        }
        let outcome: Result<(), String> = async {
            let instructions = self.load_instructions().await?;
            let request = self.request(instructions, ToolChoice::Auto);
            match self.open(request, &cancel).await? {
                Some(stream) => self.clone().process_stream(stream, generation, cancel).await,
                None => Ok(()),
            }
        }
        .await;
        match outcome {
            Ok(()) => Ok(()),
            Err(message) => {
                self.emit(ServiceOutput::Error(message.clone()));
                Err(ServiceError::Other(message))
            }
        }
    }

    /// Consume one stream. `Err` is a stream or request that failed; text spoken so far stays unrecorded until the next
    /// prompt records it, as in Node.
    fn process_stream(
        self: Arc<Self>,
        mut stream: TurnStream,
        generation: u64,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<(), String>> {
        async move {
            // A function call has begun and its arguments are not done.
            let mut tool_pending = false;
            // The follow-up stream sends the turn's `last: true`; this one must not.
            let mut followed_up = false;
            {
                let mut st = self.state.lock().unwrap();
                if generation == st.generation && !st.interrupted {
                    st.spoken.clear();
                    st.streaming_generation = Some(generation);
                }
            }
            loop {
                let item = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    item = stream.next() => item,
                };
                let Some(item) = item else { break };
                let event = item.map_err(|e| e.to_string())?;
                {
                    let st = self.state.lock().unwrap();
                    if st.interrupted {
                        break;
                    }
                    // A newer prompt has arrived; this stream's output is stale and must not reach the wire alongside it.
                    if generation != st.generation {
                        tracing::info!(target: "OpenAIResponseService", "Abandoning superseded stream (generation {generation}, current {})", st.generation);
                        break;
                    }
                }
                match event {
                    TurnEvent::TextDelta(delta) => {
                        let token = {
                            let mut st = self.state.lock().unwrap();
                            // A follow-up stream continues the filler without a space ("let me check.Here's..."); add one.
                            let token = if st.spoken.is_empty() && is_non_space_at_end(&st.emitted_this_turn) && is_non_space_at_start(&delta) {
                                format!(" {delta}")
                            } else {
                                delta
                            };
                            st.spoken.push_str(&token);
                            st.emitted_this_turn.push_str(&token);
                            token
                        };
                        self.emit(ServiceOutput::Content { token, last: false });
                    }
                    TurnEvent::ToolCallStarted { .. } => tool_pending = true,
                    TurnEvent::ToolArgsDelta { .. } => {}
                    TurnEvent::ToolCallDone { id: call_id, item_id, name, args } => {
                        if !tool_pending {
                            continue;
                        }
                        let call = ToolCall { id: item_id.unwrap_or_else(|| "unknown".into()), call_id, name, args };
                        match self.handle_tool_call(&call, generation, &cancel).await {
                            ToolStep::Followed => {
                                followed_up = true;
                                tool_pending = false;
                            }
                            ToolStep::Continue => tool_pending = false,
                            // Interrupted or superseded while the tool ran; the next event ends the loop anyway.
                            ToolStep::Stop => break,
                        }
                    }
                    TurnEvent::Completed { .. } => {
                        if !tool_pending && !followed_up {
                            self.emit(ServiceOutput::Content { token: String::new(), last: true });
                        }
                    }
                }
            }
            // Ran to completion, not interrupted or superseded (those record the partial turn themselves).
            let mut st = self.state.lock().unwrap();
            if st.streaming_generation == Some(generation) {
                st.streaming_generation = None;
                let spoken = std::mem::take(&mut st.spoken);
                st.record_assistant(&spoken);
            }
            Ok(())
        }
        .boxed()
    }

    /// One completed function call: run the tool, record the pair, and decide whether the model gets to speak again.
    async fn handle_tool_call(self: &Arc<Self>, call: &ToolCall, generation: u64, cancel: &CancellationToken) -> ToolStep {
        // Text spoken before the call precedes it in history.
        let (results_at, epoch) = {
            let mut st = self.state.lock().unwrap();
            if st.streaming_generation == Some(generation) {
                let spoken = std::mem::take(&mut st.spoken);
                st.record_assistant(&spoken);
            }
            (st.input.len(), st.epoch)
        };
        let Some((output, outcome)) = self.execute_tool_call(call).await else {
            tracing::error!(target: "OpenAIResponseService", "Tool execution returned null");
            return ToolStep::Continue;
        };
        let (is_spoken, is_terminal, farewell) = {
            let mut st = self.state.lock().unwrap();
            // A newer prompt may land while the tool runs; the pair belongs here, before it. A tool that reset the history
            // starts the new history with its pair, so the follow-up knows what just happened.
            let at = if epoch == st.epoch { results_at.min(st.input.len()) } else { 0 };
            let pair = [
                json!({"type": "function_call", "id": call.id, "call_id": call.call_id, "name": call.name, "arguments": call.args}),
                json!({"type": "function_call_output", "call_id": call.call_id, "output": Value::Object(output).to_string()}),
            ];
            st.input.splice(at..at, pair);
            let is_spoken = outcome.as_ref().is_some_and(|o| o.spoken == Some(true));
            let is_terminal = outcome.as_ref().is_some_and(|o| o.terminal);
            // A tool that ends the call is terminal. If the model already spoke this turn, a follow-up would make it deliver
            // a second farewell, so none is generated. If nothing was said, the caller would be cut off in silence, so the
            // follow-up is the farewell (words only). Either way the turn sends exactly one `last: true`, because the session
            // defers the terminal frame until it: without a farewell the outer `completed` sends it, with one the farewell
            // stream does.
            (is_spoken, is_terminal, is_terminal && !is_spoken && js_trim(&st.emitted_this_turn).is_empty())
        };
        if (is_terminal || is_spoken) && !farewell {
            tracing::info!(target: "OpenAIResponseService", "Tool '{}' is terminal or already spoken - skipping follow-up generation", call.name);
            return ToolStep::Continue;
        }
        if self.is_stale(generation) {
            tracing::info!(target: "OpenAIResponseService", "Turn superseded during tool '{}' - skipping follow-up generation", call.name);
            return ToolStep::Continue;
        }
        if farewell {
            tracing::info!(target: "OpenAIResponseService", "Tool '{}' is terminal and nothing was said - generating a farewell", call.name);
        }
        // Nested stream and the 20 s LLM idle timeout: while this follow-up runs, the outer stream is not polled. That is safe
        // with no extra code: the crate checks the idle deadline only when the stream is polled, and measures it from the last
        // chunk it read, so a parked stream whose server has already sent the rest (it does, straight after the call's
        // `arguments.done`) is read to its end afterwards from the socket buffer, with no error. Only real server silence of
        // 20 s or more fails it. Pinned by `openai_outer_stream_parked_through_a_slow_tool_follow_up_does_not_time_out`.
        let follow_up = async {
            let instructions = self.load_instructions().await?;
            if self.is_stale(generation) {
                return Ok(ToolStep::Stop);
            }
            let request = self.request(instructions, if farewell { ToolChoice::None } else { ToolChoice::Auto });
            if let Some(stream) = self.open(request, cancel).await? {
                self.clone().process_stream(stream, generation, cancel.clone()).await?;
            }
            // Only after it finished: if it failed, it never sent its `last: true`, so the outer completion must.
            Ok::<_, String>(ToolStep::Followed)
        }
        .await;
        match follow_up {
            Ok(step) => step,
            Err(e) => {
                tracing::error!(target: "OpenAIResponseService", "Error executing tool {}: {e}", call.name);
                ToolStep::Continue
            }
        }
    }

    /// Run a tool by name. `None` when it is unknown, its arguments are not JSON, or it threw. Otherwise what the model is to
    /// see (the result as the model reads it, corrected by what the transport really did) and the transport's answer.
    async fn execute_tool_call(self: &Arc<Self>, call: &ToolCall) -> Option<(Map<String, Value>, Option<ActionOutcome>)> {
        let Some(tool) = self.tools.get(&call.name) else {
            tracing::error!(target: "OpenAIResponseService", "Unknown tool: {}", call.name);
            return None;
        };
        let args: Value = match serde_json::from_str(&call.args) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(target: "OpenAIResponseService", "Tool call failed: {} with arguments: {} - {e}", call.name, call.args);
                return None;
            }
        };
        // Tell the session before running, so its `last` text can wait for the tool.
        let (done_tx, done_rx) = oneshot::channel();
        self.emit(ServiceOutput::ToolCallStart { done: done_rx });
        let ctx = ToolCtx { session_id: self.state.lock().unwrap().session_id.clone(), host: self.clone() };
        let output = match tool.call(args, &ctx).await {
            Ok(output) => output,
            Err(e) => {
                tracing::error!(target: "OpenAIResponseService", "Tool call failed: {} with arguments: {} - {e}", call.name, call.args);
                return None;
            }
        };
        // The transport applies the action and answers with what it really did. No answer (nobody is listening) is no outcome.
        let (reply, answer) = oneshot::channel();
        self.emit(ServiceOutput::ToolResult { tool_type: call.name.clone(), data: output.result.clone(), reply });
        let outcome = match answer.await {
            Ok(outcome) => outcome,
            // The socket closed first. In Node the action's frame then fails to send, which throws inside the tool call: no
            // result is recorded and no follow-up is made (`openai_close_during_tool`). Actions that send nothing carry on.
            Err(_) if sends_a_frame(output.result.action.as_ref()) => {
                tracing::error!(target: "OpenAIResponseService", "Tool call failed: {} - the call is gone", call.name);
                return None;
            }
            Err(_) => None,
        };
        let _ = done_tx.send(());
        let mut json = output.json;
        // The model sees what actually happened to the call, not what the tool hoped would happen (an unsupported language
        // dropped, say).
        if let Some(o) = &outcome {
            if !o.applied {
                json.insert("success".into(), Value::Bool(false));
                json.insert("message".into(), Value::String(o.detail.clone().unwrap_or_else(|| "The call could not do that".into())));
            } else if let Some(detail) = o.detail.as_deref().filter(|d| !d.is_empty()) {
                let message = json.get("message").and_then(Value::as_str).unwrap_or_default();
                json.insert("message".into(), Value::String(format!("{message}. {detail}")));
            }
        }
        Some((json, outcome))
    }
}

/// Whether applying the action writes a frame to the socket at once (an end frame waits for the farewell).
fn sends_a_frame(action: Option<&CallAction>) -> bool {
    matches!(action, Some(CallAction::Say { .. } | CallAction::SendDigits { .. } | CallAction::Play { .. } | CallAction::Language { .. }))
}

enum ToolStep {
    /// The tool ran and its follow-up stream finished.
    Followed,
    /// The tool ran; no follow-up (or it failed).
    Continue,
    /// The turn went stale; stop reading.
    Stop,
}

#[async_trait]
impl ToolHost for Inner {
    async fn change_context(&self, context: String, handoff_summary: String) -> Result<(), String> {
        self.update_context(context)?;
        self.insert_system_message(&format!("Context handoff summary: {handoff_summary}")).await;
        Ok(())
    }
}

impl Service for OpenAiService {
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
                let (generation, cancel, barrier) = inner.begin_prompt(&text);
                Some(tokio::spawn(inner.run_turn(generation, cancel, barrier)))
            }
            CallEvent::Dtmf { digit } => {
                // The model is not told about key presses.
                tracing::info!(target: "OpenAIResponseService", "DTMF '{digit}' ignored");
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
    //! Ports of `OpenAIResponseService.test.ts` and `OpenAIResponseService.stream.test.ts`: the SDK mock becomes a scripted
    //! `LlmProvider`, so these cover the loop; the adapter and the wire are covered by `adapters/openai.rs` and the replay.
    use super::*;
    use crate::relay::action::{CallAction, ToolResult};
    use crate::tools::cr;
    use futures_util::stream;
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
        async fn start_turn(&self, req: TurnRequest, _cancel: CancellationToken) -> Result<TurnStream, LlmError> {
            self.requests.lock().unwrap().push(req);
            match self.scripts.lock().unwrap().pop_front().expect("a script for this request") {
                Script::Events(items) => Ok(Box::pin(stream::iter(items))),
                Script::Held(rx) => Ok(Box::pin(stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|i| (i, rx)) }))),
                Script::StartError(m) => Err(LlmError::Provider(m.into())),
            }
        }
    }

    fn text(tokens: &[&str]) -> Vec<Item> {
        tokens.iter().map(|t| Ok(TurnEvent::TextDelta((*t).into()))).chain([completed()]).collect()
    }

    fn completed() -> Item {
        Ok(TurnEvent::Completed { stop: None, raw_assistant: vec![] })
    }

    fn call(name: &str, args: &str) -> Vec<Item> {
        vec![
            Ok(TurnEvent::ToolCallStarted { id: "call_1".into(), name: name.into() }),
            Ok(TurnEvent::ToolCallDone { id: "call_1".into(), item_id: Some("fc_1".into()), name: name.into(), args: args.into() }),
        ]
    }

    fn tool_turn(before: &[&str], name: &str, args: &str) -> Vec<Item> {
        before.iter().map(|t| Ok(TurnEvent::TextDelta((*t).into()))).chain(call(name, args)).chain([completed()]).collect()
    }

    type Answer = Arc<dyn Fn(&ToolResult) -> Option<ActionOutcome> + Send + Sync>;

    struct Rig {
        service: OpenAiService,
        provider: Arc<MockProvider>,
        content: Arc<Mutex<Vec<(String, bool)>>>,
        answer: Arc<Mutex<Answer>>,
    }

    fn temp_assets(tag: &str) -> Arc<ContextStore> {
        let dir = std::env::temp_dir().join(format!("openai-svc-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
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

    fn registry(extra: Vec<Arc<dyn crate::tools::Tool>>) -> Arc<ToolRegistry> {
        Arc::new(cr::tools().into_iter().chain(extra).fold(ToolRegistry::new(), |r, t| r.register(t)))
    }

    fn rig_with(tag: &str, scripts: Vec<Script>, tools: Arc<ToolRegistry>, effort: Option<&str>) -> Rig {
        let provider = Arc::new(MockProvider { scripts: Mutex::new(scripts.into()), requests: Mutex::default() });
        let service = OpenAiService::new(provider.clone(), temp_assets(tag), tools, effort.map(str::to_string));
        let content: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let answer = Arc::new(Mutex::new(transport()));
        let (c, a) = (content.clone(), answer.clone());
        service.create_response_handler(Arc::new(move |output| match output {
            ServiceOutput::Content { token, last } => c.lock().unwrap().push((token, last)),
            ServiceOutput::ToolResult { data, reply, .. } => {
                let answer = a.lock().unwrap().clone();
                let _ = reply.send(answer(&data));
            }
            _ => {}
        }));
        Rig { service, provider, content, answer }
    }

    fn rig(tag: &str, scripts: Vec<Script>) -> Rig {
        rig_with(tag, scripts, registry(vec![]), None)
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
            self.content.lock().unwrap().iter().map(|(t, _)| t.clone()).filter(|t| !t.is_empty()).collect()
        }
        fn lasts(&self) -> usize {
            self.content.lock().unwrap().iter().filter(|(_, last)| *last).count()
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

    fn input_types(history: &[Value]) -> Vec<String> {
        history.iter().map(|m| m["type"].as_str().or(m["role"].as_str()).unwrap().to_string()).collect()
    }

    async fn event(rig: &Rig, e: CallEvent) {
        rig.service.handle_event(e).unwrap().await.unwrap().unwrap();
    }

    // ---- OpenAIResponseService.test.ts: handleEvent (the service owns the prompt) ----------------------------------------

    #[tokio::test]
    async fn appends_the_call_details_on_setup_as_the_transport_used_to() {
        let r = rig("setup", vec![]);
        event(
            &r,
            CallEvent::Setup {
                setup: json!({"type": "setup", "callSid": "CA1", "customParameters": {"a": "b"}}),
                parameters: json!({"requestData": {}}),
            },
        )
        .await;
        let instructions = r.service.instructions().unwrap();
        assert!(instructions.starts_with(
            "Default prompt\n\nThese are all the details of the call: {\n    \"type\": \"setup\",\n    \"callSid\": \"CA1\","
        ));
        assert!(instructions.ends_with(
            "and the parameter data needed to complete your objective: {\n    \"requestData\": {}\n}. Use this to complete your objective"
        ));
    }

    #[tokio::test]
    async fn swaps_to_the_context_key_context_before_adding_call_details() {
        let r = rig("ctxkey", vec![]);
        event(
            &r,
            CallEvent::Setup { setup: json!({"type": "setup", "customParameters": {"contextKey": "campaign"}}), parameters: json!({}) },
        )
        .await;
        assert!(r.service.instructions().unwrap().starts_with("Campaign prompt\n\nThese are all the details"));
    }

    #[tokio::test]
    async fn keeps_the_default_context_when_the_context_key_is_unknown() {
        let r = rig("ctxunknown", vec![]);
        event(&r, CallEvent::Setup { setup: json!({"type": "setup", "customParameters": {"contextKey": "nope"}}), parameters: json!({}) })
            .await;
        assert!(r.service.instructions().unwrap().starts_with("Default prompt\n\nThese are all the details"));
    }

    #[tokio::test]
    async fn adds_a_status_event_to_the_instructions() {
        let r = rig("status", vec![]);
        event(&r, CallEvent::Status(json!({"callStatus": "completed"}))).await;
        assert_eq!(r.service.instructions().unwrap(), "Default prompt\n\n{\"callStatus\":\"completed\"}");
    }

    #[tokio::test]
    async fn routes_prompt_and_interrupt_events_to_the_turn_and_the_interrupt() {
        let r = rig("route", vec![Script::Events(text(&["Hi"]))]);
        r.prompt("hello").await;
        assert_eq!(r.tokens(), ["Hi"]);
        r.interrupt(Some("Hi"));
        assert!(r.service.0.state.lock().unwrap().interrupted);
    }

    #[tokio::test]
    async fn a_prompt_sees_the_instructions_the_setup_before_it_built() {
        let r = rig("order", vec![Script::Events(text(&["ok"]))]);
        // Not awaited: the prompt follows at once, as it can on a fast transport.
        let _ = r.service.handle_event(CallEvent::Setup { setup: json!({"type": "setup", "callSid": "CA9"}), parameters: json!({}) });
        r.prompt("hello").await;
        let instructions = r.requests()[0].instructions.as_str().unwrap().to_string();
        assert!(instructions.contains("\"callSid\": \"CA9\""), "{instructions}");
    }

    #[tokio::test]
    async fn supplies_no_silence_wording_so_the_configured_messages_are_spoken() {
        assert!(rig("silence", vec![]).service.silence_reminder(1).is_none());
    }

    #[tokio::test]
    async fn switches_prompt_on_a_context_event_clearing_history() {
        let r = rig("ctxevent", vec![Script::Events(text(&["Hi"]))]);
        r.prompt("hello").await;
        assert_eq!(r.service.history().len(), 2);
        event(&r, CallEvent::Context { key: "campaign".into() }).await;
        assert_eq!(r.service.instructions().unwrap(), "Campaign prompt");
        assert!(r.service.history().is_empty());
    }

    #[tokio::test]
    async fn rejects_a_context_event_for_an_unknown_key() {
        let r = rig("ctxbad", vec![]);
        let result = r.service.handle_event(CallEvent::Context { key: "nope".into() }).unwrap().await.unwrap();
        assert!(matches!(result, Err(ServiceError::ContextNotFound(m)) if m.contains("nope")));
    }

    /// A tool that reports the session id and can switch the context, to look at the `ToolContext` the service builds.
    struct Probe {
        parameters: Value,
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl crate::tools::Tool for Probe {
        fn name(&self) -> &str {
            "probe"
        }
        fn description(&self) -> &str {
            "probe"
        }
        fn parameters(&self) -> &Value {
            &self.parameters
        }
        async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<crate::tools::ToolOutput, String> {
            self.seen.lock().unwrap().push(ctx.session_id.clone());
            if let Some(summary) = args.get("summary").and_then(Value::as_str) {
                ctx.host.change_context("Brand new context".into(), summary.into()).await?;
            }
            let json = Map::from_iter([("success".to_string(), json!(true)), ("message".to_string(), json!("ok"))]);
            Ok(crate::tools::ToolOutput::new(json, None))
        }
    }

    fn probe(seen: &Arc<Mutex<Vec<String>>>) -> Arc<ToolRegistry> {
        registry(vec![Arc::new(Probe { parameters: json!({"type": "object"}), seen: seen.clone() })])
    }

    #[tokio::test]
    async fn exposes_the_call_sid_from_setup_as_the_tool_context_session_id() {
        let seen = Arc::default();
        let r = rig_with("sid", vec![Script::Events(tool_turn(&[], "probe", "{}")), Script::Events(text(&["done"]))], probe(&seen), None);
        event(&r, CallEvent::Setup { setup: json!({"type": "setup", "callSid": "CA42"}), parameters: json!({}) }).await;
        r.prompt("go").await;
        assert_eq!(*seen.lock().unwrap(), ["CA42"]);
    }

    #[tokio::test]
    async fn falls_back_to_a_uuid_session_id_when_there_is_no_setup() {
        let seen = Arc::default();
        let r = rig_with("uuid", vec![Script::Events(tool_turn(&[], "probe", "{}")), Script::Events(text(&["done"]))], probe(&seen), None);
        r.prompt("go").await;
        let id = seen.lock().unwrap()[0].clone();
        assert_eq!(id.len(), 36);
        assert_eq!(id.matches('-').count(), 4);
    }

    #[tokio::test]
    async fn gives_tools_a_tool_context_whose_change_context_swaps_prompt_and_keeps_the_summary() {
        let seen = Arc::default();
        let r = rig_with(
            "changectx",
            vec![Script::Events(tool_turn(&[], "probe", "{\"summary\":\"wants a refund\"}")), Script::Events(text(&["ok"]))],
            probe(&seen),
            None,
        );
        r.prompt("go").await;
        assert_eq!(r.service.instructions().unwrap(), "Brand new context\n\nContext handoff summary: wants a refund");
        // The history restarts with the pair, then the follow-up reply.
        assert_eq!(input_types(&r.service.history()), ["function_call", "function_call_output", "assistant"]);
    }

    #[tokio::test]
    async fn the_real_change_context_tool_resets_history_through_the_epoch_path() {
        let contexts = temp_assets("realswitch");
        let keys = contexts.list_keys();
        let tools = registry(vec![crate::tools::llm::change_context(contexts, keys)]);
        let r = rig_with(
            "realswitch",
            vec![
                Script::Events(text(&["first"])),
                Script::Events(tool_turn(&[], "change-context", "{\"newContext\":\"campaign\",\"handoffSummary\":\"wants a refund\"}")),
                Script::Events(text(&["ok"])),
            ],
            tools,
            None,
        );
        r.prompt("hello").await;
        assert_eq!(input_types(&r.service.history()), ["user", "assistant"]);
        r.prompt("switch").await;
        assert_eq!(r.service.instructions().unwrap(), "Campaign prompt\n\nContext handoff summary: wants a refund");
        // The old turns are gone; the history restarts with the pair and the follow-up reply.
        assert_eq!(input_types(&r.service.history()), ["function_call", "function_call_output", "assistant"]);
    }

    // ---- OpenAIResponseService.stream.test.ts: reasoning effort ----------------------------------------------------------

    #[tokio::test]
    async fn sends_reasoning_effort_when_configured() {
        let r = rig_with("effort", vec![Script::Events(text(&["hi"]))], registry(vec![]), Some("low"));
        r.prompt("hello").await;
        assert_eq!(r.requests()[0].effort.as_deref(), Some("low"));
    }

    #[tokio::test]
    async fn omits_reasoning_when_unset_so_non_reasoning_models_keep_working() {
        let r = rig("noeffort", vec![Script::Events(text(&["hi"]))]);
        r.prompt("hello").await;
        assert_eq!(r.requests()[0].effort, None);
        assert_eq!(r.requests()[0].tool_choice, ToolChoice::Auto);
    }

    // ---- terminal tools do not trigger a follow-up generation once something was said ------------------------------------

    #[tokio::test]
    async fn does_not_generate_again_after_a_tool_that_ends_the_call_once_something_was_said() {
        let r = rig("term1", vec![Script::Events(tool_turn(&["Goodbye."], "end-call", "{\"conversationSummary\":\"s\"}"))]);
        r.prompt("goodbye").await;
        assert_eq!(r.requests().len(), 1);
    }

    #[tokio::test]
    async fn still_emits_a_final_token_so_the_deferred_end_frame_can_flush() {
        let r = rig("term2", vec![Script::Events(tool_turn(&["Goodbye."], "end-call", "{}"))]);
        r.prompt("goodbye").await;
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn does_not_speak_a_second_farewell_after_the_model_already_spoke() {
        let r = rig("term3", vec![Script::Events(tool_turn(&["Goodbye."], "end-call", "{}"))]);
        r.prompt("bye").await;
        assert_eq!(r.tokens(), ["Goodbye."]);
        assert_eq!(r.requests().len(), 1);
    }

    #[tokio::test]
    async fn does_not_generate_again_after_a_tool_whose_answer_was_already_spoken() {
        let r = rig("spoken1", vec![Script::Events(tool_turn(&[], "set-listen-mode", "{\"enabled\":false}"))]);
        r.answer_with(|_| Some(ActionOutcome { applied: true, terminal: false, spoken: Some(true), detail: None }));
        r.prompt("balance?").await;
        assert_eq!(r.requests().len(), 1);
        assert_eq!(r.lasts(), 1);
        // The tool's output stays in history for the next prompt.
        assert_eq!(r.service.history().iter().filter(|m| m["type"] == "function_call_output").count(), 1);
    }

    #[tokio::test]
    async fn says_a_farewell_after_a_terminal_tool_when_nothing_was_said_after_the_tool_result() {
        let r = rig("farewell", vec![Script::Events(tool_turn(&[], "end-call", "{}")), Script::Events(text(&["Bye!"]))]);
        r.prompt("bye").await;
        let requests = r.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].tool_choice, ToolChoice::None);
        assert_eq!(input_types(&requests[1].history), ["user", "function_call", "function_call_output"]);
        assert_eq!(r.tokens(), ["Bye!"]);
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn says_no_farewell_when_the_terminal_tool_follows_an_earlier_tool_round_that_spoke() {
        let r = rig(
            "farewell2",
            vec![
                Script::Events(tool_turn(&[], "set-listen-mode", "{\"enabled\":false}")),
                Script::Events(tool_turn(&["Done."], "end-call", "{}")),
            ],
        );
        r.prompt("go").await;
        assert_eq!(r.requests().len(), 2);
        assert_eq!(r.tokens(), ["Done."]);
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn does_generate_a_follow_up_after_a_non_terminal_tool() {
        let r = rig(
            "nonterminal",
            vec![Script::Events(tool_turn(&[], "set-listen-mode", "{\"enabled\":false}")), Script::Events(text(&["Done."]))],
        );
        r.prompt("go").await;
        assert_eq!(r.requests().len(), 2);
        assert_eq!(r.requests()[1].tool_choice, ToolChoice::Auto);
    }

    // ---- one last:true per turn ------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn sends_one_last_after_a_non_terminal_tool_and_its_follow_up() {
        let r = rig(
            "last1",
            vec![Script::Events(tool_turn(&["One sec."], "set-listen-mode", "{\"enabled\":false}")), Script::Events(text(&["Done."]))],
        );
        r.prompt("go").await;
        assert_eq!(r.lasts(), 1);
        assert_eq!(r.content.lock().unwrap().last().unwrap(), &(String::new(), true));
    }

    #[tokio::test]
    async fn sends_one_when_a_follow_up_calls_another_tool() {
        let r = rig(
            "last2",
            vec![
                Script::Events(tool_turn(&[], "set-listen-mode", "{\"enabled\":false}")),
                Script::Events(tool_turn(&[], "set-silence-detection", "{\"enabled\":true}")),
                Script::Events(text(&["All set."])),
            ],
        );
        r.prompt("go").await;
        assert_eq!(r.lasts(), 1);
        assert_eq!(r.requests().len(), 3);
    }

    #[tokio::test]
    async fn sends_one_after_a_terminal_tool() {
        let r = rig("last3", vec![Script::Events(tool_turn(&[], "end-call", "{}")), Script::Events(text(&["Bye."]))]);
        r.prompt("bye").await;
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn a_follow_up_that_fails_leaves_the_last_to_the_outer_completion() {
        let r = rig(
            "last4",
            vec![Script::Events(tool_turn(&["One sec."], "set-listen-mode", "{\"enabled\":false}")), Script::StartError("boom")],
        );
        r.prompt("go").await;
        assert_eq!(r.lasts(), 1);
    }

    #[tokio::test]
    async fn a_stream_that_ends_without_completing_sends_no_last() {
        let r = rig("last5", vec![Script::Events(vec![Ok(TurnEvent::TextDelta("Hel".into()))])]);
        r.prompt("go").await;
        assert_eq!(r.lasts(), 0);
        // What was spoken is recorded when the stream ends.
        assert_eq!(r.service.history()[1], json!({"role": "assistant", "content": "Hel"}));
    }

    #[tokio::test]
    async fn a_failed_stream_reports_the_error_and_sends_no_last() {
        let r = rig("last6", vec![Script::Events(vec![Ok(TurnEvent::TextDelta("Hel".into())), Err(LlmError::Provider("reset".into()))])]);
        let result = r.service.handle_event(CallEvent::Prompt { text: "go".into(), lang: None }).unwrap().await.unwrap();
        assert!(matches!(result, Err(ServiceError::Other(m)) if m == "reset"));
        assert_eq!(r.lasts(), 0);
        // The partial text is recorded by the next prompt, ahead of it.
    }

    // ---- the model is told what the transport did ------------------------------------------------------------------------

    #[tokio::test]
    async fn reports_a_dropped_action_as_a_failure_in_the_function_output() {
        let r = rig(
            "dropped",
            vec![Script::Events(tool_turn(&[], "switch-language", "{\"ttsLanguage\":\"xx\"}")), Script::Events(text(&["Sorry."]))],
        );
        r.answer_with(|_| {
            let mut o = ActionOutcome::new(false, false);
            o.detail = Some("This call only supports: en-US".into());
            Some(o)
        });
        r.prompt("speak xx").await;
        let output =
            r.requests()[1].history.iter().find(|m| m["type"] == "function_call_output").unwrap()["output"].as_str().unwrap().to_string();
        let output: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(output["success"], false);
        assert_eq!(output["message"], "This call only supports: en-US");
        assert_eq!(output["action"]["type"], "language");
    }

    #[tokio::test]
    async fn appends_what_the_transport_substituted_to_the_message() {
        let r = rig(
            "substituted",
            vec![Script::Events(tool_turn(&[], "switch-language", "{\"ttsLanguage\":\"en\"}")), Script::Events(text(&["ok"]))],
        );
        r.answer_with(|_| {
            let mut o = ActionOutcome::new(true, false);
            o.detail = Some("Used en-US".into());
            Some(o)
        });
        r.prompt("english").await;
        let output =
            r.requests()[1].history.iter().find(|m| m["type"] == "function_call_output").unwrap()["output"].as_str().unwrap().to_string();
        assert!(output.contains("\"message\":\"Language switched successfully. Used en-US\""), "{output}");
    }

    #[tokio::test]
    async fn an_unknown_tool_or_unparsable_arguments_end_the_turn_with_just_the_last() {
        for (tag, name, args) in [("unknown", "no-such-tool", "{}"), ("badargs", "send-dtmf", "{not json"), ("empty", "send-dtmf", "")] {
            let r = rig(tag, vec![Script::Events(tool_turn(&[], name, args))]);
            r.prompt("go").await;
            assert_eq!(r.requests().len(), 1, "{tag}");
            assert_eq!(r.lasts(), 1, "{tag}");
            assert!(r.service.history().iter().all(|m| m["type"] != "function_call"), "{tag}");
        }
    }

    // ---- cancel-previous concurrency guard -------------------------------------------------------------------------------

    #[tokio::test]
    async fn abandons_an_in_flight_stream_when_a_newer_prompt_arrives() {
        let (tx, first) = held();
        let r = rig("supersede", vec![first, Script::Events(text(&["Second."]))]);
        let one = r.start_prompt("one");
        tx.send(Ok(TurnEvent::TextDelta("First".into()))).unwrap();
        r.until("the first token", |r| r.tokens() == ["First"]).await;
        r.prompt("two").await;
        let _ = tx.send(Ok(TurnEvent::TextDelta(" stale".into())));
        let _ = tx.send(completed());
        one.await.unwrap().unwrap();
        assert_eq!(r.tokens(), ["First", "Second."]);
        assert_eq!(r.lasts(), 1);
        // The superseded partial turn is recorded before the new prompt.
        let history = r.service.history();
        assert_eq!(history[0], json!({"role": "user", "content": "one"}));
        assert_eq!(history[1], json!({"role": "assistant", "content": "First"}));
        assert_eq!(history[2], json!({"role": "user", "content": "two"}));
    }

    #[tokio::test]
    async fn lets_a_single_stream_run_to_completion_when_nothing_supersedes_it() {
        let r = rig("single", vec![Script::Events(text(&["a", "b"]))]);
        r.prompt("x").await;
        assert_eq!(r.tokens(), ["a", "b"]);
        assert_eq!(r.lasts(), 1);
    }

    // ---- assistant turns in history --------------------------------------------------------------------------------------

    #[tokio::test]
    async fn includes_the_previous_reply_in_the_next_request() {
        let r = rig("history", vec![Script::Events(text(&["Hello ", "there."])), Script::Events(text(&["Fine."]))]);
        r.prompt("hi").await;
        r.prompt("how are you").await;
        assert_eq!(
            r.requests()[1].history,
            [
                json!({"role": "user", "content": "hi"}),
                json!({"role": "assistant", "content": "Hello there."}),
                json!({"role": "user", "content": "how are you"})
            ]
        );
    }

    #[tokio::test]
    async fn does_not_record_an_empty_reply() {
        let r = rig("emptyreply", vec![Script::Events(text(&[])), Script::Events(text(&["x"]))]);
        r.prompt("hi").await;
        r.prompt("again").await;
        assert_eq!(input_types(&r.requests()[1].history), ["user", "user"]);
    }

    #[tokio::test]
    async fn records_only_what_the_caller_heard() {
        let (tx, first) = held();
        let r = rig("heard", vec![first, Script::Events(text(&["ok"]))]);
        let one = r.start_prompt("hi");
        for t in ["Hello ", "there, how ", "can I help?"] {
            tx.send(Ok(TurnEvent::TextDelta(t.into()))).unwrap();
        }
        r.until("the tokens", |r| r.tokens().len() == 3).await;
        r.interrupt(Some("Hello there"));
        one.await.unwrap().unwrap();
        r.prompt("wait").await;
        assert_eq!(r.requests()[1].history[1], json!({"role": "assistant", "content": "Hello there"}));
    }

    #[tokio::test]
    async fn falls_back_to_what_was_streamed_when_heard_is_unknown() {
        let (tx, first) = held();
        let r = rig("noheard", vec![first, Script::Events(text(&["ok"]))]);
        let one = r.start_prompt("hi");
        tx.send(Ok(TurnEvent::TextDelta("Hello there".into()))).unwrap();
        r.until("the token", |r| r.tokens().len() == 1).await;
        r.interrupt(None);
        one.await.unwrap().unwrap();
        r.prompt("wait").await;
        assert_eq!(r.requests()[1].history[1], json!({"role": "assistant", "content": "Hello there"}));
    }

    #[tokio::test]
    async fn an_empty_heard_records_nothing_and_a_late_interrupt_changes_nothing() {
        let (tx, first) = held();
        let r = rig("emptyheard", vec![first, Script::Events(text(&["ok"]))]);
        let one = r.start_prompt("hi");
        tx.send(Ok(TurnEvent::TextDelta("Hello".into()))).unwrap();
        r.until("the token", |r| r.tokens().len() == 1).await;
        r.interrupt(Some(""));
        r.interrupt(Some("again"));
        one.await.unwrap().unwrap();
        r.prompt("wait").await;
        assert_eq!(input_types(&r.requests()[1].history), ["user", "user"]);
    }

    #[tokio::test]
    async fn orders_user_assistant_text_function_call_output_then_records_the_follow_up() {
        let r = rig(
            "order2",
            vec![Script::Events(tool_turn(&["One sec."], "set-listen-mode", "{\"enabled\":false}")), Script::Events(text(&["Done."]))],
        );
        r.prompt("go").await;
        assert_eq!(input_types(&r.service.history()), ["user", "assistant", "function_call", "function_call_output", "assistant"]);
        assert_eq!(r.requests()[1].history[2]["id"], "fc_1");
        assert_eq!(r.requests()[1].history[2]["call_id"], "call_1");
        assert_eq!(r.service.history()[4]["content"], " Done.");
    }

    #[tokio::test]
    async fn never_records_or_executes_a_partial_tool_call() {
        let r = rig(
            "partial",
            vec![Script::Events(vec![Ok(TurnEvent::ToolCallStarted { id: "call_1".into(), name: "end-call".into() }), completed()])],
        );
        r.prompt("go").await;
        assert_eq!(input_types(&r.service.history()), ["user"]);
        // A call that never finished its arguments does not let `completed` send the turn's last.
        assert_eq!(r.lasts(), 0);
    }

    #[tokio::test]
    async fn a_tool_outliving_an_interrupt_is_recorded_but_makes_no_follow_up() {
        let (tx, first) = held();
        let r = rig("outlives", vec![first]);
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let gate = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
        struct Slow(Value, Arc<tokio::sync::Mutex<Option<oneshot::Receiver<()>>>>);
        #[async_trait]
        impl crate::tools::Tool for Slow {
            fn name(&self) -> &str {
                "slow"
            }
            fn description(&self) -> &str {
                "slow"
            }
            fn parameters(&self) -> &Value {
                &self.0
            }
            async fn call(&self, _a: Value, _c: &ToolCtx) -> Result<crate::tools::ToolOutput, String> {
                if let Some(rx) = self.1.lock().await.take() {
                    let _ = rx.await;
                }
                Ok(crate::tools::ToolOutput::new(
                    Map::from_iter([("success".to_string(), json!(true)), ("message".to_string(), json!("late"))]),
                    None,
                ))
            }
        }
        let tools = registry(vec![Arc::new(Slow(json!({"type": "object"}), gate))]);
        let r = Rig { service: OpenAiService::new(r.provider.clone(), temp_assets("outlives2"), tools, None), ..r };
        let content = r.content.clone();
        r.service.create_response_handler(Arc::new(move |o| {
            if let ServiceOutput::Content { token, last } = o {
                content.lock().unwrap().push((token, last));
            }
        }));
        let one = r.start_prompt("go");
        for e in tool_turn(&["Checking."], "slow", "{}") {
            tx.send(e).unwrap();
        }
        r.until("the filler", |r| r.tokens() == ["Checking."]).await;
        r.interrupt(Some("Checking."));
        release_tx.send(()).unwrap();
        one.await.unwrap().unwrap();
        assert_eq!(r.requests().len(), 1, "no follow-up after an interrupt");
        assert_eq!(input_types(&r.service.history()), ["user", "assistant", "function_call", "function_call_output"]);
        assert_eq!(r.lasts(), 0);
    }

    // ---- filler spacing --------------------------------------------------------------------------------------------------

    #[tokio::test]
    async fn separates_a_follow_up_from_the_filler_that_precedes_it() {
        let r = rig(
            "spacing",
            vec![
                Script::Events(tool_turn(&["Let me check."], "set-listen-mode", "{\"enabled\":false}")),
                Script::Events(text(&["Here it is."])),
            ],
        );
        r.prompt("go").await;
        assert_eq!(r.tokens(), ["Let me check.", " Here it is."]);
    }

    #[tokio::test]
    async fn adds_no_space_when_the_filler_already_ends_in_whitespace_or_the_follow_up_starts_with_one() {
        for (tag, filler, follow) in [("sp1", "Let me check. ", "Here."), ("sp2", "Let me check.", " Here.")] {
            let r = rig(
                tag,
                vec![Script::Events(tool_turn(&[filler], "set-listen-mode", "{\"enabled\":false}")), Script::Events(text(&[follow]))],
            );
            r.prompt("go").await;
            assert_eq!(r.tokens(), [filler, follow], "{tag}");
        }
    }
}
