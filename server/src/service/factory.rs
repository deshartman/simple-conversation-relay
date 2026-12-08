//! `createResponseService`: one service per call (or per `/conversation` session), by `RESPONSE_SERVICE_TYPE`.
use super::Service;
use super::http_bot::{HttpBot, HttpBotOptions};
use crate::config::{ResponseServiceKind, ServerConfig};
use std::sync::Arc;

pub fn create_response_service(config: &ServerConfig) -> Result<Arc<dyn Service>, String> {
    match config.response_service {
        ResponseServiceKind::Http => {
            let url = config.http_bot_url.clone().filter(|u| !u.is_empty());
            let url = url.ok_or("HTTP_BOT_URL is required when RESPONSE_SERVICE_TYPE=http")?;
            let options = HttpBotOptions {
                url,
                auth_header_name: Some(config.http_bot_auth_header.clone()),
                auth_header_value: config.http_bot_api_key.clone(),
                timeout_ms: config.http_bot_timeout_ms,
            };
            Ok(Arc::new(HttpBot::new(options, config.http_bot_error_message.clone())))
        }
        ResponseServiceKind::OpenAi => Err("the openai response service is not implemented yet (Phase 5)".into()),
        ResponseServiceKind::Anthropic => Err("the anthropic response service is not implemented yet (Phase 7)".into()),
    }
}
