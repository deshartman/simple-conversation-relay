//! Auth scheme: the exact header set on the wire, for both schemes.

mod common;

use claude_messages_stream::{AuthScheme, Client, MessagesRequest};
use common::mock::MockServer;
use common::ok_script;
use serde_json::json;

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})])
}

async fn wire_headers(scheme: Option<AuthScheme>) -> Vec<(String, String)> {
    let server = MockServer::start(vec![ok_script("text_basic")]).await;
    let mut b = Client::builder()
        .api_key("sk-ant-fake")
        .base_url(server.url())
        .user_agent("ua-test");
    if let Some(s) = scheme {
        b = b.auth_scheme(s);
    }
    let c = b.build().unwrap();
    c.stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    let mut h: Vec<(String, String)> = server
        .request(0)
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .filter(|(k, _)| !matches!(k.as_str(), "host" | "content-length"))
        .collect();
    h.sort();
    h
}

fn pair(k: &str, v: &str) -> (String, String) {
    (k.to_string(), v.to_string())
}

#[tokio::test]
async fn default_sends_x_api_key_only() {
    let want = vec![
        pair("accept", "application/json"),
        pair("anthropic-version", "2026-10-21"),
        pair("content-type", "application/json"),
        pair("user-agent", "ua-test"),
        pair("x-api-key", "sk-ant-fake"),
    ];
    assert_eq!(wire_headers(None).await, want);
    assert_eq!(wire_headers(Some(AuthScheme::XApiKey)).await, want);
}

#[tokio::test]
async fn bearer_sends_authorization_only() {
    assert_eq!(
        wire_headers(Some(AuthScheme::Bearer)).await,
        vec![
            pair("accept", "application/json"),
            pair("anthropic-version", "2026-10-21"),
            pair("authorization", "Bearer sk-ant-fake"),
            pair("content-type", "application/json"),
            pair("user-agent", "ua-test"),
        ]
    );
}

#[test]
fn both_schemes_mark_the_secret_sensitive() {
    for (scheme, name) in [
        (AuthScheme::XApiKey, "x-api-key"),
        (AuthScheme::Bearer, "authorization"),
    ] {
        let c = Client::builder()
            .api_key("sk-ant-fake")
            .auth_scheme(scheme)
            .build()
            .unwrap();
        let h = c.build_headers(&req());
        assert!(h[name].is_sensitive(), "{name}");
        assert_eq!(h.len(), 5);
        assert!(!format!("{h:?}").contains("sk-ant-fake"));
    }
}
