//! `createResponseService`: one service per call (or per `/conversation` session), by `RESPONSE_SERVICE_TYPE`.
use super::Service;
use super::anthropic::AnthropicService;
use super::http_bot::{HttpBot, HttpBotOptions};
use super::openai::OpenAiService;
use super::provider::LlmProvider;
use crate::adapters::anthropic::AnthropicProvider;
use crate::adapters::openai::OpenAiProvider;
use crate::assets::ContextStore;
use crate::config::{ResponseServiceKind, ServerConfig};
use crate::tools::ToolRegistry;
use std::sync::{Arc, Mutex};

/// What every service shares: where prompts come from, the tools on offer, and the LLM clients (one per process, built on
/// first use, so a call does not pay for a new connection pool).
pub struct ServiceDeps {
    pub contexts: Arc<ContextStore>,
    pub tools: Arc<ToolRegistry>,
    openai: Mutex<Option<Arc<dyn LlmProvider>>>,
    anthropic: Mutex<Option<Arc<dyn LlmProvider>>>,
}

impl ServiceDeps {
    pub fn new(contexts: Arc<ContextStore>, tools: Arc<ToolRegistry>) -> Self {
        Self { contexts, tools, openai: Mutex::new(None), anthropic: Mutex::new(None) }
    }

    /// Use this provider instead of building one from the config (tests).
    pub fn with_openai_provider(self, provider: Arc<dyn LlmProvider>) -> Self {
        *self.openai.lock().unwrap() = Some(provider);
        self
    }

    /// Use this provider instead of building one from the config (tests).
    pub fn with_anthropic_provider(self, provider: Arc<dyn LlmProvider>) -> Self {
        *self.anthropic.lock().unwrap() = Some(provider);
        self
    }

    fn anthropic_provider(&self, config: &ServerConfig) -> Result<Arc<dyn LlmProvider>, String> {
        let mut slot = self.anthropic.lock().unwrap();
        if let Some(provider) = slot.as_ref() {
            return Ok(provider.clone());
        }
        let provider: Arc<dyn LlmProvider> = Arc::new(AnthropicProvider::new(config)?);
        *slot = Some(provider.clone());
        Ok(provider)
    }

    fn openai_provider(&self, config: &ServerConfig) -> Result<Arc<dyn LlmProvider>, String> {
        let mut slot = self.openai.lock().unwrap();
        if let Some(provider) = slot.as_ref() {
            return Ok(provider.clone());
        }
        let provider: Arc<dyn LlmProvider> = Arc::new(OpenAiProvider::new(config)?);
        *slot = Some(provider.clone());
        Ok(provider)
    }
}

pub fn create_response_service(config: &ServerConfig, deps: &ServiceDeps) -> Result<Arc<dyn Service>, String> {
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
        ResponseServiceKind::OpenAi => {
            let provider = deps.openai_provider(config)?;
            Ok(Arc::new(OpenAiService::new(provider, deps.contexts.clone(), deps.tools.clone(), config.openai_effort.clone())))
        }
        ResponseServiceKind::Anthropic => {
            let provider = deps.anthropic_provider(config)?;
            Ok(Arc::new(AnthropicService::new(provider, deps.contexts.clone(), deps.tools.clone(), config.anthropic_effort.clone())))
        }
    }
}

#[cfg(test)]
mod tests {
    //! `createResponseService.test.ts`. A service's type is not observable behind `dyn Service`, so these check that the right
    //! kind is built by what it does, and that the errors read as they did.
    use super::*;
    use crate::service::{CallEvent, ServiceOutput};

    fn deps() -> ServiceDeps {
        ServiceDeps::new(
            Arc::new(ContextStore::new(std::env::temp_dir().join("factory-test-no-assets"), None)),
            Arc::new(ToolRegistry::new()),
        )
    }

    fn collect(service: &Arc<dyn Service>) -> Arc<Mutex<Vec<String>>> {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = seen.clone();
        service.create_response_handler(Arc::new(move |o| {
            if let ServiceOutput::Error(m) = o {
                log.lock().unwrap().push(m);
            }
        }));
        seen
    }

    #[tokio::test]
    async fn builds_an_openai_service_for_openai() {
        let config = ServerConfig::for_testing();
        assert_eq!(config.response_service, ResponseServiceKind::OpenAi);
        let service = create_response_service(&config, &deps()).unwrap();
        // The OpenAI service reads its prompt (and fails here, with no assets) where the others would not.
        let errors = collect(&service);
        let result = service.handle_event(CallEvent::Prompt { text: "hi".into(), lang: None }).unwrap().await.unwrap();
        assert!(result.is_err());
        assert_eq!(errors.lock().unwrap().len(), 1);
    }

    #[test]
    fn builds_an_http_bot_service_for_http() {
        let mut config = ServerConfig::for_testing();
        config.response_service = ResponseServiceKind::Http;
        config.http_bot_url = Some("http://bot.test/chat".into());
        assert!(create_response_service(&config, &deps()).is_ok());
    }

    #[test]
    fn rejects_http_without_http_bot_url() {
        let mut config = ServerConfig::for_testing();
        config.response_service = ResponseServiceKind::Http;
        config.http_bot_url = None;
        assert_eq!(create_response_service(&config, &deps()).err().unwrap(), "HTTP_BOT_URL is required when RESPONSE_SERVICE_TYPE=http");
    }

    #[test]
    fn parses_the_service_type_case_and_space_insensitively_and_rejects_an_unknown_kind() {
        assert_eq!(ResponseServiceKind::parse(Some(" OpenAI ")).unwrap(), ResponseServiceKind::OpenAi);
        assert_eq!(ResponseServiceKind::parse(None).unwrap(), ResponseServiceKind::OpenAi);
        assert_eq!(
            ResponseServiceKind::parse(Some("llama")).unwrap_err().to_string(),
            "Unknown RESPONSE_SERVICE_TYPE 'llama'. Expected one of: openai, anthropic, http"
        );
    }

    #[tokio::test]
    async fn builds_an_anthropic_service_for_anthropic() {
        let mut config = ServerConfig::for_testing();
        config.response_service = ResponseServiceKind::Anthropic;
        let service = create_response_service(&config, &deps()).unwrap();
        // Like OpenAI's, the Anthropic service loads its prompt on a prompt and fails here, with no assets.
        let errors = collect(&service);
        let result = service.handle_event(CallEvent::Prompt { text: "hi".into(), lang: None }).unwrap().await.unwrap();
        assert!(result.is_err());
        assert_eq!(errors.lock().unwrap().len(), 1);
    }
}
