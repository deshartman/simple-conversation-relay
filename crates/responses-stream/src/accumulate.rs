//! Function-call accumulation across interleaved argument deltas.

use serde_json::Value;

use crate::event::{Event, EventKind, OutputItem};

/// A function call assembled from the stream.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionCall {
    /// The call id to answer with `function_call_output`.
    pub call_id: String,
    /// Function name.
    pub name: String,
    /// Arguments JSON text.
    pub arguments: String,
}

impl FunctionCall {
    /// Parse the arguments. Empty or whitespace-only arguments (a function with no
    /// parameters) yield `{}`.
    pub fn arguments_json(&self) -> Result<Value, serde_json::Error> {
        if self.arguments.trim().is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        serde_json::from_str(&self.arguments)
    }
}

#[derive(Debug)]
struct Entry {
    item_id: Option<String>,
    output_index: Option<u64>,
    call: FunctionCall,
}

/// Collects function calls from [`Event`]s.
///
/// Calls start at `response.output_item.added` and are keyed by `item_id` (deltas
/// carry `item_id`, not `call_id`), falling back to `output_index` when `item_id` is
/// absent or unknown. A call completes at `function_call_arguments.done`, whose
/// `arguments` replace the accumulated text. A `response.completed` event completes
/// any call still pending, for proxies that omit `.done`. Events that match no call
/// are ignored.
#[derive(Debug, Default)]
pub struct FunctionCallAccumulator {
    pending: Vec<Entry>,
    completed: Vec<FunctionCall>,
}

impl FunctionCallAccumulator {
    /// An empty accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one event.
    pub fn push(&mut self, event: &Event) {
        match event.kind() {
            EventKind::OutputItemAdded {
                output_index,
                item:
                    OutputItem::FunctionCall {
                        id,
                        call_id,
                        name,
                        arguments,
                    },
                ..
            } => self.pending.push(Entry {
                item_id: id.clone(),
                output_index: *output_index,
                call: FunctionCall {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                },
            }),
            EventKind::FunctionCallArgumentsDelta {
                item_id,
                output_index,
                delta,
                ..
            } => {
                if let Some(i) = self.find(item_id.as_deref(), *output_index) {
                    self.pending[i].call.arguments.push_str(delta);
                }
            }
            EventKind::FunctionCallArgumentsDone {
                item_id,
                output_index,
                arguments,
                name,
                ..
            } => {
                if let Some(i) = self.find(item_id.as_deref(), *output_index) {
                    let mut entry = self.pending.remove(i);
                    entry.call.arguments = arguments.clone();
                    if let (true, Some(n)) = (entry.call.name.is_empty(), name) {
                        entry.call.name = n.clone();
                    }
                    self.completed.push(entry.call);
                }
            }
            EventKind::Completed { .. } => {
                self.completed
                    .extend(self.pending.drain(..).map(|e| e.call));
            }
            _ => {}
        }
    }

    fn find(&self, item_id: Option<&str>, output_index: Option<u64>) -> Option<usize> {
        let by_id = item_id.and_then(|id| {
            self.pending
                .iter()
                .position(|e| e.item_id.as_deref() == Some(id))
        });
        by_id.or_else(|| {
            let idx = output_index?;
            self.pending
                .iter()
                .position(|e| e.output_index == Some(idx))
        })
    }

    /// Take the calls completed so far, in completion order.
    pub fn take_completed(&mut self) -> Vec<FunctionCall> {
        std::mem::take(&mut self.completed)
    }

    /// Snapshot of calls still receiving arguments, in start order.
    pub fn pending(&self) -> Vec<FunctionCall> {
        self.pending.iter().map(|e| e.call.clone()).collect()
    }
}
