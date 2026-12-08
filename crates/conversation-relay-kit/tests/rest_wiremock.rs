//! The REST client against a local mock server (wiremock).
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use conversation_relay_kit::rest::{
    Client, ClientConfig, CreateCall, CreateMessage, Credentials, Endpoint, Error, Form,
    HttpMethod, Method,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SID: &str = "AC00000000000000000000000000000000";

fn fixture(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/form")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

/// Standard base64, enough for the test (no dev-dependency needed).
fn base64(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in s.as_bytes().chunks(3) {
        let n = chunk.iter().fold(0u32, |a, b| a << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn creds() -> Credentials {
    Credentials::auth_token(SID, "test_auth_token")
}

fn client(server: &MockServer) -> Client {
    Client::new(ClientConfig::new(creds()).base_url(server.uri())).unwrap()
}

fn created_call() -> ResponseTemplate {
    ResponseTemplate::new(201)
        .insert_header("Twilio-Request-Id", "RQ123")
        .set_body_json(json!({"sid": "CA11111111111111111111111111111111", "status": "queued", "to": "+15550100001"}))
}

async fn only_request(server: &MockServer) -> wiremock::Request {
    let mut reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "expected exactly one request");
    reqs.remove(0)
}

#[tokio::test]
async fn recorded_requests_match_node_on_the_wire() {
    let doc = fixture("requests.json");
    let default_creds = &doc["credentials"];
    let reqs = doc["requests"].as_array().unwrap();
    assert!(reqs.len() >= 13);
    for r in reqs {
        let name = r["name"].as_str().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(created_call())
            .mount(&server)
            .await;
        // The recorded api-key password is a scrubbed placeholder, so that one case checks the
        // header against the value computed here instead.
        let (creds, expected_auth) = match r.get("credentials") {
            Some(c) => (
                Credentials::api_key(
                    c["account_sid"].as_str().unwrap(),
                    c["username"].as_str().unwrap(),
                    "key_secret",
                ),
                Some(
                    "Basic U0swMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDprZXlfc2VjcmV0".to_owned(),
                ),
            ),
            None => (
                Credentials::auth_token(
                    default_creds["account_sid"].as_str().unwrap(),
                    default_creds["auth_token"].as_str().unwrap(),
                ),
                None,
            ),
        };
        let client = Client::new(ClientConfig::new(creds).base_url(server.uri())).unwrap();
        let p = &r["params"];
        let s = |k: &str| p[k].as_str().map(str::to_owned);
        match r["resource"].as_str().unwrap() {
            "calls.create" => {
                let mut c = CreateCall::new(s("to").unwrap(), s("from").unwrap());
                if let Some(v) = s("twiml") {
                    c = c.twiml(v);
                }
                if let Some(v) = s("url") {
                    c = c.url(v);
                }
                if let Some(v) = p["record"].as_bool() {
                    c = c.record(v);
                }
                if let Some(v) = s("statusCallback") {
                    c = c.status_callback(v);
                }
                if p["statusCallbackMethod"].is_string() {
                    c = c.status_callback_method(HttpMethod::Post);
                }
                if let Some(v) = p["statusCallbackEvent"].as_array() {
                    c = c.status_callback_event(v.iter().map(|e| e.as_str().unwrap()));
                }
                client.calls().create(c).await.unwrap();
            }
            _ => {
                client
                    .messages()
                    .create(CreateMessage::new(
                        s("to").unwrap(),
                        s("from").unwrap(),
                        s("body").unwrap(),
                    ))
                    .await
                    .unwrap();
            }
        }
        let got = only_request(&server).await;
        let want = &r["request"];
        let want_url = want["url"].as_str().unwrap();
        let want_path = want_url.strip_prefix("https://api.twilio.com").unwrap();
        assert_eq!(got.url.path(), want_path, "{name}");
        assert_eq!(got.method.as_str(), "POST", "{name}");
        assert_eq!(
            String::from_utf8(got.body.clone()).unwrap(),
            want["data"].as_str().unwrap(),
            "{name} body"
        );
        for h in ["Authorization", "Accept", "Content-Type", "Accept-Charset"] {
            let want_value = match (&expected_auth, h) {
                (Some(auth), "Authorization") => auth.clone(),
                _ => want["headers"][h].as_str().unwrap().to_owned(),
            };
            assert_eq!(
                got.headers
                    .get(h.to_lowercase().as_str())
                    .unwrap()
                    .to_str()
                    .unwrap(),
                want_value,
                "{name} header {h}"
            );
        }
    }
}

#[tokio::test]
async fn success_is_decoded_with_raw_status_and_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/2010-04-01/Accounts/{SID}/Calls.json")))
        .respond_with(created_call())
        .mount(&server)
        .await;
    let resp = client(&server)
        .calls()
        .create(CreateCall::new("+15550100001", "+15550100002").twiml("<Response/>"))
        .await
        .unwrap();
    assert_eq!(resp.data.sid, "CA11111111111111111111111111111111");
    assert_eq!(resp.data.status.as_deref(), Some("queued"));
    assert_eq!(resp.status, 201);
    assert_eq!(resp.raw["to"], "+15550100001");
    assert_eq!(resp.headers.get("twilio-request-id").unwrap(), "RQ123");
}

#[tokio::test]
async fn messages_create_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/2010-04-01/Accounts/{SID}/Messages.json")))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"sid": "SM1", "status": "queued", "extra": [1]})),
        )
        .mount(&server)
        .await;
    let resp = client(&server)
        .messages()
        .create(CreateMessage::new("+1", "+2", "hi"))
        .await
        .unwrap();
    assert_eq!(resp.data.sid, "SM1");
    assert_eq!(resp.raw["extra"], json!([1]));
}

#[tokio::test]
async fn api_key_auth_uses_key_as_user_and_account_in_path() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(created_call())
        .mount(&server)
        .await;
    let c = Client::new(
        ClientConfig::new(Credentials::api_key(SID, "SK0000", "key_secret")).base_url(server.uri()),
    )
    .unwrap();
    c.calls()
        .create(CreateCall::new("+1", "+2").url("https://h/v"))
        .await
        .unwrap();
    let got = only_request(&server).await;
    assert_eq!(
        got.url.path(),
        format!("/2010-04-01/Accounts/{SID}/Calls.json")
    );
    assert_eq!(
        got.headers.get("authorization").unwrap(),
        format!("Basic {}", base64("SK0000:key_secret")).as_str()
    );
}

#[tokio::test]
async fn api_error_json_is_parsed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "code": 21211,
            "message": "The 'To' number +1 is not a valid phone number.",
            "more_info": "https://www.twilio.com/docs/errors/21211",
            "status": 400,
            "details": {"k": "v"}
        })))
        .mount(&server)
        .await;
    let err = client(&server)
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    let Error::Api(api) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(api.http_status, 400);
    assert_eq!(api.code, Some(21211));
    assert_eq!(
        api.message,
        "The 'To' number +1 is not a valid phone number."
    );
    assert_eq!(
        api.more_info.as_deref(),
        Some("https://www.twilio.com/docs/errors/21211")
    );
    assert_eq!(api.details, Some(json!({"k": "v"})));
    assert!(!err.is_rate_limited() && !err.is_retryable());
    let shown = err.to_string();
    assert!(shown.contains("21211") && shown.contains("HTTP 400"));
    assert!(!shown.contains("test_auth_token") && !shown.contains(SID));
}

#[tokio::test]
async fn non_json_error_body_uses_node_fallback_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("<html>upstream down</html>"))
        .mount(&server)
        .await;
    let err = client(&server)
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    let api = err.as_api().unwrap();
    assert_eq!(api.http_status, 500);
    assert_eq!(api.message, "[HTTP 500] Failed to execute request");
    assert_eq!(api.code, None);
    assert_eq!(api.body, "<html>upstream down</html>");
    assert_eq!(only_request(&server).await.method.as_str(), "POST");
}

#[tokio::test]
async fn rate_limit_is_one_request_by_default() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(429)
                .set_body_json(json!({"code": 20429, "message": "Too Many Requests"})),
        )
        .mount(&server)
        .await;
    let err = client(&server)
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    assert!(err.is_rate_limited() && err.is_retryable());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn redirect_is_an_error_and_is_not_followed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/elsewhere"))
        .mount(&server)
        .await;
    let err = client(&server)
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    assert_eq!(err.as_api().unwrap().http_status, 302);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn timeout_is_reported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(created_call().set_delay(Duration::from_millis(600)))
        .mount(&server)
        .await;
    let c = Client::new(
        ClientConfig::new(creds())
            .base_url(server.uri())
            .timeout(Duration::from_millis(100)),
    )
    .unwrap();
    let err = c
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Timeout), "{err:?}");
}

#[tokio::test]
async fn success_with_a_non_json_body_is_a_decode_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_string("not json"))
        .mount(&server)
        .await;
    let err = client(&server)
        .calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap_err();
    let Error::Decode { body_prefix, .. } = err else {
        panic!("{err:?}")
    };
    assert_eq!(body_prefix, "not json");
}

#[tokio::test]
async fn injected_http_client_is_used() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("x-injected", "yes"))
        .respond_with(created_call())
        .expect(1)
        .mount(&server)
        .await;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-injected", "yes".parse().unwrap());
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();
    let c = Client::new(
        ClientConfig::new(creds())
            .base_url(server.uri())
            .http_client(http),
    )
    .unwrap();
    c.calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap();
}

#[tokio::test]
async fn user_agent_names_the_crate_and_takes_a_suffix() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(created_call())
        .mount(&server)
        .await;
    let c = Client::new(
        ClientConfig::new(creds())
            .base_url(server.uri())
            .user_agent_suffix("my-server/1.2"),
    )
    .unwrap();
    c.calls()
        .create(CreateCall::new("+1", "+2").url("u"))
        .await
        .unwrap();
    let got = only_request(&server).await;
    let ua = got.headers.get("user-agent").unwrap().to_str().unwrap();
    assert!(ua.starts_with("conversation-relay-kit/"), "{ua}");
    assert!(ua.ends_with(" my-server/1.2"), "{ua}");
}

#[tokio::test]
async fn base_url_path_prefix_and_custom_endpoint() {
    #[derive(Deserialize)]
    struct Out {
        ok: bool,
    }
    struct Ping;
    impl Endpoint for Ping {
        type Output = Out;
        fn method(&self) -> Method {
            Method::POST
        }
        fn path(&self, account_sid: &str) -> String {
            format!("/v1/{account_sid}/ping")
        }
        fn form(&self) -> Form {
            Form::new().with("A", 1u8)
        }
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/proxy/v1/{SID}/ping")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&server)
        .await;
    let c = Client::new(ClientConfig::new(creds()).base_url(format!("{}/proxy", server.uri())))
        .unwrap();
    assert!(c.execute(&Ping).await.unwrap().data.ok);
    let raw = c
        .request_raw(Method::POST, &format!("/v1/{SID}/ping"), &Form::new())
        .await
        .unwrap();
    assert_eq!(raw.raw, json!({"ok": true}));
    assert!(matches!(
        c.request_raw(Method::POST, "no-slash", &Form::new()).await,
        Err(Error::Config(_))
    ));
}

#[test]
fn credentials_debug_is_redacted() {
    let shown = format!("{:?}", creds());
    assert!(!shown.contains("test_auth_token"), "{shown}");
}
