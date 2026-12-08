//! The three tools that talk to something outside the call: `send-sms`, `change-context` and `ask-chatbot`.
use super::{Tool, ToolCtx, ToolOutput};
use crate::assets::ContextStore;
use crate::config::ServerConfig;
use crate::js::js_string;
use crate::relay::action::CallAction;
use crate::service::http_bot::{HttpBotOptions, HttpBotService};
use crate::twilio::TwilioRest;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn obj(pairs: Vec<(&str, Option<Value>)>) -> Map<String, Value> {
    pairs.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect()
}

fn not_null(args: &Value, key: &str) -> Result<(), String> {
    if args.is_null() { Err(format!("Cannot read properties of null (reading '{key}')")) } else { Ok(()) }
}

// ---- send-sms ---------------------------------------------------------------------------------------------------------

struct SendSms {
    from: String,
    twilio: Arc<dyn TwilioRest>,
    parameters: Value,
}

pub fn send_sms(config: &ServerConfig, twilio: Arc<dyn TwilioRest>) -> Arc<dyn Tool> {
    Arc::new(SendSms {
        from: config.twilio_from_number.clone(),
        twilio,
        parameters: json!({
            "type": "object",
            "properties": {
                "to": {"type": "string", "description": "The number to send the SMS to. This HAS to be in +1234567890 format"},
                "message": {"type": "string", "description": "The message to be sent"},
            },
            "required": ["to", "message"],
        }),
    })
}

#[async_trait]
impl Tool for SendSms {
    fn name(&self) -> &str {
        "send-sms"
    }
    fn description(&self) -> &str {
        "This sends an SMS message to the number provided"
    }
    fn parameters(&self) -> &Value {
        &self.parameters
    }
    async fn call(&self, args: Value, _ctx: &ToolCtx) -> Result<ToolOutput, String> {
        not_null(&args, "message")?;
        tracing::info!(target: "SendSMS", "Called with: {args}");
        let (to, message) = (args.get("to"), args.get("message"));
        let sent = match to {
            // twilio-node refuses to build the request without a recipient.
            None => Err("Required parameter \"params['to']\" missing.".to_string()),
            Some(to) => {
                self.twilio.send_sms(&js_string(to), &self.from, &message.map(js_string).unwrap_or_default()).await.map_err(|e| e.0)
            }
        };
        Ok(match sent {
            Ok(sent) => {
                tracing::info!(target: "SendSMS", "SMS sent successfully: SID={}", sent.sid);
                ToolOutput::new(
                    obj(vec![
                        ("success", Some(json!(true))),
                        ("message", Some(json!("SMS sent successfully"))),
                        ("recipient", to.cloned()),
                    ]),
                    None,
                )
            }
            Err(e) => {
                let message = format!("SMS send failed: {e}");
                tracing::error!(target: "SendSMS", "{message}");
                ToolOutput::new(obj(vec![("success", Some(json!(false))), ("message", Some(json!(message)))]), None)
            }
        })
    }
}

// ---- change-context ---------------------------------------------------------------------------------------------------

struct ChangeContext {
    contexts: Arc<ContextStore>,
    parameters: Value,
}

/// `keys` are the contexts present at registration; they become the schema's enum.
pub fn change_context(contexts: Arc<ContextStore>, keys: Vec<String>) -> Arc<dyn Tool> {
    Arc::new(ChangeContext {
        contexts,
        parameters: json!({
            "type": "object",
            "properties": {
                "newContext": {
                    "type": "string",
                    "description": format!("The name of the new context to switch to. Available contexts: {}", keys.join(", ")),
                    "enum": keys,
                },
                "handoffSummary": {
                    "type": "string",
                    "description": "A brief summary of the conversation so far and what the customer needs. This will be prepended to the new context to maintain conversation continuity. Include relevant details like customer intent, account information discovered, and next steps needed.",
                },
            },
            "required": ["newContext", "handoffSummary"],
            "additionalProperties": false,
        }),
    })
}

#[async_trait]
impl Tool for ChangeContext {
    fn name(&self) -> &str {
        "change-context"
    }
    fn description(&self) -> &str {
        "Changes the conversation context to a different prompt template while preserving conversation continuity through a handoff summary. Use this when the conversation needs to switch to a different specialized context (e.g., from a general context to a specialised one, or back again)."
    }
    fn parameters(&self) -> &Value {
        &self.parameters
    }
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput, String> {
        not_null(&args, "newContext")?;
        tracing::info!(target: "ChangeContext", "Called with: {args}");
        let truthy_string = |key: &str| args.get(key).filter(|v| crate::js::truthy(v)).cloned();
        let result = |success: bool, message: String, new_context: Value, summary: Value| {
            ToolOutput::new(
                obj(vec![
                    ("success", Some(json!(success))),
                    ("message", Some(json!(message))),
                    ("newContext", Some(new_context)),
                    ("handoffSummary", Some(summary)),
                ]),
                None,
            )
        };
        let Some(new_context) = truthy_string("newContext") else {
            return Ok(result(false, "newContext parameter is required".into(), json!(""), json!("")));
        };
        let Some(summary) = truthy_string("handoffSummary") else {
            return Ok(result(false, "handoffSummary parameter is required".into(), new_context, json!("")));
        };
        let key = js_string(&new_context);
        let switched = async {
            let context = self.contexts.get(&key).await.filter(|c| !c.is_empty()).ok_or_else(|| format!("Context '{key}' not found"))?;
            ctx.host.change_context(context, js_string(&summary)).await
        }
        .await;
        Ok(match switched {
            Ok(()) => {
                tracing::info!(target: "ChangeContext", "Switched to context: {key}");
                result(true, format!("Successfully switched to context: {key}"), new_context, summary)
            }
            Err(e) => {
                let message = format!("Context switch failed: {e}");
                tracing::error!(target: "ChangeContext", "{message}");
                result(false, message, new_context, summary)
            }
        })
    }
}

// ---- ask-chatbot ------------------------------------------------------------------------------------------------------

const FAILURE_MESSAGE: &str = "The chatbot could not answer right now. Apologise briefly and offer to transfer the caller to a person.";

struct AskChatbot {
    bot: HttpBotService,
    log_url: String,
    parameters: Value,
}

pub fn ask_chatbot(config: &ServerConfig, url: &str) -> Arc<dyn Tool> {
    Arc::new(AskChatbot {
        bot: HttpBotService::new(HttpBotOptions {
            url: url.to_string(),
            auth_header_name: Some(config.http_bot_auth_header.clone()),
            auth_header_value: config.http_bot_api_key.clone(),
            timeout_ms: config.http_bot_timeout_ms,
        }),
        log_url: url.split('?').next().unwrap_or_default().to_string(),
        parameters: json!({
            "type": "object",
            "properties": {"message": {"type": "string", "description": "What to ask the chatbot, usually the caller's question."}},
            "required": ["message"],
        }),
    })
}

#[async_trait]
impl Tool for AskChatbot {
    fn name(&self) -> &str {
        "ask-chatbot"
    }
    fn description(&self) -> &str {
        "Ask the business's chatbot a question it can answer, such as account, order, product or policy questions. Do not use it for small talk or call control. Say a short filler first (for example \"One moment, let me check.\"). The chatbot's answer is then spoken to the caller exactly as written, automatically: do not repeat, summarise or rephrase it."
    }
    fn parameters(&self) -> &Value {
        &self.parameters
    }
    async fn call(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput, String> {
        not_null(&args, "message")?;
        tracing::info!(target: "AskChatbot", "Asking bot (session {})", ctx.session_id);
        let message = args.get("message").map(js_string).unwrap_or_else(|| "undefined".into());
        // The tool has no way to abort the request (Node passed no signal).
        Ok(match self.bot.ask(&ctx.session_id, &message, &CancellationToken::new()).await {
            Ok(reply) => ToolOutput::new(
                obj(vec![
                    ("success", Some(json!(true))),
                    (
                        "message",
                        Some(json!(format!("The chatbot's reply was already spoken to the caller word for word. It said: {reply}"))),
                    ),
                    ("action", Some(json!({"type": "say", "text": reply}))),
                ]),
                Some(CallAction::Say { text: reply }),
            ),
            Err(e) => {
                tracing::error!(target: "AskChatbot", "{}: {e}", self.log_url);
                ToolOutput::new(obj(vec![("success", Some(json!(false))), ("message", Some(json!(FAILURE_MESSAGE)))]), None)
            }
        })
    }
}
