//! `ContextStore`: the LLM prompt (context) source. Contexts are `<assets>/<key>.md`, read on first use and cached
//! for the life of the process (never `include_str!`: add-context edits them without a rebuild).
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// Keys arrive from callers (customParameters, HTTP), so no paths.
pub fn is_plain_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A requested context key has no `.md` file.
#[derive(Debug, thiserror::Error)]
#[error("Context not found for key: {0}")]
pub struct ContextNotFound(pub String);

pub struct ContextStore {
    dir: PathBuf,
    default_key: String,
    cache: Mutex<HashMap<String, String>>,
}

impl ContextStore {
    pub fn new(dir: impl Into<PathBuf>, default_key: Option<String>) -> Self {
        Self { dir: dir.into(), default_key: default_key.unwrap_or_else(|| "defaultContext".into()), cache: Mutex::default() }
    }

    /// Context for `key`, or `None` when absent or the key is not a plain name.
    pub async fn get(&self, key: &str) -> Option<String> {
        if !is_plain_key(key) {
            tracing::error!(target: "ContextStore", "Rejected context key '{key}'");
            return None;
        }
        if let Some(c) = self.cache.lock().unwrap().get(key) {
            return Some(c.clone());
        }
        let bytes = tokio::fs::read(self.dir.join(format!("{key}.md"))).await.ok()?;
        let content = String::from_utf8_lossy(&bytes).into_owned();
        self.cache.lock().unwrap().insert(key.to_string(), content.clone());
        tracing::info!(target: "ContextStore", "Loaded context '{key}' ({} characters)", content.encode_utf16().count());
        Some(content)
    }

    /// Keys of the `.md` files in the contexts directory, sorted. Empty when it cannot be read.
    pub fn list_keys(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return vec![] };
        let mut keys: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_suffix(".md").map(str::to_string))
            .filter(|k| is_plain_key(k))
            .collect();
        keys.sort();
        keys
    }

    /// The default context; an error when it cannot be loaded.
    pub async fn get_default(&self) -> Result<String, String> {
        self.get(&self.default_key)
            .await
            .ok_or_else(|| format!("Default context '{}' not found in {}", self.default_key, self.dir.display()))
    }

    pub fn default_key(&self) -> &str {
        &self.default_key
    }

    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ctx-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("defaultContext.md"), "Default prompt").unwrap();
        std::fs::write(dir.join("campaign.md"), "Campaign prompt").unwrap();
        dir
    }

    #[tokio::test]
    async fn loads_a_context_by_key_from_key_md() {
        let dir = temp_dir("load");
        assert_eq!(ContextStore::new(&dir, None).get("campaign").await.as_deref(), Some("Campaign prompt"));
    }

    #[tokio::test]
    async fn returns_none_for_a_missing_context() {
        let dir = temp_dir("missing");
        assert_eq!(ContextStore::new(&dir, None).get("nope").await, None);
    }

    #[tokio::test]
    async fn caches_after_the_first_read() {
        let dir = temp_dir("cache");
        let store = ContextStore::new(&dir, None);
        store.get("campaign").await;
        std::fs::write(dir.join("campaign.md"), "Changed on disk").unwrap();
        assert_eq!(store.get("campaign").await.as_deref(), Some("Campaign prompt"));
    }

    #[tokio::test]
    async fn rejects_keys_that_are_not_plain_names_so_callers_cannot_read_other_files() {
        let dir = temp_dir("keys");
        std::fs::write(dir.join("secret.md"), "nope").unwrap();
        let store = ContextStore::new(dir.join("sub"), None);
        assert_eq!(store.get("../secret").await, None);
        assert_eq!(store.get("a/b").await, None);
    }

    #[tokio::test]
    async fn loads_the_default_context_and_errors_when_it_is_missing() {
        let dir = temp_dir("default");
        assert_eq!(ContextStore::new(&dir, None).get_default().await.unwrap(), "Default prompt");
        let err = ContextStore::new(&dir, Some("missing".into())).get_default().await.unwrap_err();
        assert!(err.starts_with("Default context 'missing' not found"), "{err}");
    }

    #[tokio::test]
    async fn uses_a_configured_default_key_instead_of_default_context() {
        let dir = temp_dir("initial");
        std::fs::write(dir.join("sales.md"), "Sales prompt").unwrap();
        assert_eq!(ContextStore::new(&dir, Some("sales".into())).get_default().await.unwrap(), "Sales prompt");
        // None (setting absent) keeps the built-in default
        assert_eq!(ContextStore::new(&dir, None).get_default().await.unwrap(), "Default prompt");
    }

    #[test]
    fn list_keys_lists_the_md_keys_sorted_skipping_bad_names_and_other_files() {
        let dir = temp_dir("list");
        std::fs::write(dir.join("alpha.md"), "A").unwrap();
        std::fs::write(dir.join("bad name.md"), "B").unwrap();
        std::fs::write(dir.join("notes.txt"), "N").unwrap();
        assert_eq!(ContextStore::new(&dir, None).list_keys(), ["alpha", "campaign", "defaultContext"]);
    }

    #[test]
    fn list_keys_returns_an_empty_list_when_the_directory_is_missing() {
        let dir = temp_dir("list-missing");
        assert!(ContextStore::new(dir.join("missing"), None).list_keys().is_empty());
    }
}
