//! Centralised configuration (`ServerConfig.ts`): every environment variable is read and validated at startup.
//!
//! `from_lookup` is pure (a closure stands in for the environment) so tests and the in-process replay harness never
//! touch the real environment. `from_env` adds the env-file rules: the file is chosen from `NODE_ENV` and read from
//! the working directory; real environment variables win over the file (dotenv's default).
use crate::js::positive_integer;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseServiceKind {
    OpenAi,
    Anthropic,
    Http,
}

impl ResponseServiceKind {
    pub const ALL: [(&'static str, ResponseServiceKind); 3] =
        [("openai", Self::OpenAi), ("anthropic", Self::Anthropic), ("http", Self::Http)];

    /// Throws on an unknown value, so a typo fails at startup rather than per call.
    pub fn parse(raw: Option<&str>) -> Result<Self, ConfigError> {
        let normalised = raw.map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty()).unwrap_or_else(|| "openai".into());
        Self::ALL.iter().find(|(n, _)| *n == normalised).map(|(_, k)| *k).ok_or_else(|| {
            ConfigError(format!(
                "Unknown RESPONSE_SERVICE_TYPE '{}'. Expected one of: {}",
                raw.unwrap_or(""),
                Self::ALL.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
            ))
        })
    }

    /// Env vars that must be set for the chosen service.
    pub fn required_env(self) -> &'static [&'static str] {
        match self {
            Self::OpenAi => &["OPENAI_API_KEY"],
            Self::Anthropic => &["ANTHROPIC_API_KEY"],
            Self::Http => &["HTTP_BOT_URL"],
        }
    }
}

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const OPENAI_EFFORTS: [&str; 6] = ["none", "minimal", "low", "medium", "high", "xhigh"];

fn parse_effort(raw: Option<&str>) -> Result<String, ConfigError> {
    let effort = raw.filter(|r| !r.is_empty()).unwrap_or("low");
    if ["low", "medium", "high"].contains(&effort) {
        return Ok(effort.into());
    }
    Err(ConfigError(format!("Unknown ANTHROPIC_EFFORT '{}' (valid: low, medium, high)", raw.unwrap_or(""))))
}

/// Unset (or empty) means the default; anything but a positive integer is an error naming the setting.
fn parse_positive_int(name: &str, raw: Option<&str>, fallback: u64, max: Option<u64>) -> Result<u64, ConfigError> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else { return Ok(fallback) };
    positive_integer(raw, max.map(|m| m as f64)).ok_or_else(|| {
        ConfigError(format!(
            "Invalid {name} '{raw}'. Expected a positive integer{}",
            max.map(|m| format!(" up to {m}")).unwrap_or_default()
        ))
    })
}

/// Unset means "don't send it" (non-reasoning models reject the parameter).
fn parse_openai_effort(raw: Option<&str>) -> Result<Option<String>, ConfigError> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else { return Ok(None) };
    if !OPENAI_EFFORTS.contains(&raw) {
        return Err(ConfigError(format!("Unknown OPENAI_EFFORT '{raw}'. Expected one of: {}", OPENAI_EFFORTS.join(", "))));
    }
    Ok(Some(raw.into()))
}

/// The env file for a `NODE_ENV` (unset means `development`): `.env.prod`, `.env.dev` or `.env`.
pub fn env_file_for(node_env: &str) -> &'static str {
    match node_env {
        "production" | "prod" => ".env.prod",
        "development" | "dev" => ".env.dev",
        _ => ".env",
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub server_base_url: String,
    pub node_env: String,
    pub response_service: ResponseServiceKind,
    pub openai_api_key: String,
    pub openai_model: String,
    pub openai_effort: Option<String>,
    /// OpenAI-compatible endpoint; point at a proxy (e.g. LiteLLM) to use its virtual keys.
    pub openai_base_url: String,
    /// `OPENAI_ORG_ID` / `OPENAI_PROJECT_ID`: Node's SDK reads them from `process.env`, which dotenv fills from the env file.
    pub openai_org_id: Option<String>,
    pub openai_project_id: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub anthropic_model: String,
    pub anthropic_max_tokens: u64,
    pub anthropic_effort: String,
    pub anthropic_base_url: String,
    pub http_bot_url: Option<String>,
    pub http_bot_auth_header: String,
    pub http_bot_api_key: Option<String>,
    pub http_bot_timeout_ms: u64,
    pub http_bot_error_message: String,
    pub twilio_account_sid: String,
    pub twilio_auth_token: String,
    pub twilio_from_number: String,
    pub twilio_edge: Option<String>,
    pub twilio_region: Option<String>,
    pub asset_loader_type: String,
    /// Only the exact string `false` disables signature checks.
    pub validate_twilio_webhooks: bool,
    /// Bearer token for `POST /outboundCall`; unset or empty means the route answers 503.
    pub outbound_api_key: Option<String>,
    pub outbound_rate_limit_per_minute: u64,
    /// Where `serverConfig.json` and the `*.md` contexts live (`ASSETS_DIR`, default `./assets`, relative to the cwd `server/`).
    pub assets_dir: PathBuf,
    /// Test hook (`TWILIO_API_BASE_URL`, default unset): send Twilio REST calls to this origin instead of api.twilio.com.
    pub twilio_api_base_url: Option<String>,
}

impl ServerConfig {
    /// Load from the process environment and the env file chosen by `NODE_ENV`, read from the working directory.
    pub fn from_env() -> Result<Self, ConfigError> {
        let real: HashMap<String, String> = std::env::vars().collect();
        let node_env = real.get("NODE_ENV").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| "development".into());
        let file = env_file_for(&node_env);
        let from_file = super::dotenv::load(file);
        tracing::info!(target: "ServerConfig", "Loading configuration from {file} (NODE_ENV={node_env})");
        Self::from_lookup(&|k| real.get(k).or_else(|| from_file.get(k)).cloned())
    }

    /// Validate the environment as seen through `get` (unset variables are `None`; empty strings are kept).
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let node_env = get("NODE_ENV").filter(|v| !v.is_empty()).unwrap_or_else(|| "development".into());
        let response_service = ResponseServiceKind::parse(get("RESPONSE_SERVICE_TYPE").as_deref())?;
        let required =
            ["SERVER_BASE_URL", "ACCOUNT_SID", "AUTH_TOKEN", "FROM_NUMBER"].iter().chain(response_service.required_env()).copied();
        let missing: Vec<&str> = required.filter(|k| get(k).is_none_or(|v| v.is_empty())).collect();
        if !missing.is_empty() {
            return Err(ConfigError(format!("Missing required environment variables: {}", missing.join(", "))));
        }
        let or = |k: &str, d: &str| get(k).filter(|v| !v.is_empty()).unwrap_or_else(|| d.to_string());
        // Evaluated in the order the TypeScript constructor call evaluated them, so the first invalid value reported matches.
        let port = parse_positive_int("PORT", get("PORT").as_deref(), 3000, Some(65535))? as u16;
        let anthropic_max_tokens = parse_positive_int("ANTHROPIC_MAX_TOKENS", get("ANTHROPIC_MAX_TOKENS").as_deref(), 1024, None)?;
        let anthropic_effort = parse_effort(get("ANTHROPIC_EFFORT").as_deref())?;
        let http_bot_timeout_ms = parse_positive_int("HTTP_BOT_TIMEOUT_MS", get("HTTP_BOT_TIMEOUT_MS").as_deref(), 8000, None)?;
        let openai_effort = parse_openai_effort(get("OPENAI_EFFORT").as_deref())?;
        let outbound_rate_limit_per_minute =
            parse_positive_int("OUTBOUND_RATE_LIMIT_PER_MINUTE", get("OUTBOUND_RATE_LIMIT_PER_MINUTE").as_deref(), 30, None)?;
        Ok(ServerConfig {
            port,
            server_base_url: get("SERVER_BASE_URL").unwrap_or_default(),
            node_env,
            response_service,
            openai_api_key: get("OPENAI_API_KEY").unwrap_or_default(),
            openai_model: or("OPENAI_MODEL", "gpt-4o"),
            openai_effort,
            openai_base_url: or("OPENAI_BASE_URL", DEFAULT_OPENAI_BASE_URL),
            openai_org_id: get("OPENAI_ORG_ID").filter(|v| !v.is_empty()),
            openai_project_id: get("OPENAI_PROJECT_ID").filter(|v| !v.is_empty()),
            anthropic_api_key: get("ANTHROPIC_API_KEY"),
            anthropic_model: or("ANTHROPIC_MODEL", "claude-sonnet-5-5"),
            anthropic_max_tokens,
            anthropic_effort,
            anthropic_base_url: or("ANTHROPIC_BASE_URL", DEFAULT_ANTHROPIC_BASE_URL),
            http_bot_url: get("HTTP_BOT_URL"),
            http_bot_auth_header: or("HTTP_BOT_AUTH_HEADER", "Authorization"),
            http_bot_api_key: get("HTTP_BOT_API_KEY"),
            http_bot_timeout_ms,
            http_bot_error_message: or("HTTP_BOT_ERROR_MESSAGE", "Sorry, I'm having trouble right now. Please try again."),
            twilio_account_sid: get("ACCOUNT_SID").unwrap_or_default(),
            twilio_auth_token: get("AUTH_TOKEN").unwrap_or_default(),
            twilio_from_number: get("FROM_NUMBER").unwrap_or_default(),
            twilio_edge: get("TWILIO_EDGE"),
            twilio_region: get("TWILIO_REGION"),
            asset_loader_type: or("ASSET_LOADER_TYPE", "file"),
            // Opt-out rather than opt-in: signature checking is the default.
            validate_twilio_webhooks: get("TWILIO_VALIDATE_WEBHOOKS").as_deref() != Some("false"),
            // Deliberately no default: an absent key must disable the route, not fall back to something guessable.
            outbound_api_key: get("OUTBOUND_API_KEY"),
            outbound_rate_limit_per_minute,
            assets_dir: PathBuf::from(or("ASSETS_DIR", "assets")),
            twilio_api_base_url: get("TWILIO_API_BASE_URL").filter(|v| !v.is_empty()),
        })
    }

    /// Safe defaults for tests, like `ServerConfig.forTesting()`; override fields on the returned value.
    pub fn for_testing() -> Self {
        ServerConfig {
            port: 3000,
            server_base_url: "http://localhost:3000".into(),
            node_env: "test".into(),
            response_service: ResponseServiceKind::OpenAi,
            openai_api_key: "test-openai-key".into(),
            openai_model: "gpt-4o".into(),
            openai_effort: None,
            openai_base_url: DEFAULT_OPENAI_BASE_URL.into(),
            openai_org_id: None,
            openai_project_id: None,
            anthropic_api_key: Some("test-anthropic-key".into()),
            anthropic_model: "claude-sonnet-5-5".into(),
            anthropic_max_tokens: 1024,
            anthropic_effort: "low".into(),
            anthropic_base_url: DEFAULT_ANTHROPIC_BASE_URL.into(),
            http_bot_url: None,
            http_bot_auth_header: "Authorization".into(),
            http_bot_api_key: None,
            http_bot_timeout_ms: 8000,
            http_bot_error_message: "Sorry, I'm having trouble right now. Please try again.".into(),
            twilio_account_sid: "test-twilio-sid".into(),
            twilio_auth_token: "test-twilio-token".into(),
            twilio_from_number: "+15555555555".into(),
            twilio_edge: None,
            twilio_region: None,
            asset_loader_type: "file".into(),
            validate_twilio_webhooks: false,
            outbound_api_key: None,
            outbound_rate_limit_per_minute: 30,
            assets_dir: PathBuf::from("assets"),
            twilio_api_base_url: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An environment of exactly these variables (the Vitest suite cleared `process.env` before each test).
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    fn load(pairs: &[(&str, &str)]) -> Result<ServerConfig, ConfigError> {
        ServerConfig::from_lookup(&env(pairs))
    }

    fn err(pairs: &[(&str, &str)]) -> String {
        load(pairs).unwrap_err().to_string()
    }

    /// The `.env.test-complete` fixture of the Vitest suite (an untracked dotenv file), as an in-memory environment.
    const COMPLETE: [(&str, &str); 11] = [
        ("PORT", "4000"),
        ("SERVER_BASE_URL", "http://test.localhost:4000"),
        ("OPENAI_API_KEY", "test-openai-key-123"),
        ("OPENAI_MODEL", "gpt-4o-test"),
        ("ACCOUNT_SID", "ACtest0000"),
        ("AUTH_TOKEN", "test-auth-token-123"),
        ("FROM_NUMBER", "+15555551234"),
        ("TWILIO_EDGE", "sydney"),
        ("TWILIO_REGION", "australia1"),
        ("ASSET_LOADER_TYPE", "file"),
        ("NODE_ENV", "development"),
    ];
    const MINIMAL: [(&str, &str); 5] = [
        ("SERVER_BASE_URL", "example.test"),
        ("OPENAI_API_KEY", "k"),
        ("ACCOUNT_SID", "AC1"),
        ("AUTH_TOKEN", "t"),
        ("FROM_NUMBER", "+61400000000"),
    ];

    fn with<'a>(base: &[(&'a str, &'a str)], extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        base.iter().chain(extra).copied().collect()
    }

    // ---- OpenAI reasoning effort
    #[test]
    fn leaves_openai_effort_undefined_when_unset() {
        assert_eq!(load(&MINIMAL).unwrap().openai_effort, None);
    }

    #[test]
    fn reads_openai_effort_from_the_environment() {
        assert_eq!(load(&with(&MINIMAL, &[("OPENAI_EFFORT", "low")])).unwrap().openai_effort.as_deref(), Some("low"));
    }

    #[test]
    fn fails_at_startup_on_an_unknown_effort() {
        assert!(err(&with(&MINIMAL, &[("OPENAI_EFFORT", "fast")])).contains("Unknown OPENAI_EFFORT 'fast'"));
    }

    #[test]
    fn defaults_openai_base_url_to_the_public_openai_api() {
        assert_eq!(load(&MINIMAL).unwrap().openai_base_url, "https://api.openai.com/v1");
    }

    #[test]
    fn reads_openai_base_url_from_the_environment_e_g_a_litellm_proxy() {
        let c = load(&with(&MINIMAL, &[("OPENAI_BASE_URL", "https://litellm.example.test/v1")])).unwrap();
        assert_eq!(c.openai_base_url, "https://litellm.example.test/v1");
    }

    // ---- fromEnv()
    #[test]
    fn from_env_should_load_complete_configuration_from_environment() {
        let c = load(&COMPLETE).unwrap();
        assert_eq!(c.port, 4000);
        assert_eq!(c.server_base_url, "http://test.localhost:4000");
        assert_eq!(c.node_env, "development");
        assert_eq!(c.openai_api_key, "test-openai-key-123");
        assert_eq!(c.openai_model, "gpt-4o-test");
        assert_eq!(c.twilio_account_sid, "ACtest0000");
        assert_eq!(c.twilio_auth_token, "test-auth-token-123");
        assert_eq!(c.twilio_from_number, "+15555551234");
        assert_eq!(c.twilio_edge.as_deref(), Some("sydney"));
        assert_eq!(c.twilio_region.as_deref(), Some("australia1"));
        assert_eq!(c.asset_loader_type, "file");
    }

    #[test]
    fn from_env_should_load_minimal_configuration_with_defaults() {
        let c = load(&MINIMAL).unwrap();
        assert_eq!(c.port, 3000);
        assert!(!c.server_base_url.is_empty());
        assert_eq!(c.openai_model, "gpt-4o");
        assert_eq!(c.asset_loader_type, "file");
    }

    #[test]
    fn from_env_should_throw_error_when_required_variables_are_missing() {
        assert_eq!(
            err(&[]),
            "Missing required environment variables: SERVER_BASE_URL, ACCOUNT_SID, AUTH_TOKEN, FROM_NUMBER, OPENAI_API_KEY"
        );
        assert_eq!(
            err(&[("SERVER_BASE_URL", "")]),
            "Missing required environment variables: SERVER_BASE_URL, ACCOUNT_SID, AUTH_TOKEN, FROM_NUMBER, OPENAI_API_KEY"
        );
    }

    #[test]
    fn from_env_should_validate_required_fields_exist() {
        let c = load(&COMPLETE).unwrap();
        for v in [&c.server_base_url, &c.openai_api_key, &c.twilio_account_sid, &c.twilio_auth_token, &c.twilio_from_number] {
            assert!(!v.is_empty());
        }
    }

    #[test]
    fn from_env_should_handle_port_as_number() {
        assert_eq!(load(&COMPLETE).unwrap().port, 4000);
    }

    #[test]
    fn from_env_should_default_port_to_3000_if_not_specified() {
        assert_eq!(load(&MINIMAL).unwrap().port, 3000);
    }

    #[test]
    fn from_env_should_set_node_env_from_node_env() {
        assert_eq!(load(&with(&COMPLETE, &[("NODE_ENV", "production")])).unwrap().node_env, "production");
    }

    #[test]
    fn from_env_should_default_node_env_to_development() {
        let without: Vec<_> = COMPLETE.iter().filter(|(k, _)| *k != "NODE_ENV").copied().collect();
        assert_eq!(load(&without).unwrap().node_env, "development");
    }

    #[test]
    fn from_env_should_handle_optional_twilio_edge_region() {
        let c = load(&COMPLETE).unwrap();
        assert_eq!((c.twilio_edge.as_deref(), c.twilio_region.as_deref()), (Some("sydney"), Some("australia1")));
    }

    #[test]
    fn from_env_should_handle_missing_optional_twilio_edge_region() {
        let c = load(&MINIMAL).unwrap();
        assert_eq!((c.twilio_edge, c.twilio_region), (None, None));
    }

    // ---- Twilio webhook signature validation
    #[test]
    fn defaults_to_enabled_when_the_variable_is_unset() {
        assert!(load(&MINIMAL).unwrap().validate_twilio_webhooks);
    }

    #[test]
    fn is_disabled_only_by_the_exact_string_false() {
        assert!(!load(&with(&MINIMAL, &[("TWILIO_VALIDATE_WEBHOOKS", "false")])).unwrap().validate_twilio_webhooks);
    }

    #[test]
    fn stays_enabled_for_any_other_value() {
        // Guards against a typo silently disabling signature checking.
        for value in ["true", "False", "FALSE", "0", "no", ""] {
            assert!(load(&with(&MINIMAL, &[("TWILIO_VALIDATE_WEBHOOKS", value)])).unwrap().validate_twilio_webhooks, "{value}");
        }
    }

    // ---- Outbound call authentication
    #[test]
    fn leaves_outbound_api_key_undefined_when_unset() {
        // Must NOT fall back to a default: an absent key has to disable the route.
        assert_eq!(load(&MINIMAL).unwrap().outbound_api_key, None);
    }

    #[test]
    fn reads_outbound_api_key_from_the_environment() {
        assert_eq!(load(&with(&MINIMAL, &[("OUTBOUND_API_KEY", "sk-abc")])).unwrap().outbound_api_key.as_deref(), Some("sk-abc"));
    }

    #[test]
    fn defaults_the_rate_limit_to_30_per_minute() {
        assert_eq!(load(&MINIMAL).unwrap().outbound_rate_limit_per_minute, 30);
    }

    #[test]
    fn reads_the_rate_limit_from_the_environment() {
        assert_eq!(load(&with(&MINIMAL, &[("OUTBOUND_RATE_LIMIT_PER_MINUTE", "5")])).unwrap().outbound_rate_limit_per_minute, 5);
    }

    // ---- Response service selection
    const BASE: [(&str, &str); 4] =
        [("SERVER_BASE_URL", "example.test"), ("ACCOUNT_SID", "AC1"), ("AUTH_TOKEN", "t"), ("FROM_NUMBER", "+61400000000")];

    #[test]
    fn defaults_to_openai_and_requires_openai_api_key() {
        assert!(err(&BASE).contains("OPENAI_API_KEY"));
        assert_eq!(load(&with(&BASE, &[("OPENAI_API_KEY", "k")])).unwrap().response_service, ResponseServiceKind::OpenAi);
    }

    #[test]
    fn throws_on_an_unknown_response_service_type_listing_the_valid_values() {
        let m = err(&with(&BASE, &[("RESPONSE_SERVICE_TYPE", "bogus")]));
        assert!(m.starts_with("Unknown RESPONSE_SERVICE_TYPE 'bogus'.") && m.ends_with("openai, anthropic, http"), "{m}");
    }

    #[test]
    fn http_requires_http_bot_url_but_not_openai_api_key() {
        let base = with(&BASE, &[("RESPONSE_SERVICE_TYPE", "http")]);
        assert!(err(&base).contains("HTTP_BOT_URL"));
        let c = load(&with(&base, &[("HTTP_BOT_URL", "http://localhost:4000/chat")])).unwrap();
        assert_eq!(c.response_service, ResponseServiceKind::Http);
        assert_eq!(c.openai_api_key, "");
        assert_eq!(c.http_bot_url.as_deref(), Some("http://localhost:4000/chat"));
    }

    #[test]
    fn is_case_insensitive_and_applies_http_bot_defaults() {
        let c = load(&with(&BASE, &[("RESPONSE_SERVICE_TYPE", " HTTP "), ("HTTP_BOT_URL", "http://localhost:4000/chat")])).unwrap();
        assert_eq!(c.response_service, ResponseServiceKind::Http);
        assert_eq!(c.http_bot_auth_header, "Authorization");
        assert_eq!(c.http_bot_api_key, None);
        assert_eq!(c.http_bot_timeout_ms, 8000);
        assert!(c.http_bot_error_message.contains("trouble"));
    }

    #[test]
    fn reads_the_http_bot_settings_from_the_environment() {
        let c = load(&with(
            &BASE,
            &[
                ("RESPONSE_SERVICE_TYPE", "http"),
                ("HTTP_BOT_URL", "http://localhost:4000/chat"),
                ("HTTP_BOT_AUTH_HEADER", "X-Api-Key"),
                ("HTTP_BOT_API_KEY", "abc"),
                ("HTTP_BOT_TIMEOUT_MS", "1500"),
                ("HTTP_BOT_ERROR_MESSAGE", "Oops"),
            ],
        ))
        .unwrap();
        assert_eq!(
            (c.http_bot_auth_header.as_str(), c.http_bot_api_key.as_deref(), c.http_bot_timeout_ms),
            ("X-Api-Key", Some("abc"), 1500)
        );
        assert_eq!(c.http_bot_error_message, "Oops");
    }

    #[test]
    fn for_testing_defaults_to_openai() {
        assert_eq!(ServerConfig::for_testing().response_service, ResponseServiceKind::OpenAi);
    }

    #[test]
    fn rejects_non_positive_integer_values() {
        for name in ["HTTP_BOT_TIMEOUT_MS", "ANTHROPIC_MAX_TOKENS", "PORT", "OUTBOUND_RATE_LIMIT_PER_MINUTE"] {
            for bad in ["abc", "0", "-5", "1.5", "10ms"] {
                let m = err(&with(&BASE, &[("OPENAI_API_KEY", "k"), (name, bad)]));
                assert!(m.starts_with(&format!("Invalid {name} '{bad}'")), "{name} {bad}: {m}");
            }
        }
    }

    #[test]
    fn rejects_a_port_above_65535() {
        assert_eq!(
            err(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("PORT", "65536")])),
            "Invalid PORT '65536'. Expected a positive integer up to 65535"
        );
    }

    #[test]
    fn defaults_port_to_3000_and_outbound_rate_limit_per_minute_to_30() {
        let c = load(&with(&BASE, &[("OPENAI_API_KEY", "k")])).unwrap();
        assert_eq!((c.port, c.outbound_rate_limit_per_minute), (3000, 30));
    }

    #[test]
    fn accepts_port_8080_and_65535() {
        for port in ["8080", "65535"] {
            assert_eq!(load(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("PORT", port)])).unwrap().port, port.parse::<u16>().unwrap());
        }
    }

    #[test]
    fn applies_the_defaults_when_http_bot_timeout_ms_and_anthropic_max_tokens_are_unset_or_empty() {
        let c = load(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("HTTP_BOT_TIMEOUT_MS", "")])).unwrap();
        assert_eq!((c.http_bot_timeout_ms, c.anthropic_max_tokens), (8000, 1024));
    }

    #[test]
    fn reads_anthropic_max_tokens_from_the_environment() {
        assert_eq!(load(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("ANTHROPIC_MAX_TOKENS", "2048")])).unwrap().anthropic_max_tokens, 2048);
    }

    #[test]
    fn the_first_invalid_value_in_constructor_order_is_the_one_reported() {
        let m = err(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("OUTBOUND_RATE_LIMIT_PER_MINUTE", "x"), ("PORT", "y")]));
        assert!(m.starts_with("Invalid PORT"), "{m}");
    }

    // ---- forTesting()
    #[test]
    fn for_testing_should_create_test_config_with_default_values() {
        let c = ServerConfig::for_testing();
        assert_eq!((c.port, c.server_base_url.as_str(), c.node_env.as_str()), (3000, "http://localhost:3000", "test"));
        assert_eq!((c.openai_api_key.as_str(), c.openai_model.as_str()), ("test-openai-key", "gpt-4o"));
        assert_eq!(
            (c.twilio_account_sid.as_str(), c.twilio_auth_token.as_str(), c.twilio_from_number.as_str()),
            ("test-twilio-sid", "test-twilio-token", "+15555555555")
        );
        assert_eq!(c.asset_loader_type, "file");
    }

    #[test]
    fn for_testing_should_allow_partial_overrides() {
        let c = ServerConfig { port: 4000, openai_model: "gpt-4-turbo".into(), ..ServerConfig::for_testing() };
        assert_eq!((c.port, c.openai_model.as_str()), (4000, "gpt-4-turbo"));
        assert_eq!((c.server_base_url.as_str(), c.node_env.as_str()), ("http://localhost:3000", "test"));
    }

    #[test]
    fn for_testing_should_allow_complete_overrides() {
        let c = ServerConfig {
            port: 5000,
            server_base_url: "http://custom.test:5000".into(),
            node_env: "custom-test".into(),
            twilio_edge: Some("ashburn".into()),
            twilio_region: Some("us1".into()),
            asset_loader_type: "sync".into(),
            ..ServerConfig::for_testing()
        };
        assert_eq!((c.port, c.node_env.as_str(), c.asset_loader_type.as_str()), (5000, "custom-test", "sync"));
        assert_eq!((c.twilio_edge.as_deref(), c.twilio_region.as_deref()), (Some("ashburn"), Some("us1")));
    }

    #[test]
    fn for_testing_should_create_independent_config_instances() {
        let (a, b) =
            (ServerConfig { port: 3000, ..ServerConfig::for_testing() }, ServerConfig { port: 4000, ..ServerConfig::for_testing() });
        assert_eq!((a.port, b.port), (3000, 4000));
    }

    // ---- environment-specific file selection (the Vitest versions asserted nothing about the file)
    #[test]
    fn should_select_env_dev_for_dev_environment() {
        assert_eq!(env_file_for("dev"), ".env.dev");
        assert_eq!(env_file_for("development"), ".env.dev");
    }

    #[test]
    fn should_select_env_prod_for_production_environment() {
        assert_eq!(env_file_for("production"), ".env.prod");
        assert_eq!(env_file_for("prod"), ".env.prod");
    }

    #[test]
    fn should_select_env_for_other_environments() {
        for e in ["staging", "test", "PROD", ""] {
            assert_eq!(env_file_for(e), ".env", "{e}");
        }
    }

    #[test]
    fn a_node_env_of_dev_or_staging_loads_whatever_the_environment_says() {
        assert_eq!(load(&with(&COMPLETE, &[("NODE_ENV", "dev")])).unwrap().node_env, "dev");
        assert_eq!(load(&with(&COMPLETE, &[("NODE_ENV", "staging")])).unwrap().node_env, "staging");
    }

    // ---- response service selection (second block)
    #[test]
    fn parse_response_service_kind_defaults_to_openai_and_accepts_each_kind() {
        assert_eq!(ResponseServiceKind::parse(None).unwrap(), ResponseServiceKind::OpenAi);
        assert_eq!(ResponseServiceKind::parse(Some("")).unwrap(), ResponseServiceKind::OpenAi);
        assert_eq!(ResponseServiceKind::parse(Some("anthropic")).unwrap(), ResponseServiceKind::Anthropic);
        assert_eq!(ResponseServiceKind::parse(Some("http")).unwrap(), ResponseServiceKind::Http);
    }

    #[test]
    fn parse_response_service_kind_rejects_an_unknown_value_and_lists_the_valid_ones() {
        assert_eq!(
            ResponseServiceKind::parse(Some("bogus")).unwrap_err().to_string(),
            "Unknown RESPONSE_SERVICE_TYPE 'bogus'. Expected one of: openai, anthropic, http"
        );
    }

    #[test]
    fn declares_the_required_env_vars_per_service() {
        assert_eq!(ResponseServiceKind::OpenAi.required_env(), ["OPENAI_API_KEY"]);
        assert_eq!(ResponseServiceKind::Anthropic.required_env(), ["ANTHROPIC_API_KEY"]);
    }

    #[test]
    fn anthropic_requires_anthropic_api_key_and_not_openai_api_key() {
        let base = with(&BASE, &[("RESPONSE_SERVICE_TYPE", "anthropic")]);
        assert!(err(&base).contains("ANTHROPIC_API_KEY"));
        let c = load(&with(&base, &[("ANTHROPIC_API_KEY", "sk-ant-test")])).unwrap();
        assert_eq!(c.response_service, ResponseServiceKind::Anthropic);
        assert_eq!(c.anthropic_api_key.as_deref(), Some("sk-ant-test"));
        assert_eq!(c.openai_api_key, "");
        assert_eq!(c.anthropic_base_url, "https://api.anthropic.com");
    }

    #[test]
    fn reads_anthropic_base_url_from_the_environment_e_g_a_litellm_proxy() {
        let c = load(&with(
            &BASE,
            &[
                ("RESPONSE_SERVICE_TYPE", "anthropic"),
                ("ANTHROPIC_API_KEY", "sk-virtual"),
                ("ANTHROPIC_BASE_URL", "https://litellm.example.test"),
            ],
        ))
        .unwrap();
        assert_eq!(c.anthropic_base_url, "https://litellm.example.test");
    }

    #[test]
    fn fails_fast_on_an_unknown_response_service_type() {
        assert!(err(&with(&BASE, &[("RESPONSE_SERVICE_TYPE", "bogus")])).contains("Unknown RESPONSE_SERVICE_TYPE 'bogus'"));
    }

    #[test]
    fn applies_the_anthropic_defaults_and_honours_overrides() {
        let base = with(&BASE, &[("RESPONSE_SERVICE_TYPE", "anthropic"), ("ANTHROPIC_API_KEY", "sk-ant-test")]);
        let c = load(&base).unwrap();
        assert_eq!((c.anthropic_model.as_str(), c.anthropic_max_tokens, c.anthropic_effort.as_str()), ("claude-sonnet-5-5", 1024, "low"));
        let c =
            load(&with(&base, &[("ANTHROPIC_MODEL", "claude-haiku-5-5"), ("ANTHROPIC_MAX_TOKENS", "400"), ("ANTHROPIC_EFFORT", "medium")]))
                .unwrap();
        assert_eq!((c.anthropic_model.as_str(), c.anthropic_max_tokens, c.anthropic_effort.as_str()), ("claude-haiku-5-5", 400, "medium"));
    }

    #[test]
    fn rejects_an_unknown_anthropic_effort() {
        let m = err(&with(&BASE, &[("RESPONSE_SERVICE_TYPE", "anthropic"), ("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_EFFORT", "extreme")]));
        assert_eq!(m, "Unknown ANTHROPIC_EFFORT 'extreme' (valid: low, medium, high)");
    }

    #[test]
    fn for_testing_includes_the_response_service_fields() {
        let c = ServerConfig::for_testing();
        assert_eq!(c.response_service, ResponseServiceKind::OpenAi);
        assert_eq!(c.anthropic_api_key.as_deref(), Some("test-anthropic-key"));
        assert_eq!((c.anthropic_model.as_str(), c.anthropic_max_tokens), ("claude-sonnet-5-5", 1024));
    }

    // ---- Type safety
    #[test]
    fn should_ensure_port_is_a_number() {
        assert_eq!(load(&with(&COMPLETE, &[("PORT", "8080")])).unwrap().port, 8080);
    }

    #[test]
    fn should_reject_an_invalid_port_naming_port() {
        assert!(err(&with(&COMPLETE, &[("PORT", "invalid")])).starts_with("Invalid PORT 'invalid'"));
    }

    // ---- additions: behaviour the recordings pin that the Vitest suite did not
    #[test]
    fn the_missing_variables_are_listed_in_declaration_order_and_an_unknown_service_wins_over_missing() {
        assert_eq!(
            err(&[("RESPONSE_SERVICE_TYPE", "http")]),
            "Missing required environment variables: SERVER_BASE_URL, ACCOUNT_SID, AUTH_TOKEN, FROM_NUMBER, HTTP_BOT_URL"
        );
        assert!(err(&[("RESPONSE_SERVICE_TYPE", "nope")]).starts_with("Unknown RESPONSE_SERVICE_TYPE"));
    }

    #[test]
    fn javascript_number_rules_apply_to_numeric_settings() {
        // `Number('3000.0')` is 3000, `Number(' 8080 ')` is 8080, `Number('0x1F90')` is 8080.
        for (raw, want) in [("3000.0", 3000), (" 8080 ", 8080), ("0x1F90", 8080), ("1e3", 1000)] {
            assert_eq!(load(&with(&BASE, &[("OPENAI_API_KEY", "k"), ("PORT", raw)])).unwrap().port, want, "{raw}");
        }
    }

    #[test]
    fn the_env_files_are_chosen_from_node_env_and_real_variables_win() {
        let dir = std::env::temp_dir().join(format!("envfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".env.prod");
        std::fs::write(&path, "PORT=1111\nTWILIO_EDGE=fromfile\n# a comment\nQUOTED=\"x y\"\n").unwrap();
        let from_file: HashMap<String, String> = crate::config::dotenv::load(&path);
        assert_eq!(from_file.get("PORT").map(String::as_str), Some("1111"));
        assert_eq!(from_file.get("QUOTED").map(String::as_str), Some("x y"));
        let real: HashMap<&str, &str> = HashMap::from([("PORT", "2222")]);
        let merged = |k: &str| real.get(k).map(|v| v.to_string()).or_else(|| from_file.get(k).cloned());
        assert_eq!(merged("PORT").as_deref(), Some("2222"));
        assert_eq!(merged("TWILIO_EDGE").as_deref(), Some("fromfile"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn openai_org_and_project_come_from_the_env_file_and_real_env_wins() {
        let from_file = super::super::dotenv::parse("OPENAI_ORG_ID=org-file\nOPENAI_PROJECT_ID=proj-file\n");
        let real: HashMap<String, String> = [("OPENAI_ORG_ID".to_string(), "org-real".to_string())].into();
        let mut pairs = COMPLETE.to_vec();
        pairs.retain(|(k, _)| !k.starts_with("OPENAI_ORG") && !k.starts_with("OPENAI_PROJECT"));
        let base = env(&pairs);
        let get = |k: &str| real.get(k).or_else(|| from_file.get(k)).cloned().or_else(|| base(k));
        let cfg = ServerConfig::from_lookup(&get).unwrap();
        assert_eq!(cfg.openai_org_id.as_deref(), Some("org-real"));
        assert_eq!(cfg.openai_project_id.as_deref(), Some("proj-file"));
        assert_eq!(load(&COMPLETE).unwrap().openai_org_id, None);
    }
}
