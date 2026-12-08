//! Credentials, client configuration and the edge/region hostname rewrite.

use std::fmt;
use std::time::Duration;

use super::HttpClient;
use super::error::Error;
use super::retry::RetryPolicy;

/// The default API origin.
pub const DEFAULT_BASE_URL: &str = "https://api.twilio.com";
const DEFAULT_HOST: &str = "api.twilio.com";
/// Whole-request timeout, twilio-node's `DEFAULT_TIMEOUT`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A secret whose `Debug` output is redacted. There is no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// The secret text. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl From<String> for Secret {
    fn from(v: String) -> Self {
        Secret(v)
    }
}

impl From<&str> for Secret {
    fn from(v: &str) -> Self {
        Secret(v.to_owned())
    }
}

/// How to authenticate. The account SID is always the one in the URL path.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Credentials {
    /// Account SID and Auth Token.
    AuthToken {
        /// The account SID (`AC...`).
        account_sid: String,
        /// The Auth Token.
        auth_token: Secret,
    },
    /// An API key: basic auth with the key SID and secret, requests still go to the account.
    ApiKey {
        /// The account SID (`AC...`).
        account_sid: String,
        /// The API key SID (`SK...`).
        key_sid: String,
        /// The API key secret.
        secret: Secret,
    },
}

impl Credentials {
    /// Account SID and Auth Token.
    pub fn auth_token(account_sid: impl Into<String>, auth_token: impl Into<Secret>) -> Self {
        Credentials::AuthToken {
            account_sid: account_sid.into(),
            auth_token: auth_token.into(),
        }
    }

    /// Account SID plus an API key.
    pub fn api_key(
        account_sid: impl Into<String>,
        key_sid: impl Into<String>,
        secret: impl Into<Secret>,
    ) -> Self {
        Credentials::ApiKey {
            account_sid: account_sid.into(),
            key_sid: key_sid.into(),
            secret: secret.into(),
        }
    }

    /// Read `TWILIO_ACCOUNT_SID` plus either `TWILIO_API_KEY` and `TWILIO_API_SECRET` or
    /// `TWILIO_AUTH_TOKEN`.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub(crate) fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        let account_sid = non_empty("TWILIO_ACCOUNT_SID")
            .ok_or_else(|| Error::Config("TWILIO_ACCOUNT_SID is not set".into()))?;
        if let (Some(key), Some(secret)) =
            (non_empty("TWILIO_API_KEY"), non_empty("TWILIO_API_SECRET"))
        {
            return Ok(Self::api_key(account_sid, key, secret));
        }
        let token = non_empty("TWILIO_AUTH_TOKEN").ok_or_else(|| {
            Error::Config("set TWILIO_AUTH_TOKEN, or TWILIO_API_KEY and TWILIO_API_SECRET".into())
        })?;
        Ok(Self::auth_token(account_sid, token))
    }

    pub(crate) fn account_sid(&self) -> &str {
        match self {
            Credentials::AuthToken { account_sid, .. }
            | Credentials::ApiKey { account_sid, .. } => account_sid,
        }
    }

    pub(crate) fn basic_auth(&self) -> (&str, &str) {
        match self {
            Credentials::AuthToken {
                account_sid,
                auth_token,
            } => (account_sid, auth_token.expose()),
            Credentials::ApiKey {
                key_sid, secret, ..
            } => (key_sid, secret.expose()),
        }
    }
}

/// Settings for [`Client`](super::Client). Build with [`ClientConfig::new`] and the setters.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ClientConfig {
    pub(crate) credentials: Credentials,
    pub(crate) base_url: Option<String>,
    pub(crate) edge: Option<String>,
    pub(crate) region: Option<String>,
    pub(crate) timeout: Duration,
    pub(crate) retry: RetryPolicy,
    pub(crate) user_agent_suffix: Option<String>,
    pub(crate) http_client: Option<HttpClient>,
}

impl ClientConfig {
    /// Defaults: `https://api.twilio.com`, 30 s timeout, no edge or region.
    pub fn new(credentials: Credentials) -> Self {
        ClientConfig {
            credentials,
            base_url: None,
            edge: None,
            region: None,
            timeout: DEFAULT_TIMEOUT,
            retry: RetryPolicy::none(),
            user_agent_suffix: None,
            http_client: None,
        }
    }

    /// Send requests to this origin (for tests, fakes and proxies; a path prefix is allowed).
    /// No edge/region rewrite happens for a custom base URL.
    #[must_use]
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Twilio edge location (for example `sydney`), see [`rewrite_host`].
    #[must_use]
    pub fn edge(mut self, edge: impl Into<String>) -> Self {
        self.edge = Some(edge.into());
        self
    }

    /// Twilio region (for example `au1`), see [`rewrite_host`].
    #[must_use]
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Fill `edge` and `region` from `TWILIO_EDGE` and `TWILIO_REGION` (twilio-node reads them
    /// implicitly; here it is opt-in). Values already set are kept.
    #[must_use]
    pub fn edge_region_from_env(self) -> Self {
        self.edge_region_from_lookup(|k| std::env::var(k).ok())
    }

    pub(crate) fn edge_region_from_lookup(mut self, get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        if self.edge.is_none() {
            self.edge = non_empty("TWILIO_EDGE");
        }
        if self.region.is_none() {
            self.region = non_empty("TWILIO_REGION");
        }
        self
    }

    /// Whole-request timeout (default 30 s).
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Retry policy (default [`RetryPolicy::none`]: one attempt).
    #[must_use]
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Text appended to the `User-Agent`.
    #[must_use]
    pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.user_agent_suffix = Some(suffix.into());
        self
    }

    /// Use this `reqwest::Client` (shared pool, proxy, custom TLS). Its redirect policy is
    /// yours; the request timeout set here still applies per request.
    #[must_use]
    pub fn http_client(mut self, client: HttpClient) -> Self {
        self.http_client = Some(client);
        self
    }

    /// The origin requests go to: the base URL as given, or `https://` plus the default host
    /// rewritten for edge and region.
    pub(crate) fn effective_base_url(&self) -> String {
        match &self.base_url {
            Some(url) => url.trim_end_matches('/').to_owned(),
            None => format!(
                "https://{}",
                rewrite_host(DEFAULT_HOST, self.edge.as_deref(), self.region.as_deref())
            ),
        }
    }
}

/// twilio-node's `BaseTwilio.getHostname`: put an edge and/or region into a Twilio host name.
///
/// The host is split into `product.[edge.][region.]domain` (`domain` = last two labels). A
/// two-label prefix `product.x` means `x` is the region. The region is the argument, else the
/// one in the host, else `us1` when an edge is given; with no region the host is returned
/// unchanged.
///
/// ```
/// use conversation_relay_kit::rest::rewrite_host;
/// assert_eq!(rewrite_host("api.twilio.com", Some("sydney"), Some("au1")), "api.sydney.au1.twilio.com");
/// assert_eq!(rewrite_host("api.twilio.com", Some("sydney"), None), "api.sydney.us1.twilio.com");
/// assert_eq!(rewrite_host("api.twilio.com", None, None), "api.twilio.com");
/// ```
pub fn rewrite_host(host: &str, edge: Option<&str>, region: Option<&str>) -> String {
    let edge = edge.filter(|s| !s.is_empty());
    let region = region.filter(|s| !s.is_empty());
    let labels: Vec<&str> = host.split('.').collect();
    let domain_start = labels.len().saturating_sub(2);
    let domain = labels[domain_start..].join(".");
    // prefix = everything before the domain (empty with at most two labels)
    let prefix: &[&str] = if labels.len() > 2 {
        &labels[..domain_start]
    } else {
        &[]
    };
    let product = prefix.first().copied().filter(|s| !s.is_empty());
    let mut host_edge = prefix.get(1).copied().filter(|s| !s.is_empty());
    let mut host_region = prefix.get(2).copied().filter(|s| !s.is_empty());
    if host_edge.is_some() && host_region.is_none() {
        host_region = host_edge.take();
    }
    let Some(region) = region.or(host_region).or(edge.map(|_| "us1")) else {
        return host.to_owned();
    };
    let edge = edge.or(host_edge);
    [product, edge, Some(region), Some(domain.as_str())]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn credentials_from_lookup() {
        let c = Credentials::from_lookup(env(&[
            ("TWILIO_ACCOUNT_SID", "ACx"),
            ("TWILIO_AUTH_TOKEN", "tok"),
        ]))
        .unwrap();
        assert_eq!(c, Credentials::auth_token("ACx", "tok"));
        let c = Credentials::from_lookup(env(&[
            ("TWILIO_ACCOUNT_SID", "ACx"),
            ("TWILIO_AUTH_TOKEN", "tok"),
            ("TWILIO_API_KEY", "SKx"),
            ("TWILIO_API_SECRET", "sec"),
        ]))
        .unwrap();
        assert_eq!(c, Credentials::api_key("ACx", "SKx", "sec"));
        assert!(Credentials::from_lookup(env(&[("TWILIO_AUTH_TOKEN", "tok")])).is_err());
        assert!(Credentials::from_lookup(env(&[("TWILIO_ACCOUNT_SID", "ACx")])).is_err());
    }

    #[test]
    fn edge_region_from_lookup_keeps_explicit_values() {
        let cfg = ClientConfig::new(Credentials::auth_token("ACx", "t"))
            .region("ie1")
            .edge_region_from_lookup(env(&[("TWILIO_EDGE", "dublin"), ("TWILIO_REGION", "au1")]));
        assert_eq!(
            cfg.effective_base_url(),
            "https://api.dublin.ie1.twilio.com"
        );
        let cfg = ClientConfig::new(Credentials::auth_token("ACx", "t"))
            .edge_region_from_lookup(env(&[("TWILIO_EDGE", ""), ("TWILIO_REGION", "")]));
        assert_eq!(cfg.effective_base_url(), DEFAULT_BASE_URL);
    }

    #[test]
    fn secret_debug_is_redacted() {
        assert_eq!(format!("{:?}", Secret::new("abc")), "Secret(<redacted>)");
    }
}
