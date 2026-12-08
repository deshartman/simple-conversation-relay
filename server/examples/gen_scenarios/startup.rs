//! Startup, env validation and port retry.
use crate::dsl::*;

fn s(id: &str, svc: &str, desc: &str) -> Scenario {
    sc("startup", id, svc, desc).with_bot()
}
fn fails(id: &str, svc: &str, desc: &str) -> Scenario {
    s(id, svc, desc).startup_failure()
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    vec![
        fails("missing_server_base_url", "http", "SERVER_BASE_URL is required").env_remove("SERVER_BASE_URL"),
        fails("missing_account_sid", "http", "ACCOUNT_SID is required").env_remove("ACCOUNT_SID"),
        fails("missing_auth_token", "http", "AUTH_TOKEN is required").env_remove("AUTH_TOKEN"),
        fails("missing_from_number", "http", "FROM_NUMBER is required").env_remove("FROM_NUMBER"),
        fails("missing_everything", "http", "several missing at once are listed together").env_remove("SERVER_BASE_URL").env_remove("ACCOUNT_SID"),
        fails("openai_missing_key", "openai", "RESPONSE_SERVICE_TYPE=openai needs OPENAI_API_KEY").env_remove("OPENAI_API_KEY"),
        fails("anthropic_missing_key", "anthropic", "RESPONSE_SERVICE_TYPE=anthropic needs ANTHROPIC_API_KEY").env_remove("ANTHROPIC_API_KEY"),
        fails("http_missing_url", "http", "RESPONSE_SERVICE_TYPE=http needs HTTP_BOT_URL").env_remove("HTTP_BOT_URL"),
        fails("unknown_service_type", "bogus", "an unknown RESPONSE_SERVICE_TYPE"),
        s("service_type_mixed_case", "  OpenAI ", "case and surrounding spaces are tolerated").steps(vec![get("root", "/")]),
        fails("invalid_port_text", "http", "PORT=abc").env("PORT", "abc"),
        fails("invalid_port_zero", "http", "PORT=0").env("PORT", "0"),
        fails("invalid_port_too_big", "http", "PORT=70000").env("PORT", "70000"),
        fails("invalid_port_float", "http", "PORT=3000.5").env("PORT", "3000.5"),
        fails("invalid_anthropic_effort", "anthropic", "ANTHROPIC_EFFORT=extreme").env("ANTHROPIC_EFFORT", "extreme"),
        fails("invalid_openai_effort", "openai", "OPENAI_EFFORT=turbo").env("OPENAI_EFFORT", "turbo"),
        fails("invalid_anthropic_max_tokens", "anthropic", "ANTHROPIC_MAX_TOKENS=-5").env("ANTHROPIC_MAX_TOKENS", "-5"),
        fails("invalid_bot_timeout", "http", "HTTP_BOT_TIMEOUT_MS=soon").env("HTTP_BOT_TIMEOUT_MS", "soon"),
        fails("initial_context_missing", "http", "AssetLoader.initialContext names a file that does not exist").config("initial_context_missing"),
        fails("initial_context_bad_key", "http", "initialContext with path characters").config("initial_context_bad_key"),
        fails("loader_unsupported", "http", "assetLoaderType other than file").config("loader_unsupported"),
        fails("serverconfig_malformed", "http", "serverConfig.json is not JSON").asset("serverConfig.json", "{ not json"),
        s("serverconfig_missing_sections", "http", "serverConfig.json with only AssetLoader: startup succeeds, a call needs the missing sections").asset("serverConfig.json", "{\"AssetLoader\": {\"initialContext\": \"defaultContext\"}}").steps(vec![get("root", "/"), ws("c"), setup("c", "CA0001"), prompt("c", "hi"), idle(300)]),
        s("initial_context_other", "openai", "initialContext points at another file").config("initial_context_other").asset("salesContext.md", "SALES CONTEXT").steps(vec![get("root", "/")]),
        s("initial_context_blank", "http", "a blank initialContext falls back to defaultContext").config("initial_context_blank").steps(vec![get("root", "/")]),
        s("port_retry_one", "http", "the first port is taken: the server binds the next one").occupy(1).steps(vec![get("root", "/")]),
        s("port_retry_three", "http", "three ports taken").occupy(3).steps(vec![get("root", "/")]),
    ]
}
