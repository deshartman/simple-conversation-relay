//! Webhook and WebSocket-upgrade signature validation (`X-Twilio-Signature`).
//!
//! A port of twilio-node 6.4.0 `webhooks.ts`: the HMAC over the URL plus the sorted params, the
//! URL variants Twilio might have signed (with and without port, as received and WHATWG
//! normalised, with node's legacy querystring re-encode), the `bodySHA256` flow for JSON
//! webhooks, and the SharedKey settings header. Pure and synchronous: no HTTP types.
//!
//! ```
//! use conversation_relay_kit::signature::{Validator, expected_signature, Algorithm};
//!
//! let url = "https://example.com/myapp.php?foo=1&bar=2";
//! let params = [("Digits", "1234"), ("To", "+18005551212")];
//! let sig = expected_signature("12345", url, &params, Algorithm::HmacSha1);
//! let v = Validator::new("12345");
//! assert!(v.validate(url, &params, &sig, None));
//! assert!(!v.validate(url, &params, "AAAA", None));
//! ```

mod algo;
#[cfg(feature = "axum")]
pub mod axum;
mod params;
mod querystring;
mod url;

use std::fmt;

pub use algo::{
    Algorithm, SIGNATURE_HEADER, SIGNATURE_SETTINGS_HEADER, expected_body_hash, expected_signature,
    signature_algorithm, signature_algorithm_name,
};
pub use url::rebuild_url;

use algo::{ct_eq, verify_signature};

/// Which candidate URL a signature matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UrlVariant {
    /// The URL as received, port removed.
    AsReceivedWithoutPort,
    /// The URL as received, port added (`:443` for https, `:80` otherwise).
    AsReceivedWithPort,
    /// The WHATWG-normalised URL, port removed.
    NormalizedWithoutPort,
    /// The WHATWG-normalised URL, port added.
    NormalizedWithPort,
    /// Normalised, port removed, query re-encoded like node's legacy `querystring`.
    LegacyQuerystringWithoutPort,
    /// Normalised, port added, query re-encoded like node's legacy `querystring`.
    LegacyQuerystringWithPort,
}

/// The outcome of a validation, for logging. Only [`Verdict::Valid`] means authentic.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verdict {
    /// The signature matched the given URL variant.
    Valid {
        /// The URL form that matched.
        matched: UrlVariant,
    },
    /// The signature did not match.
    Invalid,
    /// No signature header was given (twilio-node's middleware answers 400).
    MissingSignature,
    /// The algorithm in the settings header is not supported (the name is included).
    UnsupportedAlgorithm(String),
    /// No auth token (or SharedKey secret, when a settings header is present) is configured.
    NoSecret,
    /// The URL does not parse (node throws, so the request is invalid).
    BadUrl,
}

impl Verdict {
    /// True only for [`Verdict::Valid`].
    pub fn is_valid(&self) -> bool {
        matches!(self, Verdict::Valid { .. })
    }
}

/// Check a signature the way twilio-node's `validateRequest` does. `algorithm` is an algorithm
/// name (`None` or empty means `HMAC_SHA1`). An empty `secret` is allowed here, as in node;
/// [`Validator`] rejects it.
pub fn check_request<K: AsRef<str>, V: AsRef<str>>(
    secret: &str,
    signature: &str,
    url: &str,
    params: &[(K, V)],
    algorithm: Option<&str>,
) -> Verdict {
    let name = algorithm.unwrap_or("");
    let Some(alg) = Algorithm::from_name(name) else {
        return Verdict::UnsupportedAlgorithm(name.to_owned());
    };

    // Candidate URLs in node's order. Every candidate is evaluated and the first match wins, so
    // timing does not depend on which form matched.
    let mut candidates: Vec<(UrlVariant, String)> = vec![
        (UrlVariant::AsReceivedWithoutPort, url::remove_port(url)),
        (UrlVariant::AsReceivedWithPort, url::add_port(url)),
    ];
    let normalized = url::normalize(url);
    if let Some(norm) = &normalized {
        let without = url::remove_port(norm);
        let with = url::add_port(norm);
        candidates.push((UrlVariant::NormalizedWithoutPort, without.clone()));
        candidates.push((UrlVariant::NormalizedWithPort, with.clone()));
        candidates.push((
            UrlVariant::LegacyQuerystringWithoutPort,
            url::with_legacy_querystring(&without),
        ));
        candidates.push((
            UrlVariant::LegacyQuerystringWithPort,
            url::with_legacy_querystring(&with),
        ));
    }
    let mut matched = None;
    for (variant, candidate) in &candidates {
        let data = params::signing_data(candidate, params);
        let ok = verify_signature(secret, &data, signature, alg);
        if ok && matched.is_none() {
            matched = Some(*variant);
        }
    }
    match (matched, normalized) {
        (Some(matched), _) => Verdict::Valid { matched },
        (None, None) => Verdict::BadUrl,
        (None, Some(_)) => Verdict::Invalid,
    }
}

/// Check a JSON webhook the way twilio-node's `validateRequestWithBody` does: the signature
/// over the URL with no params, and the SHA-256 of the exact raw body must equal the URL's
/// `bodySHA256` query value (first occurrence; a missing value fails).
pub fn check_request_with_body(
    secret: &str,
    signature: &str,
    url: &str,
    raw_body: &[u8],
    algorithm: Option<&str>,
) -> Verdict {
    let Ok(parsed) = ::url::Url::parse(url) else {
        return Verdict::BadUrl;
    };
    let no_params: [(&str, &str); 0] = [];
    let verdict = check_request(secret, signature, url, &no_params, algorithm);
    let claimed = parsed
        .query_pairs()
        .find(|(k, _)| k == "bodySHA256")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    let body_ok = ct_eq(claimed.as_bytes(), expected_body_hash(raw_body).as_bytes());
    if verdict.is_valid() && !body_ok {
        Verdict::Invalid
    } else {
        verdict
    }
}

/// Validates Twilio webhook and WebSocket-upgrade signatures for one account.
///
/// Picks the secret and algorithm like twilio-node's `webhook()` middleware: with an
/// `X-Twilio-Webhooks-Signature-Settings` header the SharedKey secret and the header's
/// algorithm are used, otherwise the Auth Token and `HMAC_SHA1`.
#[derive(Clone)]
pub struct Validator {
    auth_token: String,
    shared_key_secret: Option<String>,
}

impl fmt::Debug for Validator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Validator")
            .field("auth_token", &"<redacted>")
            .field(
                "shared_key_secret",
                &self.shared_key_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Validator {
    /// A validator for the given Auth Token.
    pub fn new(auth_token: impl Into<String>) -> Self {
        Validator {
            auth_token: auth_token.into(),
            shared_key_secret: None,
        }
    }

    /// Also accept webhooks signed with a SharedKey (those carry the settings header).
    pub fn with_shared_key_secret(mut self, secret: impl Into<String>) -> Self {
        self.shared_key_secret = Some(secret.into());
        self
    }

    fn secret_and_algorithm<'a>(
        &'a self,
        settings_header: Option<&str>,
    ) -> Result<(&'a str, Option<String>), Verdict> {
        let settings = settings_header.filter(|s| !s.is_empty());
        let secret = match settings {
            Some(_) => self.shared_key_secret.as_deref().unwrap_or(""),
            None => self.auth_token.as_str(),
        };
        if secret.is_empty() {
            return Err(Verdict::NoSecret);
        }
        Ok((secret, settings.map(|s| signature_algorithm_name(Some(s)))))
    }

    /// Full result for a form webhook: `url` is the public URL Twilio called, `params` the form
    /// fields in any order (a repeated name acts as an array).
    pub fn check<K: AsRef<str>, V: AsRef<str>>(
        &self,
        url: &str,
        params: &[(K, V)],
        signature_header: &str,
        settings_header: Option<&str>,
    ) -> Verdict {
        if signature_header.is_empty() {
            return Verdict::MissingSignature;
        }
        match self.secret_and_algorithm(settings_header) {
            Ok((secret, alg)) => {
                check_request(secret, signature_header, url, params, alg.as_deref())
            }
            Err(v) => v,
        }
    }

    /// `check(..).is_valid()`.
    pub fn validate<K: AsRef<str>, V: AsRef<str>>(
        &self,
        url: &str,
        params: &[(K, V)],
        signature_header: &str,
        settings_header: Option<&str>,
    ) -> bool {
        self.check(url, params, signature_header, settings_header)
            .is_valid()
    }

    /// Full result for a JSON webhook (`bodySHA256` flow). `raw_body` must be the exact bytes
    /// received, never a re-serialised body.
    pub fn check_json_body(
        &self,
        url: &str,
        raw_body: &[u8],
        signature_header: &str,
        settings_header: Option<&str>,
    ) -> Verdict {
        if signature_header.is_empty() {
            return Verdict::MissingSignature;
        }
        match self.secret_and_algorithm(settings_header) {
            Ok((secret, alg)) => {
                check_request_with_body(secret, signature_header, url, raw_body, alg.as_deref())
            }
            Err(v) => v,
        }
    }

    /// `check_json_body(..).is_valid()`.
    pub fn validate_json_body(
        &self,
        url: &str,
        raw_body: &[u8],
        signature_header: &str,
        settings_header: Option<&str>,
    ) -> bool {
        self.check_json_body(url, raw_body, signature_header, settings_header)
            .is_valid()
    }

    /// Full result for a WebSocket upgrade: the signature covers the public `wss://` URL with
    /// no params, signed with the Auth Token and `HMAC_SHA1`.
    pub fn check_ws_upgrade(&self, url: &str, signature_header: &str) -> Verdict {
        let no_params: [(&str, &str); 0] = [];
        self.check(url, &no_params, signature_header, None)
    }

    /// `check_ws_upgrade(..).is_valid()`.
    pub fn validate_ws_upgrade(&self, url: &str, signature_header: &str) -> bool {
        self.check_ws_upgrade(url, signature_header).is_valid()
    }
}
