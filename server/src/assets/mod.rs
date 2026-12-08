//! `server/assets`: the transport's `serverConfig.json` (cached at startup) and the LLM contexts (`*.md`, read on first use).
pub mod cache;
pub mod context_store;
pub mod loader;

pub use cache::{ActiveAssets, CachedAssets, SilenceDetection};
pub use context_store::ContextStore;
