use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER, USER_AGENT};
use serde_json::Value;

use super::HttpClient;
use super::config::{ClientConfig, Credentials};
use super::endpoint::{Endpoint, Method, Response};
use super::error::{ApiError, Error, body_prefix};
use super::form::Form;
use super::resources::{Calls, Messages};
use super::retry::RetryPolicy;

struct Inner {
    http: HttpClient,
    credentials: Credentials,
    base_url: String,
    timeout: Duration,
    retry: RetryPolicy,
    user_agent: String,
}

/// A Twilio REST client. Cheap to clone; clones share the connection pool.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.inner.base_url)
            .field("credentials", &self.inner.credentials)
            .finish_non_exhaustive()
    }
}

/// What came back before any decoding.
struct RawReply {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Client {
    /// Build a client. Without an injected `reqwest::Client` a new one is built that does not
    /// follow redirects (a 3xx is an error, like twilio-node).
    pub fn new(config: ClientConfig) -> Result<Client, Error> {
        let base_url = config.effective_base_url();
        let user_agent = user_agent(config.user_agent_suffix.as_deref());
        if HeaderValue::from_str(&user_agent).is_err() {
            return Err(Error::Config(
                "user agent suffix is not a valid header value".into(),
            ));
        }
        let http = match config.http_client {
            Some(c) => c,
            None => reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| Error::Config(format!("cannot build http client: {e}")))?,
        };
        Ok(Client {
            inner: Arc::new(Inner {
                http,
                credentials: config.credentials,
                base_url,
                timeout: config.timeout,
                retry: config.retry,
                user_agent,
            }),
        })
    }

    /// Credentials from `TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN` (or `TWILIO_API_KEY` and
    /// `TWILIO_API_SECRET`) and edge/region from `TWILIO_EDGE`, `TWILIO_REGION`.
    pub fn from_env() -> Result<Client, Error> {
        Client::new(ClientConfig::new(Credentials::from_env()?).edge_region_from_env())
    }

    /// The origin requests go to, after any edge/region rewrite.
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    /// The `User-Agent` sent.
    pub fn user_agent(&self) -> &str {
        &self.inner.user_agent
    }

    /// Calls: create.
    pub fn calls(&self) -> Calls<'_> {
        Calls { client: self }
    }

    /// Messages: create.
    pub fn messages(&self) -> Messages<'_> {
        Messages { client: self }
    }

    /// Run an [`Endpoint`] and decode its output.
    pub async fn execute<E: Endpoint>(&self, endpoint: &E) -> Result<Response<E::Output>, Error> {
        let path = endpoint.path(self.inner.credentials.account_sid());
        let reply = self
            .send(endpoint.method(), &path, &endpoint.form())
            .await?;
        let raw = parse_json(&reply.body)?;
        let data = serde_json::from_value(raw.clone()).map_err(|source| Error::Decode {
            source,
            body_prefix: body_prefix(&reply.body),
        })?;
        Ok(Response {
            data,
            raw,
            status: reply.status,
            headers: reply.headers,
        })
    }

    /// Send a form to any path (starting with `/`) and return the JSON body undecoded.
    pub async fn request_raw(
        &self,
        method: Method,
        path: &str,
        form: &Form,
    ) -> Result<Response<Value>, Error> {
        let reply = self.send(method, path, form).await?;
        let raw = parse_json(&reply.body)?;
        Ok(Response {
            data: raw.clone(),
            raw,
            status: reply.status,
            headers: reply.headers,
        })
    }

    async fn send(&self, method: Method, path: &str, form: &Form) -> Result<RawReply, Error> {
        if !path.starts_with('/') {
            return Err(Error::Config(format!("path must start with '/': {path}")));
        }
        let policy = &self.inner.retry;
        let mut retries = 0;
        loop {
            match self.send_once(&method, path, form).await {
                Ok(reply) => return Ok(reply),
                Err((err, retry_after)) => {
                    if retries >= policy.retries() || !policy.should_retry(&err) {
                        return Err(err);
                    }
                    retries += 1;
                    let delay = policy.delay_for(retries, retry_after);
                    #[cfg(feature = "tracing")]
                    tracing::warn!(
                        retry = retries,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "retrying twilio request"
                    );
                    policy.sleep(delay).await;
                }
            }
        }
    }

    async fn send_once(
        &self,
        method: &Method,
        path: &str,
        form: &Form,
    ) -> Result<RawReply, (Error, Option<Duration>)> {
        let inner = &self.inner;
        let (user, pass) = inner.credentials.basic_auth();
        let url = format!("{}{}", inner.base_url, path);
        let response = inner
            .http
            .request(method.clone(), url)
            .basic_auth(user, Some(pass))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json")
            .header("Accept-Charset", "utf-8")
            .header(USER_AGENT, &inner.user_agent)
            .timeout(inner.timeout)
            .body(form.encode())
            .send()
            .await
            .map_err(|e| (map_reqwest(e), None))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.text().await.map_err(|e| (map_reqwest(e), None))?;
        if !(200..300).contains(&status) {
            let retry_after = retry_after(&headers);
            return Err((
                Error::Api(Box::new(ApiError::from_response(status, body))),
                retry_after,
            ));
        }
        Ok(RawReply {
            status,
            headers,
            body,
        })
    }
}

/// A numeric `Retry-After` (seconds). HTTP dates are not parsed.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let secs = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(Duration::from_secs(secs))
}

fn map_reqwest(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::Timeout
    } else {
        Error::Http(e)
    }
}

fn parse_json(body: &str) -> Result<Value, Error> {
    serde_json::from_str(body).map_err(|source| Error::Decode {
        source,
        body_prefix: body_prefix(body),
    })
}

fn user_agent(suffix: Option<&str>) -> String {
    let base = format!(
        "conversation-relay-kit/{} (rust {} {})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    match suffix.filter(|s| !s.is_empty()) {
        Some(s) => format!("{base} {s}"),
        None => base,
    }
}
