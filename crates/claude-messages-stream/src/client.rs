//! [`Client`], [`ClientBuilder`] and the send + retry loop.
//!
//! Timeouts: this module never calls `reqwest`'s whole-request `.timeout()`
//! (it would kill long streams). `response_headers_timeout` bounds only the
//! wait for the response headers (per attempt) and `idle_timeout` only the gap
//! between body chunks.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use serde_json::Value;

use crate::error::{ApiErrorBody, Error, TimeoutKind};
use crate::event::api_error_body;
use crate::hooks::{RawFrameHook, RequestHook, RequestInfo};
use crate::request::MessagesRequest;
use crate::retry::{self, RetryConfig};
use crate::sse::DEFAULT_MAX_FRAME_SIZE;
use crate::stream::{BodyStream, MessageStream};

/// Default API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// Default `anthropic-version`.
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2026-10-21";

const MAX_ERROR_BODY: usize = 64 * 1024;
/// An idle timeout at or above this counts as "off".
const IDLE_OFF: Duration = Duration::from_secs(365 * 24 * 3600);

/// How the API key is sent. Default [`XApiKey`](Self::XApiKey).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum AuthScheme {
    /// `x-api-key: <key>` (the default).
    #[default]
    XApiKey,
    /// `Authorization: Bearer <key>` and no `x-api-key` (what the Node SDK
    /// sends).
    Bearer,
}

struct Inner {
    http: reqwest::Client,
    url: String,
    api_key: String,
    version: String,
    user_agent: String,
    default_headers: Vec<(HeaderName, HeaderValue)>,
    retry: RetryConfig,
    headers_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    on_request: Option<RequestHook>,
    on_raw_frame: Option<RawFrameHook>,
    redact: bool,
    auth: AuthScheme,
    retry_after_success_headers: bool,
    lenient_tool_input: bool,
}

/// Streaming client for `POST /v1/messages`. Cheap to clone.
///
/// ```
/// use std::time::Duration;
/// use claude_messages_stream::Client;
///
/// // The voice-server parity settings.
/// let client = Client::builder()
///     .api_key("sk-ant-fake")
///     .max_retries(1)
///     .response_headers_timeout(Duration::from_secs(30))
///     .idle_timeout(Duration::MAX) // off, like the Node SDK
///     .build()
///     .unwrap();
/// # let _ = client;
/// ```
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("url", &self.inner.url)
            .finish_non_exhaustive()
    }
}

/// Builder for [`Client`].
#[derive(Clone)]
pub struct ClientBuilder {
    api_key: Option<String>,
    base_url: String,
    version: String,
    http: Option<reqwest::Client>,
    connect_timeout: Duration,
    headers_timeout: Duration,
    idle_timeout: Duration,
    retry: RetryConfig,
    user_agent: String,
    default_headers: Vec<(String, String)>,
    on_request: Option<RequestHook>,
    on_raw_frame: Option<RawFrameHook>,
    redact: bool,
    auth: AuthScheme,
    retry_after_success_headers: bool,
    lenient_tool_input: bool,
}

impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("base_url", &self.base_url)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            api_key: None,
            base_url: DEFAULT_BASE_URL.into(),
            version: DEFAULT_ANTHROPIC_VERSION.into(),
            http: None,
            connect_timeout: Duration::from_secs(10),
            headers_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
            retry: RetryConfig::default(),
            user_agent: format!("claude-messages-stream/{}", env!("CARGO_PKG_VERSION")),
            default_headers: Vec::new(),
            on_request: None,
            on_raw_frame: None,
            redact: true,
            auth: AuthScheme::default(),
            retry_after_success_headers: true,
            lenient_tool_input: false,
        }
    }
}

impl ClientBuilder {
    /// API key, sent as `x-api-key` (marked sensitive) unless
    /// [`auth_scheme`](Self::auth_scheme) says otherwise.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// How the key is sent (default [`AuthScheme::XApiKey`]). With
    /// [`AuthScheme::Bearer`] only `Authorization: Bearer <key>` is sent
    /// (marked sensitive), never `x-api-key`: Node SDK parity.
    pub fn auth_scheme(mut self, scheme: AuthScheme) -> Self {
        self.auth = scheme;
        self
    }

    /// Whether a response that returned 2xx headers and then failed before
    /// the first body byte (connection drop, empty body, idle timeout) is
    /// retried (default `true`). Pass `false` for Node SDK parity: the SDK
    /// returns as soon as headers arrive, so the failure is returned instead
    /// (one request). Connect errors, header timeouts and retryable statuses
    /// are retried either way.
    pub fn retry_after_success_headers(mut self, on: bool) -> Self {
        self.retry_after_success_headers = on;
        self
    }

    /// Parse streamed tool input like the SDK's lazy partial parser (default
    /// `false`, strict). Truncated input such as `{"a":` becomes `{}` instead
    /// of failing the stream with [`Error::Decode`]. See
    /// [`partial_json`](crate::partial_json).
    pub fn lenient_tool_input(mut self, on: bool) -> Self {
        self.lenient_tool_input = on;
        self
    }

    /// Base URL (default `https://api.anthropic.com`); a trailing `/` is trimmed.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// `anthropic-version` header (default `2026-10-21`).
    pub fn anthropic_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    /// Use your own `reqwest::Client`. Do not set a whole-request timeout on it.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http = Some(client);
        self
    }

    /// Connect timeout (default 10 s); only used when this crate builds the
    /// `reqwest::Client`.
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = d;
        self
    }

    /// Per attempt, how long to wait for the response headers (default 30 s).
    /// A value of one year or more switches it off.
    pub fn response_headers_timeout(mut self, d: Duration) -> Self {
        self.headers_timeout = d;
        self
    }

    /// Maximum gap between body chunks (default 60 s). A value of one year or
    /// more (for example `Duration::MAX`) switches the idle timeout off.
    pub fn idle_timeout(mut self, d: Duration) -> Self {
        self.idle_timeout = d;
        self
    }

    /// Retries after the first attempt (default 2; `0` disables).
    pub fn max_retries(mut self, n: u32) -> Self {
        self.retry.max_retries = n;
        self
    }

    /// Full retry policy.
    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    /// `User-Agent` header.
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = ua.into();
        self
    }

    /// Extra header sent on every request, for example `anthropic-beta`.
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_headers.push((name.into(), value.into()));
        self
    }

    /// Parity hook: called with the exact request before every attempt.
    pub fn on_request(mut self, hook: RequestHook) -> Self {
        self.on_request = Some(hook);
        self
    }

    /// Parity hook: called with every SSE frame before it is parsed.
    pub fn on_raw_frame(mut self, hook: RawFrameHook) -> Self {
        self.on_raw_frame = Some(hook);
        self
    }

    /// Whether [`on_request`](Self::on_request) sees `x-api-key` and
    /// `authorization` as `[redacted]` (default `true`; tests may pass `false`).
    pub fn redact_secrets(mut self, redact: bool) -> Self {
        self.redact = redact;
        self
    }

    /// Build the client.
    pub fn build(self) -> Result<Client, Error> {
        let api_key = self
            .api_key
            .ok_or_else(|| Error::Config("api_key is required".into()))?;
        let mut default_headers = Vec::new();
        for (k, v) in &self.default_headers {
            let name = HeaderName::try_from(k.as_str())
                .map_err(|e| Error::Config(format!("bad header name {k:?}: {e}")))?;
            let value = HeaderValue::from_str(v)
                .map_err(|e| Error::Config(format!("bad value for header {k:?}: {e}")))?;
            default_headers.push((name, value));
        }
        let http = match self.http {
            Some(c) => c,
            None => reqwest::Client::builder()
                .connect_timeout(self.connect_timeout)
                .build()
                .map_err(|e| Error::Config(format!("cannot build HTTP client: {e}")))?,
        };
        let inner = Inner {
            http,
            url: format!("{}/v1/messages", self.base_url.trim_end_matches('/')),
            api_key,
            version: self.version,
            user_agent: self.user_agent,
            default_headers,
            retry: self.retry,
            headers_timeout: (self.headers_timeout < IDLE_OFF).then_some(self.headers_timeout),
            idle_timeout: (self.idle_timeout < IDLE_OFF).then_some(self.idle_timeout),
            on_request: self.on_request,
            on_raw_frame: self.on_raw_frame,
            redact: self.redact,
            auth: self.auth,
            retry_after_success_headers: self.retry_after_success_headers,
            lenient_tool_input: self.lenient_tool_input,
        };
        Ok(Client {
            inner: Arc::new(inner),
        })
    }
}

/// One failed attempt and whether trying again is allowed.
struct Failure {
    err: Error,
    retryable: bool,
}

struct Started {
    headers: HeaderMap,
    body: BodyStream,
    first: Bytes,
}

impl Client {
    /// A builder with the defaults.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// A client with default settings for the given API key.
    pub fn new(api_key: impl Into<String>) -> Result<Client, Error> {
        Client::builder().api_key(api_key).build()
    }

    /// The exact JSON bytes sent for `req`.
    pub fn build_request_body(&self, req: &MessagesRequest) -> Result<Bytes, Error> {
        let value = req.to_body_value()?;
        let bytes = serde_json::to_vec(&value).map_err(|source| Error::Decode {
            source,
            raw_frame: String::new(),
        })?;
        Ok(Bytes::from(bytes))
    }

    /// The headers sent for `req` (the API key is marked sensitive).
    pub fn build_headers(&self, _req: &MessagesRequest) -> HeaderMap {
        let inner = &self.inner;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        match inner.auth {
            AuthScheme::XApiKey => {
                if let Ok(mut key) = HeaderValue::from_str(&inner.api_key) {
                    key.set_sensitive(true);
                    headers.insert("x-api-key", key);
                }
            }
            AuthScheme::Bearer => {
                if let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {}", inner.api_key)) {
                    value.set_sensitive(true);
                    headers.insert(http::header::AUTHORIZATION, value);
                }
            }
        }
        if let Ok(v) = HeaderValue::from_str(&inner.version) {
            headers.insert("anthropic-version", v);
        }
        if let Ok(v) = HeaderValue::from_str(&inner.user_agent) {
            headers.insert(USER_AGENT, v);
        }
        for (k, v) in &inner.default_headers {
            headers.insert(k.clone(), v.clone());
        }
        headers
    }

    /// Send `req` and return the live stream.
    ///
    /// Returns once the first body byte arrived. Failures before that (connect
    /// errors, header timeout, retryable statuses, an empty or idle body) are
    /// retried per the retry policy; after it, never. An empty, dropped or idle
    /// body after 2xx headers is retried only while
    /// [`retry_after_success_headers`](ClientBuilder::retry_after_success_headers)
    /// is `true` (the default). Dropping the returned
    /// future or stream cancels the request.
    pub async fn stream(&self, req: &MessagesRequest) -> Result<MessageStream, Error> {
        let body = self.build_request_body(req)?;
        let headers = self.build_headers(req);
        let cfg = &self.inner.retry;
        let mut made = 0u32;
        loop {
            match self.attempt(&body, &headers).await {
                Ok(started) => {
                    let mut stream = MessageStream::from_parts(
                        started.body,
                        started.headers,
                        self.inner.idle_timeout,
                        DEFAULT_MAX_FRAME_SIZE,
                        self.inner.on_raw_frame.clone(),
                        self.inner.lenient_tool_input,
                    );
                    stream.feed_chunk(&started.first);
                    return Ok(stream);
                }
                Err(f) => {
                    if !f.retryable || made >= cfg.max_retries {
                        return Err(f.err);
                    }
                    let delay = match &f.err {
                        Error::Http { headers, .. } => retry::retry_delay(
                            headers,
                            made,
                            cfg,
                            SystemTime::now(),
                            fastrand::f64(),
                        ),
                        _ => retry::backoff(made, cfg, fastrand::f64()),
                    };
                    tokio::time::sleep(delay).await;
                    made += 1;
                }
            }
        }
    }

    async fn attempt(&self, body: &Bytes, headers: &HeaderMap) -> Result<Started, Failure> {
        let inner = &self.inner;
        let cfg = &inner.retry;
        if let Some(hook) = &inner.on_request {
            let mut shown = headers.clone();
            if inner.redact {
                for name in ["x-api-key", "authorization"] {
                    if shown.contains_key(name) {
                        shown.insert(name, HeaderValue::from_static("[redacted]"));
                    }
                }
            }
            hook(&RequestInfo {
                method: "POST".into(),
                url: inner.url.clone(),
                headers: shown,
                body: body.clone(),
            });
        }
        let send = inner
            .http
            .post(&inner.url)
            .headers(headers.clone())
            .body(body.clone())
            .send();
        let sent = match inner.headers_timeout {
            Some(d) => match tokio::time::timeout(d, send).await {
                Ok(r) => r,
                Err(_) => return Err(retryable(Error::Timeout(TimeoutKind::Headers))),
            },
            None => send.await,
        };
        let resp = match sent {
            Err(source) => {
                if source.is_timeout() {
                    return Err(retryable(Error::Timeout(TimeoutKind::Connect)));
                }
                let retryable = cfg.retry_on_connect_error;
                return Err(Failure {
                    err: Error::Transport { source, retryable },
                    retryable,
                });
            }
            Ok(resp) => resp,
        };
        let status = resp.status();
        let resp_headers = resp.headers().clone();
        let mut stream: BodyStream = Box::pin(
            resp.bytes_stream()
                .map(|r| {
                    r.map_err(|source| Error::Transport {
                        source,
                        retryable: false,
                    })
                })
                .boxed(),
        );
        if !status.is_success() {
            let err = self
                .http_error(status.as_u16(), resp_headers, &mut stream)
                .await;
            let retryable = matches!(
                err,
                Error::Http {
                    retryable: true,
                    ..
                }
            );
            return Err(Failure { err, retryable });
        }
        // After 2xx headers, retrying is optional (Node SDK never does).
        let after_ok = inner.retry_after_success_headers;
        let next = async { stream.next().await };
        let first = match inner.idle_timeout {
            Some(d) => match tokio::time::timeout(d, next).await {
                Ok(x) => x,
                Err(_) => {
                    return Err(Failure {
                        err: Error::Timeout(TimeoutKind::Idle),
                        retryable: after_ok,
                    });
                }
            },
            None => next.await,
        };
        match first {
            Some(Ok(first)) => Ok(Started {
                headers: resp_headers,
                body: stream,
                first,
            }),
            // 200 headers, then the connection ended before any body byte.
            None => Err(Failure {
                err: Error::StreamEnded,
                retryable: after_ok,
            }),
            Some(Err(Error::Transport { source, .. })) => {
                let r = cfg.retry_on_connect_error && after_ok;
                Err(Failure {
                    err: Error::Transport {
                        source,
                        retryable: r,
                    },
                    retryable: r,
                })
            }
            Some(Err(e)) => Err(Failure {
                err: e,
                retryable: false,
            }),
        }
    }

    async fn http_error(&self, status: u16, headers: HeaderMap, body: &mut BodyStream) -> Error {
        let mut raw = Vec::new();
        loop {
            let next = body.next();
            let chunk = match self.inner.idle_timeout {
                Some(d) => tokio::time::timeout(d, next).await.ok().flatten(),
                None => next.await,
            };
            match chunk {
                Some(Ok(c)) => {
                    raw.extend_from_slice(&c);
                    if raw.len() >= MAX_ERROR_BODY {
                        raw.truncate(MAX_ERROR_BODY);
                        break;
                    }
                }
                _ => break,
            }
        }
        let raw_body = String::from_utf8_lossy(&raw).into_owned();
        let parsed: Option<Value> = serde_json::from_str(&raw_body).ok();
        let api: Option<ApiErrorBody> = parsed
            .as_ref()
            .filter(|v| v.get("error").is_some_and(Value::is_object))
            .map(api_error_body);
        let request_id = headers
            .get("request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| {
                parsed
                    .as_ref()
                    .and_then(|v| v.get("request_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        let cfg = &self.inner.retry;
        let retry_after = retry::server_delay(&headers, SystemTime::now(), cfg.max_server_delay);
        let retryable = retry::should_retry(status, &headers);
        Error::Http {
            status,
            body: api,
            raw_body,
            headers,
            request_id,
            retry_after,
            retryable,
        }
    }
}

fn retryable(err: Error) -> Failure {
    Failure {
        err,
        retryable: true,
    }
}
