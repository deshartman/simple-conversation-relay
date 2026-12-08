//! Shared application state: the immutable config and caches, the server-owned ports, and the per-process maps.
use crate::adapters::twilio::{
    rest::KitRest,
    signature::{AllowAll, KitSignature},
};
use crate::assets::{CachedAssets, ContextStore};
use crate::config::ServerConfig;
use crate::http::guards::RateLimiter;
use crate::twilio::{SignatureValidator, TwilioRest};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an unclaimed `param_data` entry survives. Entries are normally deleted when the call's WebSocket closes; this
/// bounds the map for outbound calls that are never answered. Swept lazily inside `POST /outboundCall`, as in Node.
pub const PARAMETER_DATA_TTL: Duration = Duration::from_secs(60 * 60);

/// Hooks for tests; the real server uses the defaults.
#[derive(Default)]
pub struct Overrides {
    /// Replace the Twilio REST adapter (a proxy to the fake Twilio, a capture).
    pub twilio_rest: Option<Arc<dyn TwilioRest>>,
}

/// Live WebSocket sessions by call SID. Phase 3 puts the session handles here; until then it is always empty.
#[derive(Default)]
pub struct SessionRegistry {
    sessions: Mutex<HashMap<String, ()>>,
}

impl SessionRegistry {
    pub fn contains(&self, call_sid: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(call_sid)
    }
}

pub struct Inner {
    pub config: ServerConfig,
    pub assets: CachedAssets,
    pub contexts: ContextStore,
    pub twilio_rest: Arc<dyn TwilioRest>,
    pub signature: Arc<dyn SignatureValidator>,
    pub outbound_limiter: RateLimiter,
    /// `callReference` -> the properties an outbound call was placed with (and when).
    pub param_data: Mutex<HashMap<String, (Value, Instant)>>,
    pub ws_sessions: SessionRegistry,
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

        let contexts = ContextStore::new(config.assets_dir.clone(), assets.initial_context_key());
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
        Ok(AppState(Arc::new(Inner {
            config,
            assets,
            contexts,
            twilio_rest,
            signature,
            outbound_limiter,
            param_data: Mutex::default(),
            ws_sessions: SessionRegistry::default(),
        })))
    }
}
