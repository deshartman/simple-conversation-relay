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

#[cfg(test)]
mod tests {
    //! Plan tests 19 (ask-chatbot), 20 (change-context) and 21 (send-sms, through a fake Twilio).
    use super::*;
    use crate::tools::ToolHost;
    use crate::twilio::{CallRef, CallRequest, MessageRef, TwilioError};
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct Host(Mutex<Vec<(String, String)>>, Option<&'static str>);

    #[async_trait]
    impl ToolHost for Host {
        async fn change_context(&self, context: String, summary: String) -> Result<(), String> {
            if let Some(e) = self.1 {
                return Err(e.into());
            }
            self.0.lock().unwrap().push((context, summary));
            Ok(())
        }
    }

    fn ctx(host: &Arc<Host>) -> ToolCtx {
        ToolCtx { session_id: "CA-test".into(), host: host.clone() }
    }

    fn host(fail: Option<&'static str>) -> Arc<Host> {
        Arc::new(Host(Mutex::default(), fail))
    }

    fn text(out: &ToolOutput) -> String {
        Value::Object(out.json.clone()).to_string()
    }

    // ---- send-sms (21) ---------------------------------------------------------------------------------------------------

    struct FakeTwilio {
        sent: Mutex<Vec<(String, String, String)>>,
        fail: Option<&'static str>,
    }

    #[async_trait]
    impl TwilioRest for FakeTwilio {
        async fn create_call(&self, _req: CallRequest) -> Result<CallRef, TwilioError> {
            unreachable!()
        }
        async fn send_sms(&self, to: &str, from: &str, body: &str) -> Result<MessageRef, TwilioError> {
            if let Some(e) = self.fail {
                return Err(TwilioError(e.into()));
            }
            self.sent.lock().unwrap().push((to.into(), from.into(), body.into()));
            Ok(MessageRef { sid: "SM1".into(), instance: json!({}) })
        }
    }

    fn sms(fail: Option<&'static str>) -> (Arc<FakeTwilio>, Arc<dyn Tool>) {
        let twilio = Arc::new(FakeTwilio { sent: Mutex::default(), fail });
        let mut config = ServerConfig::for_testing();
        config.twilio_from_number = "+15551234567".into();
        (twilio.clone(), send_sms(&config, twilio))
    }

    #[tokio::test]
    async fn send_sms_sends_from_the_configured_number_and_ignores_extra_properties() {
        let (twilio, tool) = sms(None);
        let out = tool.call(json!({"to": "+15559999999", "message": "Hello", "extra": 1}), &ctx(&host(None))).await.unwrap();
        assert_eq!(*twilio.sent.lock().unwrap(), [("+15559999999".to_string(), "+15551234567".to_string(), "Hello".to_string())]);
        assert_eq!(text(&out), r#"{"success":true,"message":"SMS sent successfully","recipient":"+15559999999"}"#);
        assert!(out.result.action.is_none());
    }

    #[tokio::test]
    async fn send_sms_reports_a_twilio_failure_as_a_failed_result() {
        let (_, tool) = sms(Some("Invalid phone number"));
        let out = tool.call(json!({"to": "invalid", "message": "Test"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(text(&out), r#"{"success":false,"message":"SMS send failed: Invalid phone number"}"#);
        let (_, tool) = sms(None);
        let out = tool.call(json!({"message": "no recipient"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(text(&out), r#"{"success":false,"message":"SMS send failed: Required parameter \"params['to']\" missing."}"#);
    }

    // ---- change-context (20) ---------------------------------------------------------------------------------------------

    fn store(files: &[(&str, &str)]) -> Arc<ContextStore> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tools-llm-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in files {
            std::fs::write(dir.join(format!("{name}.md")), body).unwrap();
        }
        Arc::new(ContextStore::new(dir, None))
    }

    fn switcher() -> Arc<dyn Tool> {
        let contexts = store(&[("defaultContext", "Default"), ("sales", "Sales prompt")]);
        let keys = contexts.list_keys();
        change_context(contexts, keys)
    }

    #[tokio::test]
    async fn change_context_builds_its_enum_from_the_context_files_on_disk() {
        let tool = switcher().to_openai();
        let new_context = &tool["parameters"]["properties"]["newContext"];
        assert_eq!(new_context["enum"], json!(["defaultContext", "sales"]));
        assert_eq!(tool["parameters"]["required"], json!(["newContext", "handoffSummary"]));
        assert_eq!(tool["parameters"]["additionalProperties"], json!(false));
    }

    #[tokio::test]
    async fn change_context_hands_the_context_text_and_summary_to_the_host() {
        let host = host(None);
        let args = json!({"newContext": "sales", "handoffSummary": "wants a quote", "extra": true});
        let out = switcher().call(args, &ctx(&host)).await.unwrap();
        assert_eq!(*host.0.lock().unwrap(), [("Sales prompt".to_string(), "wants a quote".to_string())]);
        assert_eq!(
            text(&out),
            r#"{"success":true,"message":"Successfully switched to context: sales","newContext":"sales","handoffSummary":"wants a quote"}"#
        );
    }

    #[tokio::test]
    async fn change_context_requires_both_parameters_and_reports_a_missing_context_or_a_host_failure() {
        let host = host(None);
        let tool = switcher();
        let out = tool.call(json!({"handoffSummary": "s"}), &ctx(&host)).await.unwrap();
        assert_eq!(text(&out), r#"{"success":false,"message":"newContext parameter is required","newContext":"","handoffSummary":""}"#);
        let out = tool.call(json!({"newContext": "sales"}), &ctx(&host)).await.unwrap();
        assert_eq!(
            text(&out),
            r#"{"success":false,"message":"handoffSummary parameter is required","newContext":"sales","handoffSummary":""}"#
        );
        let out = tool.call(json!({"newContext": "nope", "handoffSummary": "s"}), &ctx(&host)).await.unwrap();
        assert_eq!(out.result.message, "Context switch failed: Context 'nope' not found");
        assert!(host.0.lock().unwrap().is_empty());
        let failing = self::host(Some("boom"));
        let out = tool.call(json!({"newContext": "sales", "handoffSummary": "s"}), &ctx(&failing)).await.unwrap();
        assert_eq!(out.result.message, "Context switch failed: boom");
    }

    // ---- ask-chatbot (19) ------------------------------------------------------------------------------------------------

    /// One-shot loopback bot: answers the first request with `status` and `body` (or never, when `hang`), and hands back
    /// the raw request it read.
    async fn bot(status: u16, body: &'static str, hang: bool) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![];
            let mut chunk = [0u8; 4096];
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let len = head.to_lowercase().split("content-length: ").nth(1).and_then(|v| v.lines().next()?.trim().parse().ok());
                    if rest.len() >= len.unwrap_or(0) {
                        break;
                    }
                }
            }
            if hang {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            } else {
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body.as_bytes()).await.unwrap();
            }
            String::from_utf8_lossy(&buf).to_string()
        });
        (url, task)
    }

    fn chatbot(url: &str, key: Option<&str>, timeout_ms: u64) -> Arc<dyn Tool> {
        let mut config = ServerConfig::for_testing();
        config.http_bot_api_key = key.map(Into::into);
        config.http_bot_timeout_ms = timeout_ms;
        ask_chatbot(&config, url)
    }

    #[tokio::test]
    async fn ask_chatbot_returns_the_reply_as_a_say_action_and_sends_session_and_message_with_the_auth_header() {
        let (url, request) = bot(200, "Your order ships Monday", false).await;
        let out = chatbot(&url, Some("Bearer k"), 2000).call(json!({"message": "where is it"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(out.result.action, Some(CallAction::Say { text: "Your order ships Monday".into() }));
        assert_eq!(
            text(&out),
            r#"{"success":true,"message":"The chatbot's reply was already spoken to the caller word for word. It said: Your order ships Monday","action":{"type":"say","text":"Your order ships Monday"}}"#
        );
        let raw = request.await.unwrap();
        assert!(raw.to_lowercase().contains("authorization: bearer k"), "{raw}");
        assert!(raw.contains(r#""sessionId":"CA-test""#) && raw.contains(r#""text":"where is it""#), "{raw}");
    }

    #[tokio::test]
    async fn ask_chatbot_returns_the_failure_message_on_a_non_2xx_reply_a_timeout_or_a_refused_connection() {
        let (url, _) = bot(500, "oops", false).await;
        let out = chatbot(&url, None, 2000).call(json!({"message": "q"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(out.result.message, FAILURE_MESSAGE);
        assert!(!out.result.success && out.result.action.is_none());
        let (url, _) = bot(200, "late", true).await;
        let out = chatbot(&url, None, 100).call(json!({"message": "q"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(out.result.message, FAILURE_MESSAGE);
        let out = chatbot("http://127.0.0.1:1/chat", None, 2000).call(json!({"message": "q"}), &ctx(&host(None))).await.unwrap();
        assert_eq!(out.result.message, FAILURE_MESSAGE);
    }

    #[test]
    fn ask_chatbot_requires_a_message() {
        assert_eq!(chatbot("http://x/", None, 1).parameters()["required"], json!(["message"]));
    }
}
