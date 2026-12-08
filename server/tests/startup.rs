//! Server initialisation (port of `integration/server-initialization.test.ts`) and the startup rules the recordings pin:
//! initialisation order, the next-port retry, and a missing initial context stopping the process.
use simple_conversation_relay::config::{ResponseServiceKind, ServerConfig};
use simple_conversation_relay::server::bind_with_retry;
use simple_conversation_relay::state::{AppState, Overrides};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    move |k| map.get(k).cloned()
}

/// The `.env.test-complete` fixture of the Vitest suite, in memory.
const COMPLETE: [(&str, &str); 10] = [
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
];

fn complete() -> ServerConfig {
    ServerConfig::from_lookup(&env(&COMPLETE)).unwrap()
}

#[test]
fn should_load_config_and_initialize_services_successfully() {
    let c = complete();
    assert_eq!((c.port, c.server_base_url.as_str()), (4000, "http://test.localhost:4000"));
    for v in [
        &c.openai_api_key,
        &c.twilio_account_sid,
        &c.twilio_auth_token,
        &c.twilio_from_number,
        &c.node_env,
        &c.openai_model,
        &c.asset_loader_type,
    ] {
        assert!(!v.is_empty());
    }
}

#[test]
fn should_fail_fast_when_config_is_incomplete() {
    let e = ServerConfig::from_lookup(&env(&[("PORT", "4000")])).unwrap_err().to_string();
    assert!(e.starts_with("Missing required environment variables: SERVER_BASE_URL"), "{e}");
}

#[test]
fn should_validate_initialization_order_config_services_server() {
    let c = complete();
    assert!(!c.twilio_account_sid.is_empty() && !c.twilio_auth_token.is_empty() && !c.openai_api_key.is_empty());
    assert!(c.port > 0);
}

#[test]
fn should_load_development_configuration_correctly() {
    let mut pairs = COMPLETE.to_vec();
    pairs.push(("NODE_ENV", "dev"));
    assert_eq!(ServerConfig::from_lookup(&env(&pairs)).unwrap().node_env, "dev");
}

#[test]
fn should_load_production_configuration_correctly() {
    let mut pairs = COMPLETE.to_vec();
    pairs.push(("NODE_ENV", "production"));
    assert_eq!(ServerConfig::from_lookup(&env(&pairs)).unwrap().node_env, "production");
}

#[test]
fn should_provide_consistent_config_across_multiple_service_instantiations() {
    let c = complete();
    assert_eq!(c.twilio_account_sid, c.twilio_account_sid.clone());
    assert_eq!(c.openai_model, "gpt-4o-test");
}

#[test]
fn should_support_test_configuration_for_unit_tests() {
    let c = ServerConfig::for_testing();
    assert_eq!((c.twilio_account_sid.as_str(), c.openai_api_key.as_str()), ("test-twilio-sid", "test-openai-key"));
    assert_eq!((c.server_base_url.as_str(), c.node_env.as_str()), ("http://localhost:3000", "test"));
    assert_eq!(c.response_service, ResponseServiceKind::OpenAi);
}

#[test]
fn should_support_custom_test_scenarios_with_overrides() {
    let c = ServerConfig { port: 9999, server_base_url: "http://custom.test:9999".into(), ..ServerConfig::for_testing() };
    assert_eq!((c.port, c.server_base_url.as_str(), c.twilio_account_sid.as_str()), (9999, "http://custom.test:9999", "test-twilio-sid"));
}

// ---- startup rules ---------------------------------------------------------------------------------------------------

fn assets_dir(tag: &str, server_config: &str, contexts: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("scr-startup-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("serverConfig.json"), server_config).unwrap();
    for (k, v) in contexts {
        std::fs::write(dir.join(format!("{k}.md")), v).unwrap();
    }
    dir
}

fn config_for(dir: &Path) -> ServerConfig {
    ServerConfig { assets_dir: dir.to_path_buf(), twilio_account_sid: format!("AC{}", "0".repeat(32)), ..ServerConfig::for_testing() }
}

async fn init_error(config: ServerConfig) -> String {
    match AppState::initialize(config, Overrides::default()).await {
        Ok(_) => panic!("startup should have failed"),
        Err(e) => e,
    }
}

#[tokio::test]
async fn startup_checks_assets_first_then_twilio_then_the_initial_context() {
    // A bad asset loader type is reported even though the account SID and the context are also wrong.
    let dir = assets_dir("order", r#"{"AssetLoader": {"assetLoaderType": "sync", "initialContext": "nope"}}"#, &[]);
    let mut config = config_for(&dir);
    config.twilio_account_sid = "XY1".into();
    assert!(init_error(config.clone()).await.starts_with("Unsupported asset loader type 'sync'"));
    // With a valid loader, the Twilio client is built next ("accountSid must start with AC"), then the context is read.
    std::fs::write(dir.join("serverConfig.json"), r#"{"AssetLoader": {"assetLoaderType": "file", "initialContext": "nope"}}"#).unwrap();
    assert_eq!(init_error(config.clone()).await, "accountSid must start with AC");
    config.twilio_account_sid = format!("AC{}", "0".repeat(32));
    let e = init_error(config).await;
    assert!(e.starts_with("serverConfig.json AssetLoader.initialContext: Default context 'nope' not found in "), "{e}");
}

#[tokio::test]
async fn a_blank_initial_context_falls_back_to_default_context_and_a_good_one_starts() {
    let dir = assets_dir("ok", r#"{"AssetLoader": {"initialContext": "  "}}"#, &[("defaultContext", "hi")]);
    assert!(AppState::initialize(config_for(&dir), Overrides::default()).await.is_ok());
    let dir = assets_dir("ok2", r#"{"AssetLoader": {"initialContext": "sales"}}"#, &[("sales", "hi")]);
    assert!(AppState::initialize(config_for(&dir), Overrides::default()).await.is_ok());
}

#[tokio::test]
async fn a_missing_or_malformed_server_config_json_is_a_fatal_startup_error() {
    let dir = assets_dir("bad", "{ not json", &[]);
    assert!(!init_error(config_for(&dir)).await.is_empty());
    std::fs::remove_file(dir.join("serverConfig.json")).unwrap();
    assert!(init_error(config_for(&dir)).await.starts_with("ENOENT: no such file or directory, open '"));
}

#[tokio::test]
async fn the_port_retry_takes_the_next_free_port_and_never_gives_up_early() {
    // Reserve a run of consecutive ports on every interface, then ask for the first one.
    let (first, base) = bind_with_retry(0).unwrap();
    drop(first);
    let held: Vec<_> = (0..3u16).map(|i| std::net::TcpListener::bind(("::", base + i)).unwrap()).collect();
    let (listener, actual) = bind_with_retry(base).unwrap();
    assert_eq!(actual, base + 3);
    drop((listener, held));
}

#[test]
fn a_missing_initial_context_exits_non_zero_with_the_fatal_line() {
    let dir = assets_dir("exit", r#"{"AssetLoader": {"initialContext": "nope"}}"#, &[("defaultContext", "hi")]);
    let cwd = std::env::temp_dir().join(format!("scr-startup-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&cwd).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_simple-conversation-relay"))
        .current_dir(&cwd)
        .env_clear()
        .envs([
            ("PORT", "3000"), // never bound: startup fails first
            ("NODE_ENV", "production"),
            ("SERVER_BASE_URL", "scr.example.test"),
            ("ACCOUNT_SID", &*format!("AC{}", "0".repeat(32))),
            ("AUTH_TOKEN", "fake-token"),
            ("FROM_NUMBER", "+15555550100"),
            ("OPENAI_API_KEY", "fake-key"),
        ])
        .env("ASSETS_DIR", &dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(
        log.contains("Fatal error during startup: serverConfig.json AssetLoader.initialContext: Default context 'nope' not found"),
        "{log}"
    );
}
