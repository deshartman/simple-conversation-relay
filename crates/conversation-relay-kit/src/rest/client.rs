use std::sync::Arc;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use serde_json::Value;

use super::HttpClient;
use super::config::{ClientConfig, Credentials};
use super::endpoint::{Endpoint, Method, Response};
use super::error::{ApiError, Error, body_prefix};
use super::form::Form;
use super::resources::{Calls, Messages};

struct Inner {
    http: HttpClient,
    credentials: Credentials,
    base_url: String,
    timeout: std::time::Duration,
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
        self.send_once(&method, path, form).await
    }

    async fn send_once(&self, method: &Method, path: &str, form: &Form) -> Result<RawReply, Error> {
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
            .header(
                USER_AGENT,
                HeaderValue::from_str(&inner.user_agent)
                    .map_err(|_| Error::Config("user agent suffix is not a valid header".into()))?,
            )
            .timeout(inner.timeout)
            .body(form.encode())
            .send()
            .await
            .map_err(map_reqwest)?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.text().await.map_err(map_reqwest)?;
        if !(200..300).contains(&status) {
            return Err(Error::Api(Box::new(ApiError::from_response(status, body))));
        }
        Ok(RawReply {
            status,
            headers,
            body,
        })
    }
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
