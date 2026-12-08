//! `axum` middleware and a WebSocket-upgrade guard (feature `axum`).
//!
//! [`validate_twilio_form`] behaves like twilio-node's `webhook()` middleware: no
//! `X-Twilio-Signature` header is a 400, a bad signature is a 403
//! (`Twilio Request Validation Failed.`), a good one continues with the body intact.
//!
//! ```no_run
//! use axum::{Router, middleware::from_fn_with_state, routing::post};
//! use conversation_relay_kit::signature::Validator;
//! use conversation_relay_kit::signature::axum::{
//!     PublicUrl, TwilioSignatureConfig, validate_twilio_form,
//! };
//!
//! let config = TwilioSignatureConfig::new(
//!     Validator::new("test_auth_token"),
//!     // Behind a proxy or tunnel the request's Host is not the public one: pin it.
//!     PublicUrl::fixed("https", "example.ngrok.test"),
//! );
//! let app: Router = Router::new()
//!     .route("/voice", post(|| async { "ok" }))
//!     .layer(from_fn_with_state(config, validate_twilio_form));
//! # let _ = app;
//! ```

use std::sync::Arc;

use ::axum::body::{Body, to_bytes};
use ::axum::extract::{Request, State};
use ::axum::http::header::{CONTENT_TYPE, HOST};
use ::axum::http::{HeaderMap, StatusCode, Uri};
use ::axum::middleware::Next;
use ::axum::response::{IntoResponse, Response};

use super::{SIGNATURE_HEADER, SIGNATURE_SETTINGS_HEADER, Validator, Verdict, rebuild_url};

const DEFAULT_BODY_LIMIT: usize = 1024 * 1024;

/// How the public URL Twilio signed is rebuilt for a request.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum PublicUrl {
    /// A fixed scheme and host (for example `https` and the tunnel host). Use this behind a
    /// proxy, load balancer or tunnel, where the `Host` header is the internal one.
    Fixed {
        /// `https` (or `http`).
        scheme: String,
        /// Host, with the port if it is not the default.
        host: String,
    },
    /// The request's `Host` header and URI scheme (`http` when the request has none). Only
    /// correct when Twilio reaches the server directly. This crate never trusts
    /// `X-Forwarded-*` headers: that is the server's decision, express it with `Fixed`.
    FromRequest,
}

impl PublicUrl {
    /// `PublicUrl::Fixed` from parts.
    pub fn fixed(scheme: impl Into<String>, host: impl Into<String>) -> Self {
        PublicUrl::Fixed {
            scheme: scheme.into(),
            host: host.into(),
        }
    }
}

/// Settings shared by [`validate_twilio_form`] and [`ws_upgrade_guard`]. Cheap to clone.
#[derive(Clone, Debug)]
pub struct TwilioSignatureConfig {
    validator: Arc<Validator>,
    public_url: PublicUrl,
    body_limit: usize,
}

impl TwilioSignatureConfig {
    /// A validator and the way to rebuild the public URL. Bodies up to 1 MiB are buffered.
    pub fn new(validator: Validator, public_url: PublicUrl) -> Self {
        TwilioSignatureConfig {
            validator: Arc::new(validator),
            public_url,
            body_limit: DEFAULT_BODY_LIMIT,
        }
    }

    /// The largest body the middleware buffers (bigger is a 413).
    #[must_use]
    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    fn scheme_and_host(&self, headers: &HeaderMap, uri: &Uri) -> Option<(String, String)> {
        match &self.public_url {
            PublicUrl::Fixed { scheme, host } => Some((scheme.clone(), host.clone())),
            PublicUrl::FromRequest => {
                let host = headers
                    .get(HOST)
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned)
                    .or_else(|| uri.authority().map(|a| a.as_str().to_owned()))?;
                let scheme = uri.scheme_str().unwrap_or("http").to_owned();
                Some((scheme, host))
            }
        }
    }
}

fn path_and_query(uri: &Uri) -> &str {
    uri.path_and_query().map_or("/", |pq| pq.as_str())
}

fn text(status: StatusCode, body: &'static str) -> Response {
    (status, [(CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    match headers.get(name) {
        None => Ok(None),
        Some(v) => v.to_str().map(Some).map_err(|_| ()),
    }
}

fn is_form(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
        })
}

/// Validate the `X-Twilio-Signature` of a webhook. Use with
/// `axum::middleware::from_fn_with_state(config, validate_twilio_form)`.
///
/// The body is buffered (up to the config's limit) and handed on unchanged. Form bodies are
/// the signed parameters; a URL containing `bodySHA256` takes the JSON-body flow instead.
pub async fn validate_twilio_form(
    State(config): State<TwilioSignatureConfig>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();

    let signature = match header_str(&parts.headers, SIGNATURE_HEADER) {
        Ok(Some(s)) if !s.is_empty() => s,
        Ok(_) => {
            return text(
                StatusCode::BAD_REQUEST,
                "No signature header error - X-Twilio-Signature header does not exist, maybe this request is not coming from Twilio.",
            );
        }
        Err(()) => return forbidden(),
    };
    let settings = match header_str(&parts.headers, SIGNATURE_SETTINGS_HEADER) {
        Ok(s) => s,
        Err(()) => return forbidden(),
    };
    let Some((scheme, host)) = config.scheme_and_host(&parts.headers, &parts.uri) else {
        return forbidden();
    };
    let url = rebuild_url(&scheme, &host, path_and_query(&parts.uri));

    let bytes = match to_bytes(body, config.body_limit).await {
        Ok(b) => b,
        Err(_) => return text(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large."),
    };

    let verdict = if url.find("bodySHA256").is_some_and(|i| i > 0) {
        config
            .validator
            .check_json_body(&url, &bytes, signature, settings)
    } else {
        let params: Vec<(String, String)> = if is_form(&parts.headers) {
            ::url::form_urlencoded::parse(&bytes)
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        } else {
            Vec::new()
        };
        config.validator.check(&url, &params, signature, settings)
    };

    match verdict {
        Verdict::Valid { .. } => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Verdict::NoSecret => {
            #[cfg(feature = "tracing")]
            tracing::error!(
                "twilio signature settings header received but no secret is configured"
            );
            text(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Twilio request validation is not configured for this request.",
            )
        }
        #[cfg_attr(not(feature = "tracing"), allow(unused_variables))]
        other => {
            #[cfg(feature = "tracing")]
            tracing::warn!(verdict = ?other, "twilio signature rejected");
            forbidden()
        }
    }
}

fn forbidden() -> Response {
    text(StatusCode::FORBIDDEN, "Twilio Request Validation Failed.")
}

/// True when a WebSocket upgrade carries a valid `X-Twilio-Signature` for its public URL.
///
/// The signed URL is `wss://host/path?query` (`ws` when the configured scheme is `http` or
/// `ws`) with no params. Pass the URI as Twilio was given it: any server-specific path suffix
/// (for example express-ws' `/.websocket`) must already be removed.
pub fn ws_upgrade_guard(config: &TwilioSignatureConfig, headers: &HeaderMap, uri: &Uri) -> bool {
    let Ok(Some(signature)) = header_str(headers, SIGNATURE_HEADER) else {
        return false;
    };
    let Some((scheme, host)) = config.scheme_and_host(headers, uri) else {
        return false;
    };
    let ws_scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" | "ws" => "ws",
        _ => "wss",
    };
    let url = rebuild_url(ws_scheme, &host, path_and_query(uri));
    config.validator.validate_ws_upgrade(&url, signature)
}
