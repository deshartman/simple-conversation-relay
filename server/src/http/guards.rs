//! Request guards: the Twilio signature checks on the endpoints Twilio calls, and the three guards on `POST /outboundCall`.
//! Pure functions over header values and the config, so each can be unit-tested directly.
use crate::js::js_string;
use crate::twilio::SignatureValidator;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

/// A guard says no: the status and the body (`text/plain` for Twilio checks, JSON for outbound ones).
#[derive(Debug, Clone, PartialEq)]
pub enum Reject {
    Text { status: u16, body: &'static str },
    Json { status: u16, body: Value },
}

impl Reject {
    pub fn status(&self) -> u16 {
        match self {
            Reject::Text { status, .. } | Reject::Json { status, .. } => *status,
        }
    }
}

pub const NO_SIGNATURE_BODY: &str =
    "No signature header error - X-Twilio-Signature header does not exist, maybe this request is not coming from Twilio.";
pub const INVALID_SIGNATURE_BODY: &str = "Twilio Request Validation Failed.";

/// The form fields as twilio-node signs them: each top-level key of the parsed body with its value as JS prints it
/// (arrays contribute one pair per element; the validator de-duplicates and sorts repeated keys).
pub fn signature_params(body: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = body else { return vec![] };
    let mut out = vec![];
    for (k, v) in map {
        match v {
            Value::Array(items) => items.iter().for_each(|i| out.push((k.clone(), js_string(i)))),
            other => out.push((k.clone(), js_string(other))),
        }
    }
    out
}

/// `twilio.webhook()`: no signature header is 400, a signature that does not match is 403. The signed URL is pinned to
/// `https://<SERVER_BASE_URL><originalUrl>` (behind a tunnel the request itself says http://localhost), so `Host` and
/// `X-Forwarded-*` change nothing for HTTP webhooks.
pub fn check_webhook(
    validator: &dyn SignatureValidator,
    validate: bool,
    server_base_url: &str,
    original_url: &str,
    signature: Option<&str>,
    settings: Option<&str>,
    body: Option<&Value>,
) -> Result<(), Reject> {
    if !validate {
        return Ok(());
    }
    let Some(signature) = signature.filter(|s| !s.is_empty()) else {
        return Err(Reject::Text { status: 400, body: NO_SIGNATURE_BODY });
    };
    let url = format!("https://{server_base_url}{original_url}");
    if validator.validate_webhook(&url, &signature_params(body), signature, settings) {
        Ok(())
    } else {
        Err(Reject::Text { status: 403, body: INVALID_SIGNATURE_BODY })
    }
}

/// The path and query express-ws gave the route (`<path>/.websocket?<query>`) with the suffix taken off again, the way
/// `isValidWsUpgrade` undid it. A trailing slash on the request path is therefore not part of the signed URL.
pub fn ws_path_and_query(raw_target: &str) -> String {
    let mut parts = raw_target.split('?');
    let base = parts.next().unwrap_or("");
    let rewritten = match parts.next() {
        Some(query) => format!("{}.websocket?{query}", with_trailing_slash(base)),
        None => format!("{}.websocket", with_trailing_slash(raw_target)),
    };
    rewritten.replacen("/.websocket", "", 1)
}

fn with_trailing_slash(s: &str) -> String {
    if s.ends_with('/') { s.to_string() } else { format!("{s}/") }
}

fn first_value(v: &str) -> &str {
    v.split(',').next().unwrap_or("").trim()
}

/// `isValidWsUpgrade`: Twilio signs the `wss://` URL it was given (query included, no body params). The public URL is
/// rebuilt from `X-Forwarded-Proto` / `X-Forwarded-Host`, falling back to `Host`, since behind a tunnel the socket itself
/// is plain http on localhost. Only the first value of each header counts; `http` and `ws` mean `ws://`, anything else `wss://`.
pub fn is_valid_ws_upgrade(
    validator: &dyn SignatureValidator,
    signature: Option<&str>,
    forwarded_proto: Option<&str>,
    forwarded_host: Option<&str>,
    host: Option<&str>,
    raw_target: &str,
    auth_token: &str,
) -> bool {
    let Some(signature) = signature else { return false };
    if auth_token.is_empty() {
        return false;
    }
    let proto = first_value(forwarded_proto.unwrap_or("https"));
    let scheme = if proto == "http" || proto == "ws" { "ws" } else { "wss" };
    let host = first_value(forwarded_host.or(host).unwrap_or(""));
    validator.validate_ws(&format!("{scheme}://{host}{}", ws_path_and_query(raw_target)), signature)
}

// ---- /outboundCall -----------------------------------------------------------------------------------------------

/// Bearer-token authentication. Fails closed: with no key configured the route answers 503 rather than running
/// unauthenticated. Digests are compared (always the same length, constant time) so neither the token nor its length leaks.
pub fn outbound_auth(api_key: Option<&str>, authorization: Option<&str>) -> Result<(), Reject> {
    let Some(api_key) = api_key.filter(|k| !k.is_empty()) else {
        tracing::error!(target: "OutboundGuard", "Refusing /outboundCall: OUTBOUND_API_KEY is not configured");
        return Err(Reject::Json { status: 503, body: json!({"success": false, "error": "Outbound calling is not configured"}) });
    };
    let header = authorization.map(str::trim).unwrap_or("");
    let presented = header.strip_prefix("Bearer ").unwrap_or("");
    let presented_digest = Sha256::digest(presented.as_bytes());
    let expected_digest = Sha256::digest(api_key.as_bytes());
    if presented.is_empty() || !bool::from(presented_digest.ct_eq(&expected_digest)) {
        tracing::error!(target: "OutboundGuard", "Rejected /outboundCall: {} bearer token", if presented.is_empty() { "missing" } else { "invalid" });
        return Err(Reject::Json { status: 401, body: json!({"success": false, "error": "Unauthorized"}) });
    }
    Ok(())
}

/// The same bearer check for the routes that were open in Node (`/conversation`, `/updateResponseService`): enforced only
/// when `OUTBOUND_API_KEY` is configured, so a deployment without one behaves as before (plan section 9.1 and 9.2).
pub fn bearer_if_configured(api_key: Option<&str>, authorization: Option<&str>) -> Result<(), Reject> {
    match api_key.filter(|k| !k.is_empty()) {
        Some(_) => outbound_auth(api_key, authorization),
        None => Ok(()),
    }
}

/// Canonical E.164: `+`, a non-zero leading digit, then 1 to 14 more digits.
pub fn is_e164(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('+') else { return false };
    let b = rest.as_bytes();
    (2..=15).contains(&b.len()) && (b'1'..=b'9').contains(&b[0]) && b.iter().all(u8::is_ascii_digit)
}

/// Reject a missing or malformed destination with 400 rather than an opaque 500 from the Twilio API.
pub fn destination_valid(phone_number: Option<&Value>) -> Result<(), Reject> {
    let Some(Value::String(phone)) = phone_number.filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) else {
        return Err(Reject::Json { status: 400, body: json!({"success": false, "error": "properties.phoneNumber is required"}) });
    };
    if !is_e164(phone) {
        tracing::error!(target: "OutboundGuard", "Rejected /outboundCall: '{phone}' is not E.164");
        return Err(Reject::Json {
            status: 400,
            body: json!({"success": false, "error": format!("phoneNumber must be E.164, e.g. +61400000000 (got '{phone}')")}),
        });
    }
    Ok(())
}

/// Cap calls per rolling minute. Deliberately a **global** counter, not per client: the resource protected is Twilio
/// spend, which is shared, and a per-IP limit is bypassed by rotating addresses.
pub struct RateLimiter {
    max_per_minute: u64,
    hits: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new(max_per_minute: u64) -> Self {
        Self { max_per_minute, hits: Mutex::default() }
    }

    pub fn check(&self) -> Result<(), Reject> {
        self.check_at(Instant::now())
    }

    pub fn check_at(&self, now: Instant) -> Result<(), Reject> {
        let mut hits = self.hits.lock().unwrap();
        while hits.front().is_some_and(|h| now.saturating_duration_since(*h) >= Duration::from_secs(60)) {
            hits.pop_front();
        }
        if hits.len() as u64 >= self.max_per_minute {
            tracing::error!(target: "OutboundGuard", "Rate limited /outboundCall: {}/{} calls in the last minute", hits.len(), self.max_per_minute);
            return Err(Reject::Json {
                status: 429,
                body: json!({"success": false, "error": format!("Rate limit exceeded: at most {} calls per minute", self.max_per_minute)}),
            });
        }
        hits.push_back(now);
        tracing::info!(target: "OutboundGuard", "Outbound call allowed ({}/{} this minute)", hits.len(), self.max_per_minute);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::twilio::signature::{AllowAll, KitSignature};
    use base64::Engine;
    use hmac::{Hmac, KeyInit, Mac};
    use sha1::Sha1;

    const TOKEN: &str = "test-auth-token-0123456789";
    const HOST: &str = "example.ngrok.dev";
    const KEY: &str = "sk-test-outbound-key";

    /// An independent signer (the harness's), so these tests do not check the kit against itself.
    fn sign(url: &str, params: &[(&str, &str)], token: &str) -> String {
        let mut p: Vec<_> = params.to_vec();
        p.sort();
        p.dedup();
        let data = p.iter().fold(url.to_string(), |acc, (k, v)| format!("{acc}{k}{v}"));
        let mut mac = Hmac::<Sha1>::new_from_slice(token.as_bytes()).unwrap();
        mac.update(data.as_bytes());
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    }

    fn webhook(path: &str, body: &[(&str, &str)], signature: Option<String>) -> Result<(), Reject> {
        let b: Value = Value::Object(body.iter().map(|(k, v)| (k.to_string(), json!(v))).collect());
        check_webhook(&KitSignature::new(TOKEN), true, HOST, path, signature.as_deref(), None, Some(&b))
    }

    // ---- createTwilioSignatureValidator

    #[test]
    fn accepts_a_genuinely_signed_request() {
        let body = [("CallSid", "CA123"), ("CallStatus", "completed")];
        let sig = sign(&format!("https://{HOST}/twilioStatusCallback"), &body, TOKEN);
        assert_eq!(webhook("/twilioStatusCallback", &body, Some(sig)), Ok(()));
    }

    #[test]
    fn accepts_a_signed_handoff_payload() {
        let body = [("HandoffData", "{\"reasonCode\":\"end-call\"}")];
        let sig = sign(&format!("https://{HOST}/handoff"), &body, TOKEN);
        assert_eq!(webhook("/handoff", &body, Some(sig)), Ok(()));
    }

    #[test]
    fn rejects_a_forged_signature_with_403() {
        assert_eq!(webhook("/handoff", &[("CallSid", "CA123")], Some("not-a-real-signature".into())).unwrap_err().status(), 403);
    }

    #[test]
    fn rejects_a_signature_valid_for_a_different_body() {
        let stale = sign(&format!("https://{HOST}/handoff"), &[("CallSid", "CA-original")], TOKEN);
        assert_eq!(webhook("/handoff", &[("CallSid", "CA-tampered")], Some(stale)).unwrap_err().status(), 403);
    }

    #[test]
    fn rejects_a_signature_valid_for_a_different_path() {
        let body = [("CallSid", "CA123")];
        let sig = sign(&format!("https://{HOST}/twilioStatusCallback"), &body, TOKEN);
        assert_eq!(webhook("/handoff", &body, Some(sig)).unwrap_err().status(), 403);
    }

    #[test]
    fn rejects_a_missing_signature_header_with_400() {
        let e = webhook("/handoff", &[("CallSid", "CA123")], None).unwrap_err();
        assert_eq!(e, Reject::Text { status: 400, body: NO_SIGNATURE_BODY });
        assert_eq!(webhook("/handoff", &[], Some(String::new())).unwrap_err().status(), 400, "an empty header counts as missing");
    }

    #[test]
    fn passes_everything_through_when_validation_is_disabled() {
        assert_eq!(check_webhook(&AllowAll, false, HOST, "/handoff", None, None, None), Ok(()));
    }

    #[test]
    fn repeated_values_are_signed_de_duplicated_and_sorted() {
        let body = json!({"Digits": ["2", "1", "2"], "CallSid": "CA1"});
        let sig = sign(&format!("https://{HOST}/connectConversationRelay"), &[("CallSid", "CA1"), ("Digits", "1"), ("Digits", "2")], TOKEN);
        assert_eq!(
            check_webhook(&KitSignature::new(TOKEN), true, HOST, "/connectConversationRelay", Some(&sig), None, Some(&body)),
            Ok(())
        );
    }

    // ---- isValidWsUpgrade

    fn ws(signature: Option<&str>, token: &str) -> bool {
        is_valid_ws_upgrade(
            &KitSignature::new(token),
            signature,
            Some("https"),
            Some(HOST),
            Some("localhost:3007"),
            "/conversation-relay",
            TOKEN,
        )
    }

    #[test]
    fn accepts_an_upgrade_signed_for_the_public_wss_url() {
        let sig = sign(&format!("wss://{HOST}/conversation-relay"), &[], TOKEN);
        assert!(ws(Some(&sig), TOKEN));
    }

    #[test]
    fn rejects_a_signature_made_with_another_account_token() {
        let sig = sign(&format!("wss://{HOST}/conversation-relay"), &[], "other-account-token");
        assert!(!ws(Some(&sig), TOKEN));
    }

    #[test]
    fn rejects_a_missing_signature() {
        assert!(!ws(None, TOKEN));
    }

    #[test]
    fn rejects_a_signature_for_a_different_host() {
        let sig = sign("wss://evil.example/conversation-relay", &[], TOKEN);
        assert!(!ws(Some(&sig), TOKEN));
    }

    #[test]
    fn the_public_url_is_rebuilt_from_the_first_forwarded_values_and_express_ws_rewrites_the_path() {
        assert_eq!(ws_path_and_query("/conversation-relay"), "/conversation-relay");
        assert_eq!(ws_path_and_query("/conversation-relay/"), "/conversation-relay");
        assert_eq!(ws_path_and_query("/conversation-relay?x=1"), "/conversation-relay?x=1");
        let sig = sign("ws://scr.example.test/conversation-relay?x=1", &[], TOKEN);
        assert!(is_valid_ws_upgrade(
            &KitSignature::new(TOKEN),
            Some(&sig),
            Some("http, https"),
            Some("scr.example.test, proxy"),
            None,
            "/conversation-relay?x=1",
            TOKEN
        ));
    }

    // ---- outbound guards

    #[test]
    fn accepts_a_correct_bearer_token() {
        assert_eq!(outbound_auth(Some(KEY), Some(&format!("Bearer {KEY}"))), Ok(()));
        assert_eq!(outbound_auth(Some(KEY), Some(&format!("Bearer {KEY} "))), Ok(()), "Node trims trailing spaces in header values");
    }

    #[test]
    fn rejects_a_wrong_token_with_401() {
        assert_eq!(outbound_auth(Some(KEY), Some("Bearer wrong-key")).unwrap_err().status(), 401);
    }

    #[test]
    fn rejects_a_missing_authorization_header_with_401() {
        assert_eq!(outbound_auth(Some(KEY), None).unwrap_err().status(), 401);
    }

    #[test]
    fn rejects_a_token_supplied_without_the_bearer_scheme() {
        assert_eq!(outbound_auth(Some(KEY), Some(KEY)).unwrap_err().status(), 401);
        assert_eq!(outbound_auth(Some(KEY), Some(&format!("bearer {KEY}"))).unwrap_err().status(), 401);
    }

    #[test]
    fn fails_closed_with_503_when_no_key_is_configured() {
        assert_eq!(outbound_auth(None, Some("Bearer anything")).unwrap_err().status(), 503);
    }

    #[test]
    fn does_not_accept_an_empty_token_against_an_empty_key() {
        assert_eq!(outbound_auth(Some(""), Some("Bearer ")).unwrap_err().status(), 503);
    }

    #[test]
    fn destination_validator_cases() {
        let cases: [(&str, Option<Value>, bool); 9] = [
            ("a valid AU mobile", Some(json!("+61491570006")), true),
            ("a valid US number", Some(json!("+14155551234")), true),
            ("no plus prefix", Some(json!("61491570006")), false),
            ("a leading zero after +", Some(json!("+0491570006")), false),
            ("letters", Some(json!("+61abc")), false),
            ("too long for E.164", Some(json!("+1234567890123456")), false),
            ("an empty string", Some(json!("")), false),
            ("a missing value", None, false),
            ("a non-string", Some(json!(61491570006u64)), false),
        ];
        for (label, phone, should_pass) in cases {
            let r = destination_valid(phone.as_ref());
            assert_eq!(r.is_ok(), should_pass, "{label}");
            if let Err(e) = r {
                assert_eq!(e.status(), 400, "{label}");
            }
        }
    }

    #[test]
    fn allows_calls_up_to_the_limit_and_rejects_the_next_with_429() {
        let limiter = RateLimiter::new(3);
        for _ in 0..3 {
            assert!(limiter.check().is_ok());
        }
        assert_eq!(limiter.check().unwrap_err().status(), 429);
    }

    #[test]
    fn frees_capacity_once_the_calls_age_out_of_the_rolling_minute() {
        let limiter = RateLimiter::new(2);
        let t0 = Instant::now();
        assert!(limiter.check_at(t0).is_ok());
        assert!(limiter.check_at(t0).is_ok());
        assert_eq!(limiter.check_at(t0).unwrap_err().status(), 429);
        assert!(limiter.check_at(t0 + Duration::from_millis(60_001)).is_ok());
    }

    #[test]
    fn counts_globally_rather_than_per_client_address() {
        // There is no per-client state at all: two callers share the one quota.
        let limiter = RateLimiter::new(1);
        assert!(limiter.check().is_ok());
        assert_eq!(limiter.check().unwrap_err().status(), 429);
    }
}
