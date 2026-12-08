//! Client configuration, base URL joining and header building.

use std::time::Duration;

use reqwest::Url;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
    USER_AGENT,
};

use crate::error::Error;
use crate::retry::RetryConfig;

/// Default base URL when none is set. Include any `/v1` in the base you pass: this
/// crate never inserts one.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// An API key. `Debug` prints `[redacted]`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// Wrap a key.
    pub fn new(key: impl Into<String>) -> Self {
        ApiKey(key.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey([redacted])")
    }
}

/// Everything a [`crate::Client`] needs. `#[non_exhaustive]`: use [`crate::ClientBuilder`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClientConfig {
    /// Base URL; the request goes to `{base_url}/responses` (trailing `/` trimmed).
    pub base_url: String,
    /// API key, sent as `Authorization: Bearer`. `None` sends no Authorization header.
    pub api_key: Option<ApiKey>,
    /// `OpenAI-Organization`, when set.
    pub organization: Option<String>,
    /// `OpenAI-Project`, when set.
    pub project: Option<String>,
    /// Appended to the `User-Agent`.
    pub user_agent_suffix: Option<String>,
    /// Extra headers, applied last; they can override any default header.
    pub extra_headers: Vec<(String, String)>,
    /// Connect timeout for clients this crate builds (default 10 s). Ignored when the
    /// caller supplies a `reqwest::Client`.
    pub connect_timeout: Duration,
    /// Wait for response headers, per attempt (default 30 s).
    pub response_headers_timeout: Duration,
    /// Max gap between body chunks (default 60 s); `None` disables it.
    pub idle_timeout: Option<Duration>,
    /// Retry settings.
    pub retry: RetryConfig,
    /// Largest SSE frame accepted; `None` keeps the decoder default (16 MiB).
    pub max_frame_size: Option<usize>,
    /// Send `Cache-Control: no-cache` (default `true`). The Node SDK sends none.
    pub send_cache_control: bool,
    /// Retry a response that returned 2xx headers and then failed before the first
    /// body byte (default `true`). The Node SDK never does.
    pub retry_after_success_headers: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            base_url: DEFAULT_BASE_URL.to_owned(),
            api_key: None,
            organization: None,
            project: None,
            user_agent_suffix: None,
            extra_headers: Vec::new(),
            connect_timeout: Duration::from_secs(10),
            response_headers_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_secs(60)),
            retry: RetryConfig::default(),
            max_frame_size: None,
            send_cache_control: true,
            retry_after_success_headers: true,
        }
    }
}

/// `{base}/responses` with the trailing `/` of the base path trimmed and nothing else
/// inserted.
pub(crate) fn responses_url(base_url: &str) -> Result<Url, Error> {
    let mut url = Url::parse(base_url)
        .map_err(|e| Error::Config(format!("invalid base_url `{base_url}`: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::Config(format!(
            "base_url `{base_url}` must be an http or https URL"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(Error::Config(
            "base_url must not contain a query string or fragment".into(),
        ));
    }
    let path = format!("{}/responses", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url)
}

fn value(s: &str, what: &str) -> Result<HeaderValue, Error> {
    HeaderValue::from_str(s).map_err(|_| Error::Config(format!("invalid {what} header value")))
}

/// The request headers. The Authorization value is marked sensitive (redacted in
/// `Debug`). No `X-Stainless-*` or other telemetry headers are ever added.
pub(crate) fn build_headers(cfg: &ClientConfig) -> Result<HeaderMap, Error> {
    let mut h = HeaderMap::new();
    if let Some(key) = &cfg.api_key {
        let mut v = value(&format!("Bearer {}", key.expose()), "Authorization")?;
        v.set_sensitive(true);
        h.insert(AUTHORIZATION, v);
    }
    if let Some(o) = &cfg.organization {
        h.insert("openai-organization", value(o, "OpenAI-Organization")?);
    }
    if let Some(p) = &cfg.project {
        h.insert("openai-project", value(p, "OpenAI-Project")?);
    }
    h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    if cfg.send_cache_control {
        h.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    let mut ua = format!("responses-stream/{}", env!("CARGO_PKG_VERSION"));
    if let Some(suffix) = &cfg.user_agent_suffix {
        ua.push(' ');
        ua.push_str(suffix);
    }
    h.insert(USER_AGENT, value(&ua, "User-Agent")?);
    for (k, v) in &cfg.extra_headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| Error::Config(format!("invalid header name `{k}`")))?;
        let mut v = value(v, k)?;
        if name == AUTHORIZATION {
            v.set_sensitive(true);
        }
        h.insert(name, v);
    }
    Ok(h)
}
