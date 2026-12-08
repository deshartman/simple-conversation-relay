//! Shared application state: the immutable config and caches, the server-owned ports, and the per-process maps.
use crate::adapters::twilio::{
    rest::KitRest,
    signature::{AllowAll, KitSignature},
};
use crate::assets::{CachedAssets, ContextStore};
use crate::config::ServerConfig;
use crate::http::guards::RateLimiter;
use crate::relay::actor::SessionHandle;
use crate::service::{Service, ServiceDeps, create_response_service};
use crate::tools::build_default_registry;
use crate::twilio::{SignatureValidator, TwilioRest};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an unclaimed `param_data` entry survives. Entries are normally deleted when the call's WebSocket closes; this
/// bounds the map for outbound calls that are never answered. Swept lazily inside `POST /outboundCall`, as in Node.
pub const PARAMETER_DATA_TTL: Duration = Duration::from_secs(60 * 60);

/// How long a `/conversation` session may sit unused before it is dropped; every use refreshes it.
pub const CONVERSATION_SESSION_TTL: Duration = Duration::from_secs(30 * 60);

/// Hooks for tests; the real server uses the defaults.
#[derive(Default)]
pub struct Overrides {
    /// Replace the Twilio REST adapter (a proxy to the fake Twilio, a capture).
    pub twilio_rest: Option<Arc<dyn TwilioRest>>,
}

/// Live WebSocket sessions by call SID (`wsSessionsMap`). A second socket with the same SID replaces the first's entry,
/// and either one closing removes it, as in Node.
#[derive(Default)]
pub struct SessionRegistry {
    sessions: Mutex<HashMap<String, SessionHandle>>,
}

impl SessionRegistry {
    pub fn insert(&self, call_sid: String, handle: SessionHandle) {
        self.sessions.lock().unwrap().insert(call_sid, handle);
    }

    pub fn get(&self, call_sid: &str) -> Option<SessionHandle> {
        self.sessions.lock().unwrap().get(call_sid).cloned()
    }

    pub fn remove(&self, call_sid: &str) {
        self.sessions.lock().unwrap().remove(call_sid);
    }

    pub fn len(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A `/conversation` service and when it was last used.
pub type ConversationSession = (Arc<dyn Service>, tokio::time::Instant);

pub struct Inner {
    pub config: ServerConfig,
    pub assets: CachedAssets,
    pub contexts: Arc<ContextStore>,
    pub twilio_rest: Arc<dyn TwilioRest>,
    /// What every response service shares: prompts, tools and the LLM client.
    pub service_deps: ServiceDeps,
    pub signature: Arc<dyn SignatureValidator>,
    pub outbound_limiter: RateLimiter,
    /// `callReference` -> the properties an outbound call was placed with (and when).
    pub param_data: Mutex<HashMap<String, (Value, Instant)>>,
    pub ws_sessions: SessionRegistry,
    /// `/conversation` sessions by id (`conversationSessionMap`) and when each was last used. Node never evicted these;
    /// v5 drops one idle for `CONVERSATION_SESSION_TTL` (plan section 9.2). Tokio's clock, so tests can pause it.
    pub conversation_sessions: Mutex<HashMap<String, ConversationSession>>,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    /// A response service for one call (or one `/conversation` session).
    pub fn create_service(&self) -> Result<Arc<dyn Service>, String> {
        create_response_service(&self.config, &self.service_deps)
    }

    /// Startup, in the order Node did it: assets cache, Twilio, the initial context (a misspelt or missing one stops
    /// startup, not the first call), then the rest. The error is the text of the fatal startup line.
    pub async fn initialize(config: ServerConfig, overrides: Overrides) -> Result<Self, String> {
        let assets = CachedAssets::initialize(&config).await?;
        tracing::info!(target: "Server", "CachedAssetsService initialized");

        let twilio_rest: Arc<dyn TwilioRest> = match overrides.twilio_rest {
            Some(r) => r,
            None => Arc::new(KitRest::new(&config, None)?),
        };
        tracing::info!(target: "TwilioService", "TwilioService initialized");
        tracing::info!(target: "Server", "TwilioService initialized");

        let contexts = Arc::new(ContextStore::new(config.assets_dir.clone(), assets.initial_context_key()));
        contexts.get_default().await.map_err(|e| format!("serverConfig.json AssetLoader.initialContext: {e}"))?;
        tracing::info!(target: "Server", "All services initialized");

        let signature: Arc<dyn SignatureValidator> = if config.validate_twilio_webhooks {
            tracing::info!(target: "TwilioSignature", "Validating Twilio signatures against https://{}", config.server_base_url);
            Arc::new(KitSignature::new(&config.twilio_auth_token))
        } else {
            tracing::info!(
                target: "TwilioSignature",
                "Signature validation DISABLED (TWILIO_VALIDATE_WEBHOOKS=false) — Twilio webhooks are unauthenticated"
            );
            Arc::new(AllowAll)
        };
        let outbound_limiter = RateLimiter::new(config.outbound_rate_limit_per_minute);
        // The tools on offer are fixed at startup, as in Node (a new context file needs a restart).
        let tools = Arc::new(build_default_registry(&config, &contexts, twilio_rest.clone()));
        let service_deps = ServiceDeps::new(contexts.clone(), tools);
        Ok(AppState(Arc::new(Inner {
            config,
            assets,
            contexts,
            twilio_rest,
            service_deps,
            signature,
            outbound_limiter,
            param_data: Mutex::default(),
            ws_sessions: SessionRegistry::default(),
            conversation_sessions: Mutex::default(),
        })))
    }
}
