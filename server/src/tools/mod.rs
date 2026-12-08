//! The tools the LLM may call (`server/src/tools/` in Node): a registry of hand-written schemas plus their handlers.
//! Schemas are written out with `json!` and never derived, because the prompt-visible JSON must be byte-identical to what
//! the Node server sent. Arguments are only ever `JSON.parse`d, never validated (a tool reads what it needs, JS style), and
//! a tool reaches the call only through the `action` it returns.
use crate::assets::ContextStore;
use crate::config::ServerConfig;
use crate::relay::action::{CallAction, ToolResult};
use crate::twilio::TwilioRest;
use async_trait::async_trait;
use serde_json::{Map, Value};
use std::sync::Arc;

pub mod cr;
pub mod llm;

/// What a tool returns: the typed result the transport acts on, and the JSON object the model is given back. The JSON's key
/// order is the order the Node tool built its object in, because the model sees `JSON.stringify` of it.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub result: ToolResult,
    pub json: Map<String, Value>,
}

impl ToolOutput {
    /// `json` must hold `success` and `message`; every other key but `action` is the passthrough data.
    pub fn new(json: Map<String, Value>, action: Option<CallAction>) -> Self {
        let success = json.get("success").and_then(Value::as_bool).unwrap_or(false);
        let message = json.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
        let extra = json
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "success" | "message" | "action"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Self { result: ToolResult { success, message, action, extra }, json }
    }
}

/// What a tool may do to the conversation it runs in. The service implements it; tools never see the transport.
#[async_trait]
pub trait ToolHost: Send + Sync {
    /// Replace the system prompt and keep a summary so the model has continuity.
    async fn change_context(&self, context: String, handoff_summary: String) -> Result<(), String>;
}

pub struct ToolCtx {
    /// The call SID, or a per-service UUID when there is no call (`/conversation`).
    pub session_id: String,
    pub host: Arc<dyn ToolHost>,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// The hand-written parameter schema, copied verbatim.
    fn parameters(&self) -> &Value;
    fn strict(&self) -> bool {
        false
    }
    /// `Err` is a handler that threw (a JS `TypeError` on `null` arguments, say): the turn goes on without a result.
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput, String>;

    /// The OpenAI function-calling entry.
    fn to_openai(&self) -> Value {
        serde_json::json!({
            "type": "function",
            "name": self.name(),
            "description": self.description(),
            "parameters": self.parameters(),
            "strict": self.strict(),
        })
    }

    /// The Anthropic `tools` entry: `strict` only when the tool is strict.
    fn to_anthropic(&self) -> Value {
        let mut entry = serde_json::json!({
            "name": self.name(),
            "description": self.description(),
            "input_schema": self.parameters(),
        });
        if self.strict() {
            entry["strict"] = Value::Bool(true);
        }
        entry
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Chainable. A duplicate name is a startup-time bug.
    pub fn register(mut self, tool: Arc<dyn Tool>) -> Self {
        assert!(self.get(tool.name()).is_none(), "ToolRegistry: tool '{}' already registered", tool.name());
        self.tools.push(tool);
        self
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.name() == name).cloned()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name().to_string()).collect()
    }

    /// The `tools` array of a Responses request.
    pub fn list_for_openai(&self) -> Vec<Value> {
        self.tools.iter().map(|t| t.to_openai()).collect()
    }

    /// The `tools` array of a Messages request.
    pub fn list_for_anthropic(&self) -> Vec<Value> {
        self.tools.iter().map(|t| t.to_anthropic()).collect()
    }
}

/// Registered at startup: the seven call-control tools and `send-sms` always; `change-context` only when there is a context
/// besides the default to switch to (the `.md` files present now; a new one needs a restart); `ask-chatbot` whenever there
/// is a bot to ask.
pub fn build_default_registry(config: &ServerConfig, contexts: &Arc<ContextStore>, twilio: Arc<dyn TwilioRest>) -> ToolRegistry {
    let mut registry = cr::tools().into_iter().fold(ToolRegistry::new(), |r, t| r.register(t)).register(llm::send_sms(config, twilio));
    let keys = contexts.list_keys();
    if keys.len() > 1 {
        registry = registry.register(llm::change_context(contexts.clone(), keys));
    }
    if let Some(url) = config.http_bot_url.as_deref().filter(|u| !u.is_empty()) {
        registry = registry.register(llm::ask_chatbot(config, url));
    }
    registry
}

#[cfg(test)]
mod tests {
    //! Registration rules and the JSON the model reads back (key order is the order Node built each object in).
    use super::*;
    use crate::twilio::{CallRef, CallRequest, MessageRef, TwilioError};
    use serde_json::json;

    struct NoTwilio;

    #[async_trait]
    impl TwilioRest for NoTwilio {
        async fn create_call(&self, _req: CallRequest) -> Result<CallRef, TwilioError> {
            unreachable!()
        }
        async fn send_sms(&self, _to: &str, _from: &str, _body: &str) -> Result<MessageRef, TwilioError> {
            unreachable!()
        }
    }

    struct NoHost;

    #[async_trait]
    impl ToolHost for NoHost {
        async fn change_context(&self, _c: String, _s: String) -> Result<(), String> {
            Ok(())
        }
    }

    fn contexts(files: &[&str]) -> Arc<ContextStore> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tools-reg-{}-{}-{}", std::process::id(), n, files.join("-")));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in files {
            std::fs::write(dir.join(format!("{f}.md")), "x").unwrap();
        }
        Arc::new(ContextStore::new(dir, None))
    }

    #[test]
    fn registers_the_seven_call_tools_and_send_sms_always() {
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        assert_eq!(
            registry.names(),
            [
                "end-call",
                "live-agent-handoff",
                "send-dtmf",
                "play-media",
                "switch-language",
                "set-listen-mode",
                "set-silence-detection",
                "send-sms"
            ]
        );
    }

    #[test]
    fn offers_change_context_only_with_two_or_more_contexts_and_ask_chatbot_only_with_a_bot() {
        let mut config = ServerConfig::for_testing();
        config.http_bot_url = Some("http://bot.test/chat".into());
        let registry = build_default_registry(&config, &contexts(&["defaultContext", "sales"]), Arc::new(NoTwilio));
        assert_eq!(&registry.names()[8..], ["change-context", "ask-chatbot"]);
        let schema = registry.get("change-context").unwrap().to_openai();
        assert_eq!(schema["parameters"]["properties"]["newContext"]["enum"], json!(["defaultContext", "sales"]));
        assert_eq!(
            schema["parameters"]["properties"]["newContext"]["description"],
            "The name of the new context to switch to. Available contexts: defaultContext, sales"
        );
    }

    #[test]
    fn lists_tools_in_the_openai_shape_with_the_key_order_of_node() {
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        let first = serde_json::to_string(&registry.list_for_openai()[0]).unwrap();
        assert_eq!(
            first,
            r#"{"type":"function","name":"end-call","description":"end this call now","parameters":{"type":"object","properties":{"conversationSummary":{"type":"string","description":"A summary of the call"}},"required":["conversationSummary"]},"strict":false}"#
        );
    }

    async fn call(registry: &ToolRegistry, name: &str, args: Value) -> Result<ToolOutput, String> {
        registry.get(name).unwrap().call(args, &ToolCtx { session_id: "CA1".into(), host: Arc::new(NoHost) }).await
    }

    #[tokio::test]
    async fn builds_the_result_json_in_the_order_node_did_and_leaves_out_undefined() {
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        let out = call(&registry, "end-call", json!({"conversationSummary": "done"})).await.unwrap();
        assert_eq!(
            Value::Object(out.json).to_string(),
            r#"{"success":true,"message":"Call ended successfully","summary":"done","action":{"type":"endCall","handoffData":"{\"reasonCode\":\"end-call\",\"reason\":\"Ending the call\",\"conversationSummary\":\"done\"}"}}"#
        );
        let out = call(&registry, "end-call", json!({})).await.unwrap();
        assert!(!out.json.contains_key("summary"));
        assert_eq!(
            out.result.action,
            Some(CallAction::EndCall { handoff_data: Some(r#"{"reasonCode":"end-call","reason":"Ending the call"}"#.into()) })
        );
        let out = call(&registry, "switch-language", json!({"transcriptionLanguage": "fr-FR", "ttsLanguage": "fr-FR"})).await.unwrap();
        assert_eq!(
            Value::Object(out.json).to_string(),
            r#"{"success":true,"message":"Language switched successfully","action":{"type":"language","ttsLanguage":"fr-FR","transcriptionLanguage":"fr-FR"},"ttsLanguage":"fr-FR","transcriptionLanguage":"fr-FR"}"#
        );
    }

    #[tokio::test]
    async fn fails_a_call_with_the_arguments_missing_as_node_did_and_throws_on_null() {
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        let out = call(&registry, "play-media", json!({})).await.unwrap();
        assert_eq!(
            Value::Object(out.json).to_string(),
            r#"{"success":false,"message":"Source URL is required to play media","source":""}"#
        );
        let out = call(&registry, "set-listen-mode", json!({"enabled": "yes"})).await.unwrap();
        assert_eq!(out.result.message, "enabled parameter is required and must be boolean");
        assert!(out.result.action.is_none());
        assert!(call(&registry, "send-dtmf", Value::Null).await.is_err());
    }

    // ---- tool-registry.test.ts (plan test 18) --------------------------------------------------------------------------

    #[test]
    fn lists_an_empty_registry_for_anthropic_as_empty() {
        assert!(ToolRegistry::new().list_for_anthropic().is_empty());
    }

    struct Fixed {
        name: &'static str,
        strict: bool,
        parameters: Value,
    }

    #[async_trait]
    impl Tool for Fixed {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "d"
        }
        fn parameters(&self) -> &Value {
            &self.parameters
        }
        fn strict(&self) -> bool {
            self.strict
        }
        async fn call(&self, _args: Value, _ctx: &ToolCtx) -> Result<ToolOutput, String> {
            unreachable!()
        }
    }

    #[test]
    fn maps_parameters_to_input_schema_and_sets_strict_only_for_strict_tools() {
        let parameters =
            json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"], "additionalProperties": false});
        let registry = ToolRegistry::new()
            .register(Arc::new(Fixed { name: "loose", strict: false, parameters: parameters.clone() }))
            .register(Arc::new(Fixed { name: "tight", strict: true, parameters: parameters.clone() }));
        assert_eq!(
            serde_json::to_string(&registry.list_for_anthropic()).unwrap(),
            serde_json::to_string(&json!([
                {"name": "loose", "description": "d", "input_schema": parameters},
                {"name": "tight", "description": "d", "input_schema": parameters, "strict": true},
            ]))
            .unwrap()
        );
    }

    /// The recorded Anthropic request carries the tools Node built; the Rust definitions must serialise to the same bytes.
    #[test]
    fn serialises_the_tools_byte_equal_to_the_anthropic_recording() {
        let recorded: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/recordings/anthropic/anthropic_base_bare.json")).unwrap();
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        assert_eq!(
            serde_json::to_string(&registry.list_for_anthropic()).unwrap(),
            serde_json::to_string(&recorded["transcript"]["llm"]["anthropic"][0]["body"]["tools"]).unwrap()
        );
    }

    // ---- cr/actions.test.ts (plan test 22) -----------------------------------------------------------------------------

    #[tokio::test]
    async fn maps_each_call_tool_to_its_action_and_requests_none_without_a_language() {
        let registry = build_default_registry(&ServerConfig::for_testing(), &contexts(&["defaultContext"]), Arc::new(NoTwilio));
        let action = |name: &'static str, args: Value| {
            let registry = &registry;
            async move { call(registry, name, args).await.unwrap().result.action }
        };
        assert_eq!(
            action("end-call", json!({"conversationSummary": "s"})).await,
            Some(CallAction::EndCall {
                handoff_data: Some(r#"{"reasonCode":"end-call","reason":"Ending the call","conversationSummary":"s"}"#.into())
            })
        );
        assert_eq!(
            action("live-agent-handoff", json!({"summary": "s"})).await,
            Some(CallAction::EndCall { handoff_data: Some(r#"{"reasonCode":"live-agent-handoff","reason":"s"}"#.into()) })
        );
        assert_eq!(action("send-dtmf", json!({"dtmfDigit": "6"})).await, Some(CallAction::SendDigits { digits: "6".into() }));
        assert_eq!(
            action("play-media", json!({"source": "https://x/a.mp3", "loop": 2})).await,
            Some(CallAction::Play { source: "https://x/a.mp3".into(), loop_: Some(2.0), interruptible: None, preemptible: None })
        );
        assert_eq!(
            action("switch-language", json!({"ttsLanguage": "fr-FR"})).await,
            Some(CallAction::Language { tts_language: Some("fr-FR".into()), transcription_language: None })
        );
        assert_eq!(action("set-listen-mode", json!({"enabled": true})).await, Some(CallAction::ListenMode { enabled: true }));
        assert_eq!(action("set-silence-detection", json!({"enabled": false})).await, Some(CallAction::Silence { enabled: false }));
        let none = call(&registry, "switch-language", json!({})).await.unwrap();
        assert!(!none.result.success);
        assert!(none.result.action.is_none());
    }
}
