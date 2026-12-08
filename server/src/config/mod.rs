//! Server configuration from the environment, and the assets (`serverConfig.json`, contexts) it points at.
pub mod dotenv;
pub mod server_config;
pub use server_config::{ConfigError, DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_OPENAI_BASE_URL, ResponseServiceKind, ServerConfig};
