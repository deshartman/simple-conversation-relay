//! `CachedAssetsService`: the transport's server config, parsed once at startup and cached for the life of the process.
//!
//! Holds only Conversation Relay side configuration (TwiML settings, languages, silence and listen-mode defaults).
//! LLM contexts live in [`ContextStore`](super::ContextStore).
use super::loader;
use crate::config::ServerConfig;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct SilenceDetection {
    pub enabled: bool,
    pub seconds_threshold: f64,
    pub messages: Vec<String>,
}

impl SilenceDetection {
    /// Silence detection runs only from config values: `enabled` and a positive `secondsThreshold`. The session (builds
    /// the timer) and the TwiML builder (adds speaker events, which the timer needs) both decide from this.
    pub fn is_on(&self) -> bool {
        self.enabled && self.seconds_threshold > 0.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveAssets {
    pub silence_detection: SilenceDetection,
    pub listen_mode_enabled: bool,
}

#[derive(Debug)]
pub struct CachedAssets {
    server_config: Value,
    conversation_relay_config: Map<String, Value>,
    /// Declared `<Language>` entries by code. A later duplicate replaces the earlier entry in place (a JS `Map`).
    languages: Vec<(String, Value)>,
}

impl CachedAssets {
    /// Load `serverConfig.json` and cache it. Errors are the messages the Node server put in its fatal startup line.
    pub async fn initialize(config: &ServerConfig) -> Result<Self, String> {
        tracing::info!(target: "CachedAssetsService", "Initializing cache...");
        let loader_type = loader::read_asset_loader_type(&config.assets_dir).await;
        tracing::info!(target: "CachedAssetsService", "Creating {loader_type} asset loader");
        if loader_type != "file" {
            let m = format!("Unsupported asset loader type '{loader_type}' — only 'file' is supported (Twilio Sync loading was removed)");
            tracing::error!(target: "CachedAssetsService", "Failed to create asset loader: {m}");
            return Err(m);
        }
        let server_config = loader::load_server_config(&config.assets_dir).await.inspect_err(|m| {
            tracing::error!(target: "CachedAssetsService", "Failed to initialize: {m}");
        })?;
        Ok(Self::from_server_config(server_config))
    }

    pub fn from_server_config(server_config: Value) -> Self {
        let configuration = server_config.get("ConversationRelay").and_then(|c| c.get("Configuration"));
        let conversation_relay_config = configuration.and_then(Value::as_object).cloned().unwrap_or_default();
        let mut languages: Vec<(String, Value)> = vec![];
        if let Some(Value::Array(list)) = configuration.and_then(|c| c.get("languages")) {
            for entry in list {
                let Some(code) = entry.get("code").filter(|c| crate::js::truthy(c)) else { continue };
                let code = crate::js::js_string(code);
                match languages.iter_mut().find(|(c, _)| *c == code) {
                    Some(slot) => slot.1 = entry.clone(),
                    None => languages.push((code, entry.clone())),
                }
            }
        }
        tracing::info!(target: "CachedAssetsService", "Cache initialized: {} languages", languages.len());
        Self { server_config, conversation_relay_config, languages }
    }

    /// `ConversationRelay.Configuration` (an empty object when absent).
    pub fn conversation_relay_config(&self) -> &Map<String, Value> {
        &self.conversation_relay_config
    }

    /// Declared languages, in declaration order.
    pub fn languages(&self) -> &[(String, Value)] {
        &self.languages
    }

    pub fn language(&self, code: &str) -> Option<&Value> {
        self.languages.iter().find(|(c, _)| c == code).map(|(_, v)| v)
    }

    /// `AssetLoader.initialContext`: the context key calls start on, or `None` when unset, empty or not a string.
    pub fn initial_context_key(&self) -> Option<String> {
        let key = self.server_config.get("AssetLoader")?.get("initialContext")?.as_str()?.trim();
        (!key.is_empty()).then(|| key.to_string())
    }

    pub fn server_config(&self) -> &Value {
        &self.server_config
    }

    /// Transport defaults for a session. Errors when `Server` is missing, as the Node code threw on `Server.ListenMode`.
    pub fn active_assets(&self) -> Result<ActiveAssets, String> {
        let silence = self.silence_detection()?;
        let server = self.server_config.get("Server").ok_or("Cannot read properties of undefined (reading 'ListenMode')")?;
        let listen = server.get("ListenMode").filter(|v| !v.is_null());
        let listen_mode_enabled = listen.map(|l| l.get("enabled").is_some_and(crate::js::truthy)).unwrap_or(false);
        Ok(ActiveAssets { silence_detection: silence, listen_mode_enabled })
    }

    /// The `SilenceDetection` section. A missing section means no silence detection.
    pub fn silence_detection(&self) -> Result<SilenceDetection, String> {
        let cr = self.server_config.get("ConversationRelay").ok_or("Cannot read properties of undefined (reading 'SilenceDetection')")?;
        Ok(match cr.get("SilenceDetection").filter(|v| !v.is_null()) {
            Some(s) => SilenceDetection {
                enabled: s.get("enabled").is_some_and(crate::js::truthy),
                seconds_threshold: s.get("secondsThreshold").and_then(Value::as_f64).unwrap_or(f64::NAN),
                messages: s
                    .get("messages")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(crate::js::js_string).collect())
                    .unwrap_or_default(),
            },
            None => SilenceDetection { enabled: false, seconds_threshold: 0.0, messages: vec![] },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn with_asset_loader(asset_loader: Option<Value>) -> CachedAssets {
        let mut sc = json!({});
        if let Some(a) = asset_loader {
            sc["AssetLoader"] = a;
        }
        CachedAssets::from_server_config(sc)
    }

    #[test]
    fn returns_the_configured_key_trimmed() {
        assert_eq!(
            with_asset_loader(Some(json!({"assetLoaderType": "file", "initialContext": " sales "}))).initial_context_key().as_deref(),
            Some("sales")
        );
    }

    #[test]
    fn is_none_when_unset_empty_or_not_a_string_so_the_built_in_default_applies() {
        assert_eq!(with_asset_loader(Some(json!({"assetLoaderType": "file"}))).initial_context_key(), None);
        assert_eq!(with_asset_loader(Some(json!({"assetLoaderType": "file", "initialContext": ""}))).initial_context_key(), None);
        assert_eq!(with_asset_loader(Some(json!({"assetLoaderType": "file", "initialContext": 42}))).initial_context_key(), None);
        assert_eq!(with_asset_loader(None).initial_context_key(), None);
    }

    #[tokio::test]
    async fn reads_the_shipped_server_config_json_as_default_context() {
        let mut cfg = ServerConfig::for_testing();
        cfg.assets_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let assets = CachedAssets::initialize(&cfg).await.unwrap();
        assert_eq!(assets.initial_context_key().as_deref(), Some("defaultContext"));
        assert_eq!(assets.languages().len(), 4);
    }

    #[test]
    fn a_later_duplicate_language_replaces_the_earlier_entry_in_place() {
        let a = CachedAssets::from_server_config(json!({"ConversationRelay": {"Configuration": {"languages": [
            {"code": "a", "voice": "1"}, {"code": "b"}, {"code": "a", "voice": "2"}, {"voice": "no code"}]}}}));
        let codes: Vec<_> = a.languages().iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, ["a", "b"]);
        assert_eq!(a.language("a").unwrap()["voice"], "2");
    }

    #[test]
    fn active_assets_default_when_sections_are_absent_and_error_without_server() {
        let a = CachedAssets::from_server_config(json!({"ConversationRelay": {}, "Server": {}}));
        let active = a.active_assets().unwrap();
        assert!(!active.silence_detection.enabled);
        assert_eq!(active.silence_detection.seconds_threshold, 0.0);
        assert!(!active.listen_mode_enabled);
        assert!(CachedAssets::from_server_config(json!({"AssetLoader": {}})).active_assets().is_err());
    }

    // Mirrors CachedAssetsService.test.ts: 'a missing SilenceDetection section means no silence detection'.
    #[test]
    fn a_missing_silence_detection_section_means_no_silence_detection() {
        let a = CachedAssets::from_server_config(json!({"ConversationRelay": {"Configuration": {}}, "Server": {}}));
        let s = a.active_assets().unwrap().silence_detection;
        assert!(!s.enabled);
        assert!(!s.is_on());
    }
}
