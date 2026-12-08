//! The axum middleware and the WebSocket guard, driven with tower `oneshot`.
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, Uri};
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use conversation_relay_kit::signature::axum::{
    PublicUrl, TwilioSignatureConfig, validate_twilio_form, ws_upgrade_guard,
};
use conversation_relay_kit::signature::{
    Algorithm, Validator, expected_body_hash, expected_signature,
};
use tower::ServiceExt;

const TOKEN: &str = "12345";
const PUBLIC: &str = "https://example.ngrok.test";

fn config() -> TwilioSignatureConfig {
    TwilioSignatureConfig::new(
        Validator::new(TOKEN).with_shared_key_secret("shared"),
        PublicUrl::fixed("https", "example.ngrok.test"),
    )
}

fn app(config: TwilioSignatureConfig) -> Router {
    Router::new()
        .route(
            "/voice",
            post(|body: String| async move { format!("got:{body}") }),
        )
        .route("/get", get(|| async { "ok" }))
        .layer(from_fn_with_state(config, validate_twilio_form))
}

const BODY: &str = "CallSid=CA1&From=%2B15550100001&Digits=1+2";

fn sign(url: &str) -> String {
    let params = [
        ("CallSid", "CA1"),
        ("From", "+15550100001"),
        ("Digits", "1 2"),
    ];
    expected_signature(TOKEN, url, &params, Algorithm::HmacSha1)
}

fn form_request(uri: &str, signature: Option<&str>) -> Request<Body> {
    let mut b = Request::post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("host", "127.0.0.1:3000");
    if let Some(s) = signature {
        b = b.header("x-twilio-signature", s);
    }
    b.body(Body::from(BODY)).unwrap()
}

async fn read(resp: axum::response::Response) -> (StatusCode, String) {
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn missing_signature_is_400_text_plain() {
    let resp = app(config())
        .oneshot(form_request("/voice", None))
        .await
        .unwrap();
    assert_eq!(resp.headers()["content-type"], "text/plain; charset=utf-8");
    let (status, body) = read(resp).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("No signature header"));
}

#[tokio::test]
async fn bad_signature_is_403() {
    let (status, body) = read(
        app(config())
            .oneshot(form_request("/voice", Some("AAAAAAAAAAAAAAAAAAAAAAAAAAA=")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "Twilio Request Validation Failed.");
}

#[tokio::test]
async fn good_signature_passes_and_body_is_readable_downstream() {
    // The Host header is the internal one; the fixed public URL is what was signed.
    let sig = sign(&format!("{PUBLIC}/voice?x=1"));
    let (status, body) = read(
        app(config())
            .oneshot(form_request("/voice?x=1", Some(&sig)))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, format!("got:{BODY}"));
}

#[tokio::test]
async fn tampered_body_or_url_is_403() {
    let sig = sign(&format!("{PUBLIC}/voice"));
    let mut req = form_request("/voice", Some(&sig));
    *req.body_mut() = Body::from("CallSid=CA1&From=%2B15550100001&Digits=9");
    assert_eq!(
        app(config()).oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let wrong_path = form_request("/voice?y=2", Some(&sig));
    assert_eq!(
        app(config()).oneshot(wrong_path).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn from_request_uses_the_host_header() {
    let cfg = TwilioSignatureConfig::new(Validator::new(TOKEN), PublicUrl::FromRequest);
    let sig = sign("http://127.0.0.1:3000/voice");
    let ok = app(cfg.clone())
        .oneshot(form_request("/voice", Some(&sig)))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let wrong_sig = sign(&format!("{PUBLIC}/voice"));
    let bad = app(cfg)
        .oneshot(form_request("/voice", Some(&wrong_sig)))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn get_without_body_signs_empty_params() {
    let sig = expected_signature(
        TOKEN,
        &format!("{PUBLIC}/get?a=1"),
        &[] as &[(&str, &str)],
        Algorithm::HmacSha1,
    );
    let req = Request::get("/get?a=1")
        .header("x-twilio-signature", sig)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app(config()).oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn json_body_flow_uses_body_sha256() {
    let json = r#"{"a":1}"#;
    let url = format!(
        "{PUBLIC}/voice?bodySHA256={}",
        expected_body_hash(json.as_bytes())
    );
    let sig = expected_signature(TOKEN, &url, &[] as &[(&str, &str)], Algorithm::HmacSha1);
    let path = url.strip_prefix(PUBLIC).unwrap();
    let req = |body: &'static str| {
        Request::post(path)
            .header("content-type", "application/json")
            .header("x-twilio-signature", &sig)
            .body(Body::from(body))
            .unwrap()
    };
    let (status, body) = read(app(config()).oneshot(req(json)).await.unwrap()).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, r#"got:{"a":1}"#));
    let tampered = app(config()).oneshot(req(r#"{"a":2}"#)).await.unwrap();
    assert_eq!(tampered.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn settings_header_without_shared_key_is_500_and_with_it_validates() {
    let no_shared = TwilioSignatureConfig::new(
        Validator::new(TOKEN),
        PublicUrl::fixed("https", "example.ngrok.test"),
    );
    let mut req = form_request("/voice", Some("whatever"));
    req.headers_mut().insert(
        "x-twilio-webhooks-signature-settings",
        "algorithm=HMAC_SHA256".parse().unwrap(),
    );
    assert_eq!(
        app(no_shared).oneshot(req).await.unwrap().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );

    let params = [
        ("CallSid", "CA1"),
        ("From", "+15550100001"),
        ("Digits", "1 2"),
    ];
    let sig = expected_signature(
        "shared",
        &format!("{PUBLIC}/voice"),
        &params,
        Algorithm::HmacSha256,
    );
    let mut req = form_request("/voice", Some(&sig));
    req.headers_mut().insert(
        "x-twilio-webhooks-signature-settings",
        "algorithm=HMAC_SHA256".parse().unwrap(),
    );
    assert_eq!(
        app(config()).oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn oversized_body_is_413() {
    let cfg = config().body_limit(8);
    let sig = sign(&format!("{PUBLIC}/voice"));
    let resp = app(cfg)
        .oneshot(form_request("/voice", Some(&sig)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn ws_guard_checks_the_wss_url() {
    let cfg = config();
    let uri: Uri = "/relay?call=1".parse().unwrap();
    let sig = expected_signature(
        TOKEN,
        "wss://example.ngrok.test/relay?call=1",
        &[] as &[(&str, &str)],
        Algorithm::HmacSha1,
    );
    let mut h = HeaderMap::new();
    assert!(!ws_upgrade_guard(&cfg, &h, &uri), "no header");
    h.insert("x-twilio-signature", sig.parse().unwrap());
    assert!(ws_upgrade_guard(&cfg, &h, &uri));
    assert!(!ws_upgrade_guard(
        &cfg,
        &h,
        &"/relay?call=2".parse().unwrap()
    ));
    // The http webhook URL signature is not a valid ws signature.
    let http_sig = expected_signature(
        TOKEN,
        "https://example.ngrok.test/relay?call=1",
        &[] as &[(&str, &str)],
        Algorithm::HmacSha1,
    );
    h.insert("x-twilio-signature", http_sig.parse().unwrap());
    assert!(!ws_upgrade_guard(&cfg, &h, &uri));
    h.insert("x-twilio-signature", "AAAA".parse().unwrap());
    assert!(!ws_upgrade_guard(&cfg, &h, &uri));
}

#[test]
fn ws_guard_from_request_maps_http_to_ws() {
    let cfg = TwilioSignatureConfig::new(Validator::new(TOKEN), PublicUrl::FromRequest);
    let sig = expected_signature(
        TOKEN,
        "ws://localhost:3000/relay",
        &[] as &[(&str, &str)],
        Algorithm::HmacSha1,
    );
    let mut h = HeaderMap::new();
    h.insert("host", "localhost:3000".parse().unwrap());
    h.insert("x-twilio-signature", sig.parse().unwrap());
    assert!(ws_upgrade_guard(&cfg, &h, &"/relay".parse().unwrap()));
}
