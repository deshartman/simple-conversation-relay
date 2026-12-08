//! `FileAssetLoader`: reads `<assets>/serverConfig.json`. The only loader there is.
use serde_json::Value;
use std::path::Path;

/// Node's text for a failed `fs.readFile`, so a missing file reads the same in the fatal startup line.
fn node_io_error(path: &Path, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{}'", path.display()),
        std::io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, open '{}'", path.display()),
        _ => e.to_string(),
    }
}

pub async fn load_server_config(assets_dir: &Path) -> Result<Value, String> {
    let path = assets_dir.join("serverConfig.json");
    let result: Result<Value, String> = async {
        let bytes = tokio::fs::read(&path).await.map_err(|e| node_io_error(&path, &e))?;
        // `readFile(..., 'utf-8')` replaces invalid sequences instead of failing.
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        serde_json::from_str(text).map_err(|e| e.to_string())
    }
    .await;
    match &result {
        Ok(_) => tracing::info!(target: "FileAssetLoader", "Loaded ServerConfig from {}", path.display()),
        Err(m) => tracing::error!(target: "FileAssetLoader", "Failed to load ServerConfig: {m}"),
    }
    result
}

/// `AssetLoader.assetLoaderType` as `CachedAssetsService.readAssetLoaderConfig` reads it: any failure means `file`.
pub async fn read_asset_loader_type(assets_dir: &Path) -> String {
    let path = assets_dir.join("serverConfig.json");
    let parsed: Result<Value, String> = match tokio::fs::read(&path).await {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
        Err(e) => Err(node_io_error(&path, &e)),
    };
    match parsed {
        Ok(v) => match v.get("AssetLoader").and_then(|a| a.get("assetLoaderType")) {
            Some(t) if crate::js::truthy(t) => crate::js::js_string(t),
            _ => "file".into(),
        },
        Err(m) => {
            tracing::error!(target: "CachedAssetsService", "Failed to read asset loader config: {m}, defaulting to file");
            "file".into()
        }
    }
}
