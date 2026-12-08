//! `createResponseService`: one service per call (or per `/conversation` session), by `RESPONSE_SERVICE_TYPE`.
use super::{Service, stub::StubBot};
use crate::config::{ResponseServiceKind, ServerConfig};
use std::sync::Arc;

pub fn create_response_service(config: &ServerConfig) -> Result<Arc<dyn Service>, String> {
    match config.response_service {
        ResponseServiceKind::Http => {
            let url = config.http_bot_url.clone().filter(|u| !u.is_empty());
            let url = url.ok_or("HTTP_BOT_URL is required when RESPONSE_SERVICE_TYPE=http")?;
            Ok(Arc::new(StubBot::new(url, config.http_bot_error_message.clone())))
        }
        ResponseServiceKind::OpenAi => Err("the openai response service is not implemented yet (Phase 5)".into()),
        ResponseServiceKind::Anthropic => Err("the anthropic response service is not implemented yet (Phase 7)".into()),
    }
}
