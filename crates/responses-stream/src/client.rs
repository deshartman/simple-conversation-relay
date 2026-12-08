//! The client: connect, retry before the first body byte, hand back a stream.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Url;
use reqwest::header::HeaderMap;
use tokio::time::{sleep, timeout};

use crate::config::{ApiKey, ClientConfig, build_headers, responses_url};
use crate::error::{Error, TimeoutKind};
use crate::event::ApiErrorBody;
use crate::request::Request;
use crate::retry::{self, RetryConfig};
use crate::sse::RawFrame;
use crate::stream::{RawFrameStream, ResponseStream};
use crate::transport::{BodyStream, ReqwestTransport, SendError, Transport, TransportResponse};

/// Largest error body read from a non-2xx response.
const MAX_ERROR_BODY: usize = 64 * 1024;

/// What a successful connect learned: returned by [`Client::stream_with_meta`] and
/// [`Client::stream_raw_with_meta`]. Useful for logging `x-request-id` and for parity
/// tests that compare response headers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ResponseMeta {
    /// HTTP status (always 2xx here).
    pub status: u16,
    /// Response headers.
    pub headers: HeaderMap,
    /// How many retries preceded the successful attempt.
    pub retries: u32,
}

/// What an [`ClientBuilder::on_request`] hook sees: one outgoing attempt, exactly as it
/// is sent. The Authorization header value is marked sensitive, so `Debug` redacts it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RequestInfo {
    /// Always `POST`.
    pub method: reqwest::Method,
    /// The full URL (`{base}/responses`).
    pub url: Url,
    /// The request headers.
    pub headers: HeaderMap,
    /// The request body bytes (the same bytes on every retry).
    pub body: Bytes,
}

type RequestHook = Arc<dyn Fn(&RequestInfo) + Send + Sync>;
pub(crate) type FrameHook = Arc<dyn Fn(&RawFrame) + Send + Sync>;

#[derive(Clone, Default)]
struct Hooks {
    on_request: Option<RequestHook>,
    on_raw_frame: Option<FrameHook>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("on_request", &self.on_request.is_some())
            .field("on_raw_frame", &self.on_raw_frame.is_some())
            .finish()
    }
}

/// Builds a [`Client`].
#[derive(Debug, Default)]
pub struct ClientBuilder {
    config: ClientConfig,
    http: Option<reqwest::Client>,
    hooks: Hooks,
}

impl ClientBuilder {
    /// Base URL; `{base}/responses` is requested. No `/v1` is ever added for you.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.config.base_url = url.into();
        self
    }

    /// API key, sent as `Authorization: Bearer`.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.config.api_key = Some(ApiKey::new(key));
        self
    }

    /// `OpenAI-Organization` header.
    pub fn organization(mut self, org: impl Into<String>) -> Self {
        self.config.organization = Some(org.into());
        self
    }

    /// `OpenAI-Project` header.
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.config.project = Some(project.into());
        self
    }

    /// Text appended to the `User-Agent`.
    pub fn user_agent(mut self, suffix: impl Into<String>) -> Self {
        self.config.user_agent_suffix = Some(suffix.into());
        self
    }

    /// Add a header, applied after the defaults (it can override them).
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.extra_headers.push((name.into(), value.into()));
        self
    }

    /// Use your own `reqwest::Client`. It must not set `ClientBuilder::timeout` (a
    /// whole-response timeout would kill long streams). `connect_timeout` below then
    /// has no effect; configure it on your client.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http = Some(client);
        self
    }

    /// Connect timeout for a client this crate builds. Default 10 s.
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.config.connect_timeout = d;
        self
    }

    /// Wait for response headers, per attempt. Default 30 s.
    pub fn response_headers_timeout(mut self, d: Duration) -> Self {
        self.config.response_headers_timeout = d;
        self
    }

    /// Max gap between body chunks. Default 60 s.
    pub fn idle_timeout(mut self, d: Duration) -> Self {
        self.config.idle_timeout = Some(d);
        self
    }

    /// Turn the idle timeout off.
    pub fn no_idle_timeout(mut self) -> Self {
        self.config.idle_timeout = None;
        self
    }

    /// Retries after the first attempt (default 2; 0 disables retries).
    pub fn max_retries(mut self, n: u32) -> Self {
        self.config.retry.max_retries = n;
        self
    }

    /// Replace all retry settings.
    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.config.retry = retry;
        self
    }

    /// Whether to send `Cache-Control: no-cache` (default `true`). Pass `false` for
    /// Node SDK parity: the SDK sends no `Cache-Control` header.
    pub fn send_cache_control(mut self, on: bool) -> Self {
        self.config.send_cache_control = on;
        self
    }

    /// Whether a response that returned 2xx headers and then failed before the first
    /// body byte (connection drop, empty body, idle timeout) is retried (default
    /// `true`). Pass `false` for Node SDK parity: the SDK returns as soon as headers
    /// arrive, so the failure is returned instead (one request). Connect errors,
    /// header timeouts and retryable statuses are retried either way.
    pub fn retry_after_success_headers(mut self, on: bool) -> Self {
        self.config.retry_after_success_headers = on;
        self
    }

    /// Largest SSE frame accepted.
    pub fn max_frame_size(mut self, bytes: usize) -> Self {
        self.config.max_frame_size = Some(bytes);
        self
    }

    /// Call `hook` with every outgoing attempt (once per retry too) just before it is
    /// sent. For logging and parity tests; keep it fast, it runs inline.
    pub fn on_request(mut self, hook: impl Fn(&RequestInfo) + Send + Sync + 'static) -> Self {
        self.hooks.on_request = Some(Arc::new(hook));
        self
    }

    /// Call `hook` with every SSE frame of every stream this client returns, before
    /// the frame is decoded into an event (so it also sees `[DONE]` and frames that
    /// fail to decode). Keep it fast, it runs inline.
    pub fn on_raw_frame(mut self, hook: impl Fn(&RawFrame) + Send + Sync + 'static) -> Self {
        self.hooks.on_raw_frame = Some(Arc::new(hook));
        self
    }

    /// Validate and build.
    pub fn build(self) -> Result<Client, Error> {
        let mut client = Client::from_parts(self.config, self.http)?;
        Arc::get_mut(&mut client.inner)
            .expect("client was just created")
            .hooks = self.hooks;
        Ok(client)
    }
}

struct Inner {
    config: ClientConfig,
    url: Url,
    transport: Box<dyn Transport>,
    hooks: Hooks,
}

/// A client for `POST {base}/responses` with `stream: true`. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

/// Outcome of one attempt that did not produce a stream: the error and whether the
/// retry rules allow another attempt.
struct Failed {
    error: Error,
    retryable: bool,
}

impl Client {
    /// Start a builder with the defaults (base URL `https://api.openai.com/v1`).
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// Build a client from the environment: `OPENAI_API_KEY` (required),
    /// `OPENAI_BASE_URL` (default `https://api.openai.com/v1`), and the optional
    /// `OPENAI_ORG_ID` / `OPENAI_PROJECT_ID`. Empty values count as unset. Everything
    /// else keeps its default; use [`Client::builder`] for more control.
    pub fn from_env() -> Result<Client, Error> {
        Self::from_env_with(|k| std::env::var(k).ok())
    }

    fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Result<Client, Error> {
        let get = |k: &str| get(k).filter(|v| !v.is_empty());
        let key = get("OPENAI_API_KEY")
            .ok_or_else(|| Error::Config("OPENAI_API_KEY is not set".into()))?;
        let mut b = Client::builder().api_key(key);
        if let Some(v) = get("OPENAI_BASE_URL") {
            b = b.base_url(v);
        }
        if let Some(v) = get("OPENAI_ORG_ID") {
            b = b.organization(v);
        }
        if let Some(v) = get("OPENAI_PROJECT_ID") {
            b = b.project(v);
        }
        b.build()
    }

    /// Build from a complete config.
    pub fn new(config: ClientConfig) -> Result<Client, Error> {
        Self::from_parts(config, None)
    }

    fn from_parts(config: ClientConfig, http: Option<reqwest::Client>) -> Result<Client, Error> {
        let url = responses_url(&config.base_url)?;
        build_headers(&config)?;
        let http = match http {
            Some(c) => c,
            // Never `.timeout()`: that bounds the whole response and kills long streams.
            None => reqwest::Client::builder()
                .connect_timeout(config.connect_timeout)
                .build()
                .map_err(|e| Error::Config(format!("could not build HTTP client: {e}")))?,
        };
        Ok(Self::with_transport(
            config,
            url,
            Box::new(ReqwestTransport(http)),
        ))
    }

    fn with_transport(config: ClientConfig, url: Url, transport: Box<dyn Transport>) -> Client {
        Client {
            inner: Arc::new(Inner {
                config,
                url,
                transport,
                hooks: Hooks::default(),
            }),
        }
    }

    /// The configuration in use.
    pub fn config(&self) -> &ClientConfig {
        &self.inner.config
    }

    /// The full URL requests are sent to.
    pub fn url(&self) -> &Url {
        &self.inner.url
    }

    /// The headers a request would carry. The Authorization value is marked
    /// sensitive, so `Debug` redacts it.
    pub fn build_headers(&self) -> Result<HeaderMap, Error> {
        build_headers(&self.inner.config)
    }

    /// The exact request body bytes [`Client::stream`] would send for `request`
    /// (see [`Request::build_body`]). For parity tests against another client.
    pub fn build_request_body(&self, request: &Request) -> Result<Bytes, Error> {
        request.build_body()
    }

    /// Send the request and return its event stream. Returns once the first body byte
    /// has arrived; connection, header and pre-first-byte failures are retried per the
    /// retry settings, nothing after that is. Dropping the returned future (or stream)
    /// cancels everything, including a pending backoff sleep.
    pub async fn stream(&self, request: Request) -> Result<ResponseStream, Error> {
        self.stream_with_meta(request).await.map(|(_, s)| s)
    }

    /// Like [`Client::stream`], also returning status, headers and the retry count.
    pub async fn stream_with_meta(
        &self,
        request: Request,
    ) -> Result<(ResponseMeta, ResponseStream), Error> {
        let (meta, body, first, idle) = self.connect(request).await?;
        let stream = ResponseStream::new(
            body,
            first,
            idle,
            self.inner.config.max_frame_size,
            self.inner.hooks.on_raw_frame.clone(),
        );
        Ok((meta, stream))
    }

    /// Like [`Client::stream`] but yields the SSE frames undecoded, as
    /// [`RawFrame`]s, with no event decoding and no terminal-event
    /// rules (a `response.failed` is just a frame; `[DONE]` is yielded as a frame).
    /// Connect, retry, idle timeout and drop-to-cancel behave exactly as for
    /// [`Client::stream`]. The stream ends at EOF or after the first `Err`
    /// (transport error, idle timeout); decode problems (`Error::Decode` for invalid
    /// UTF-8, `Error::FrameTooLarge`) are yielded without ending it.
    pub async fn stream_raw(&self, request: Request) -> Result<RawFrameStream, Error> {
        self.stream_raw_with_meta(request).await.map(|(_, s)| s)
    }

    /// Like [`Client::stream_raw`], also returning status, headers and the retry count.
    pub async fn stream_raw_with_meta(
        &self,
        request: Request,
    ) -> Result<(ResponseMeta, RawFrameStream), Error> {
        let (meta, body, first, idle) = self.connect(request).await?;
        let stream = RawFrameStream::new(
            body,
            first,
            idle,
            self.inner.config.max_frame_size,
            self.inner.hooks.on_raw_frame.clone(),
        );
        Ok((meta, stream))
    }

    /// Send, retrying before the first body byte; returns the body and its first chunk.
    async fn connect(
        &self,
        request: Request,
    ) -> Result<(ResponseMeta, BodyStream, Bytes, Option<Duration>), Error> {
        let cfg = &self.inner.config;
        let body = request.build_body()?;
        let headers = build_headers(cfg)?;
        let retry_cfg = request.retry_override().unwrap_or(&cfg.retry).clone();
        let idle = request.idle_timeout_override().unwrap_or(cfg.idle_timeout);
        let mut retries = 0u32;
        loop {
            match self.attempt(&body, &headers, idle, &retry_cfg).await {
                Ok((mut meta, body, first)) => {
                    meta.retries = retries;
                    return Ok((meta, body, first, idle));
                }
                Err(failed) => {
                    if !failed.retryable || retries >= retry_cfg.max_retries {
                        return Err(failed.error);
                    }
                    let response_headers = match &failed.error {
                        Error::Http { headers, .. } => Some(&**headers),
                        _ => None,
                    };
                    let delay = retry::delay_before_retry(
                        &retry_cfg,
                        response_headers,
                        retries,
                        fastrand::f64(),
                        SystemTime::now(),
                    );
                    sleep(delay).await;
                    retries += 1;
                }
            }
        }
    }

    async fn attempt(
        &self,
        body: &Bytes,
        headers: &HeaderMap,
        idle: Option<Duration>,
        retry_cfg: &RetryConfig,
    ) -> Result<(ResponseMeta, BodyStream, Bytes), Failed> {
        let cfg = &self.inner.config;
        let transport_retry = retry_cfg.retry_on_connect_error;
        // After 2xx headers, retrying is optional (the Node SDK never does).
        let body_retry = transport_retry && cfg.retry_after_success_headers;
        if let Some(hook) = &self.inner.hooks.on_request {
            hook(&RequestInfo {
                method: reqwest::Method::POST,
                url: self.inner.url.clone(),
                headers: headers.clone(),
                body: body.clone(),
            });
        }
        let send = self
            .inner
            .transport
            .send(self.inner.url.clone(), headers.clone(), body.clone());
        let response = match timeout(cfg.response_headers_timeout, send).await {
            Err(_) => {
                return Err(Failed {
                    error: Error::Timeout(TimeoutKind::Headers),
                    retryable: transport_retry,
                });
            }
            Ok(Err(e)) => return Err(classify_send_error(e, transport_retry)),
            Ok(Ok(r)) => r,
        };
        if !(200..300).contains(&response.status) {
            return Err(self
                .http_failure(response, cfg.response_headers_timeout)
                .await);
        }
        let meta = ResponseMeta {
            status: response.status,
            headers: response.headers,
            retries: 0,
        };
        let mut body = response.body;
        // Wait for the first body byte; failures up to here are retryable.
        let first = loop {
            let next = match idle {
                Some(d) => match timeout(d, body.next()).await {
                    Ok(n) => n,
                    Err(_) => {
                        return Err(Failed {
                            error: Error::Timeout(TimeoutKind::Idle),
                            retryable: body_retry,
                        });
                    }
                },
                None => body.next().await,
            };
            match next {
                Some(Ok(chunk)) if chunk.is_empty() => continue,
                Some(Ok(chunk)) => break chunk,
                Some(Err(source)) => {
                    return Err(Failed {
                        error: Error::Transport {
                            source,
                            retryable: body_retry,
                        },
                        retryable: body_retry,
                    });
                }
                None => {
                    return Err(Failed {
                        error: Error::Transport {
                            source: "connection closed before any body byte".into(),
                            retryable: body_retry,
                        },
                        retryable: body_retry,
                    });
                }
            }
        };
        Ok((meta, body, first))
    }

    async fn http_failure(&self, response: TransportResponse, read_timeout: Duration) -> Failed {
        let status = response.status;
        let headers = response.headers;
        let mut raw = Vec::new();
        let mut stream = response.body;
        let _ = timeout(read_timeout, async {
            while let Some(Ok(chunk)) = stream.next().await {
                let room = MAX_ERROR_BODY - raw.len();
                raw.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if raw.len() >= MAX_ERROR_BODY {
                    break;
                }
            }
        })
        .await;
        let raw_body = String::from_utf8_lossy(&raw).into_owned();
        let body = serde_json::from_str::<serde_json::Value>(&raw_body)
            .ok()
            .and_then(|v| parse_error_body(&v))
            .map(Box::new);
        let retryable = retry::should_retry_status(status, &headers);
        let retry_after = retry::server_delay(
            &headers,
            SystemTime::now(),
            self.inner.config.retry.max_server_delay,
        );
        let request_id = headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Failed {
            error: Error::Http {
                status,
                body,
                raw_body,
                headers: Box::new(headers),
                request_id,
                retry_after,
                retryable,
            },
            retryable,
        }
    }
}

fn classify_send_error(e: SendError, transport_retry: bool) -> Failed {
    match e {
        SendError::Builder(msg) => Failed {
            error: Error::Config(format!("invalid request: {msg}")),
            retryable: false,
        },
        SendError::ConnectTimeout => Failed {
            error: Error::Timeout(TimeoutKind::Connect),
            retryable: transport_retry,
        },
        SendError::Other(source) => Failed {
            error: Error::Transport {
                source,
                retryable: transport_retry,
            },
            retryable: transport_retry,
        },
    }
}

/// `{"error": {code, message, param, type}}` (OpenAI and LiteLLM) or a flat object.
fn parse_error_body(v: &serde_json::Value) -> Option<ApiErrorBody> {
    let obj = v.get("error").filter(|e| e.is_object()).unwrap_or(v);
    obj.as_object()?;
    let s = |k: &str| obj.get(k).and_then(|x| x.as_str()).map(str::to_owned);
    let body = ApiErrorBody {
        code: s("code"),
        message: s("message"),
        param: s("param"),
        error_type: s("type"),
    };
    (body != ApiErrorBody::default()).then_some(body)
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
