//! Phase 3: base URL variants, headers, end-to-end streaming against the mock.

mod support;

use futures_util::StreamExt;
use responses_stream::{Client, Error, EventKind, Request, RetryConfig};
use support::*;

fn client(base: &str) -> responses_stream::ClientBuilder {
    Client::builder().base_url(base).api_key("sk-fake-key")
}

fn req() -> Request {
    Request::new("gpt-fake").input(vec![
        serde_json::json!({"role": "user", "content": [{"type": "input_text", "text": "hi"}]}),
    ])
}

#[test]
fn url_table_never_inserts_v1() {
    let table = [
        (
            "https://api.openai.com/v1",
            "https://api.openai.com/v1/responses",
        ),
        ("http://localhost:4000", "http://localhost:4000/responses"),
        ("http://localhost:4000/", "http://localhost:4000/responses"),
        ("http://x/v1/", "http://x/v1/responses"),
        ("http://x/v1//", "http://x/v1/responses"),
        ("https://gw/openai/v1", "https://gw/openai/v1/responses"),
        ("https://gw/openai/v1/", "https://gw/openai/v1/responses"),
        (
            "https://litellm.example.com",
            "https://litellm.example.com/responses",
        ),
    ];
    for (base, want) in table {
        let c = client(base).build().unwrap();
        assert_eq!(c.url().as_str(), want, "base {base}");
    }
}

#[test]
fn default_base_url_is_openai_v1() {
    let c = Client::builder().build().unwrap();
    assert_eq!(c.url().as_str(), "https://api.openai.com/v1/responses");
}

#[test]
fn invalid_base_urls_are_config_errors() {
    for base in [
        "",
        "not a url",
        "ftp://example.com/v1",
        "file:///tmp/x",
        "http://x/v1?key=1",
        "http://x/v1#frag",
        "mailto:a@b.c",
    ] {
        let err = client(base).build().unwrap_err();
        assert!(matches!(err, Error::Config(_)), "base {base}: {err:?}");
    }
}

#[test]
fn invalid_header_values_are_config_errors_and_never_echo_the_key() {
    let err = Client::builder()
        .api_key("sk-fake\nkey")
        .build()
        .unwrap_err();
    assert!(matches!(err, Error::Config(_)));
    assert!(!err.to_string().contains("sk-fake"));
    let err = Client::builder()
        .default_header("bad header", "x")
        .build()
        .unwrap_err();
    assert!(matches!(err, Error::Config(_)));
}

#[test]
fn api_key_is_redacted_in_debug_output() {
    let c = client("http://x/v1")
        .api_key("sk-fake-secret")
        .build()
        .unwrap();
    assert!(!format!("{c:?}").contains("sk-fake-secret"));
    let h = c.build_headers().unwrap();
    assert!(!format!("{h:?}").contains("sk-fake-secret"));
    assert_eq!(
        h["authorization"].to_str().unwrap(),
        "Bearer sk-fake-secret"
    );
}

#[test]
fn defaults_match_the_plan() {
    let c = Client::builder().build().unwrap();
    let cfg = c.config();
    assert_eq!(cfg.connect_timeout.as_secs(), 10);
    assert_eq!(cfg.response_headers_timeout.as_secs(), 30);
    assert_eq!(cfg.idle_timeout.unwrap().as_secs(), 60);
    assert_eq!(cfg.retry, RetryConfig::default());
    assert_eq!(cfg.retry.max_retries, 2);
}

#[test]
fn server_parity_settings_are_expressible() {
    use std::time::Duration;
    let c = Client::builder()
        .response_headers_timeout(Duration::from_secs(600))
        .no_idle_timeout()
        .retry(
            RetryConfig::default()
                .max_retries(2)
                .max_server_delay(Duration::from_secs(60)),
        )
        .build()
        .unwrap();
    let cfg = c.config();
    assert_eq!(cfg.response_headers_timeout, Duration::from_secs(600));
    assert_eq!(cfg.idle_timeout, None);
    assert_eq!(cfg.retry.max_retries, 2);
    assert_eq!(cfg.retry.max_server_delay, Duration::from_secs(60));
}

async fn path_for(base_suffix: &str) -> String {
    let mock = always(ok_script).await;
    let c = client(&format!("{}{base_suffix}", mock.base()))
        .build()
        .unwrap();
    let _ = c.stream(req()).await.unwrap();
    let r = mock.request(0);
    assert_eq!(r.method, "POST");
    r.path
}

#[tokio::test]
async fn mock_sees_the_expected_path_for_each_base_variant() {
    assert_eq!(path_for("/v1").await, "/v1/responses");
    assert_eq!(path_for("/v1/").await, "/v1/responses");
    assert_eq!(path_for("").await, "/responses");
    assert_eq!(path_for("/").await, "/responses");
    assert_eq!(path_for("/gw/openai/v1").await, "/gw/openai/v1/responses");
}

#[tokio::test]
async fn default_headers_and_no_stainless() {
    let mock = always(ok_script).await;
    let c = client(&format!("{}/v1", mock.base())).build().unwrap();
    let _ = c.stream(req()).await.unwrap();
    let r = mock.request(0);
    assert_eq!(r.header("authorization"), Some("Bearer sk-fake-key"));
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("accept"), Some("text/event-stream"));
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    assert!(
        r.header("user-agent")
            .unwrap()
            .starts_with("responses-stream/")
    );
    assert!(r.header("openai-organization").is_none());
    assert!(r.header("openai-project").is_none());
    assert!(r.header("accept-encoding").is_none(), "{:?}", r.headers);
    for (k, _) in &r.headers {
        assert!(!k.starts_with("x-stainless"), "telemetry header {k}");
    }
    let known = [
        "authorization",
        "content-type",
        "accept",
        "cache-control",
        "user-agent",
        "host",
        "content-length",
    ];
    for (k, _) in &r.headers {
        assert!(known.contains(&k.as_str()), "unexpected header {k}");
    }
}

#[tokio::test]
async fn cache_control_can_be_omitted_and_nothing_else_changes() {
    let mock = always(ok_script).await;
    let c = client(&mock.base())
        .send_cache_control(false)
        .build()
        .unwrap();
    let _ = c.stream(req()).await.unwrap();
    let r = mock.request(0);
    assert!(r.header("cache-control").is_none(), "{:?}", r.headers);
    let mut names: Vec<_> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "accept",
            "authorization",
            "content-length",
            "content-type",
            "host",
            "user-agent"
        ]
    );
    let h = client(&mock.base())
        .send_cache_control(false)
        .build()
        .unwrap()
        .build_headers()
        .unwrap();
    assert!(!h.contains_key("cache-control"));
    let h = client(&mock.base())
        .build()
        .unwrap()
        .build_headers()
        .unwrap();
    assert_eq!(h["cache-control"], "no-cache");
}

#[tokio::test]
async fn organization_project_suffix_and_overrides() {
    let mock = always(ok_script).await;
    let c = client(&mock.base())
        .organization("org-fake")
        .project("proj-fake")
        .user_agent("voice-server/9")
        .default_header("x-custom", "1")
        .default_header("User-Agent", "override/1")
        .build()
        .unwrap();
    let _ = c.stream(req()).await.unwrap();
    let r = mock.request(0);
    assert_eq!(r.header("openai-organization"), Some("org-fake"));
    assert_eq!(r.header("openai-project"), Some("proj-fake"));
    assert_eq!(r.header("x-custom"), Some("1"));
    assert_eq!(r.header("user-agent"), Some("override/1"));

    let mock = always(ok_script).await;
    let c = client(&mock.base())
        .user_agent("voice-server/9")
        .build()
        .unwrap();
    let _ = c.stream(req()).await.unwrap();
    let ua = mock.request(0).header("user-agent").unwrap().to_owned();
    assert!(ua.starts_with("responses-stream/") && ua.ends_with(" voice-server/9"));
}

#[tokio::test]
async fn extra_header_can_replace_authorization_and_no_key_sends_none() {
    let mock = always(ok_script).await;
    let c = Client::builder()
        .base_url(mock.base())
        .default_header("authorization", "Token proxy-fake")
        .build()
        .unwrap();
    let _ = c.stream(req()).await.unwrap();
    assert_eq!(
        mock.request(0).header("authorization"),
        Some("Token proxy-fake")
    );

    let mock = always(ok_script).await;
    let c = Client::builder().base_url(mock.base()).build().unwrap();
    let _ = c.stream(req()).await.unwrap();
    assert!(mock.request(0).header("authorization").is_none());
}

#[tokio::test]
async fn body_on_the_wire_is_build_body() {
    let mock = always(ok_script).await;
    let c = client(&mock.base()).build().unwrap();
    let r = req();
    let want = r.build_body().unwrap();
    let _ = c.stream(r).await.unwrap();
    assert_eq!(mock.request(0).body, want.to_vec());
}

#[tokio::test]
async fn streams_events_end_to_end_and_ends_cleanly() {
    let mock = always(ok_script).await;
    let c = client(&mock.base()).build().unwrap();
    let (meta, stream) = c.stream_with_meta(req()).await.unwrap();
    assert_eq!(meta.status, 200);
    assert_eq!(meta.retries, 0);
    assert_eq!(meta.headers["content-type"], "text/event-stream");
    let items: Vec<_> = stream.collect().await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(matches!(
        items[0].as_ref().unwrap().kind(),
        EventKind::OutputTextDelta { delta, .. } if delta == "hi"
    ));
    assert!(matches!(
        items[1].as_ref().unwrap().kind(),
        EventKind::Completed { .. }
    ));
}

#[tokio::test]
async fn live_stream_applies_terminal_rules_like_replay() {
    let failed = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
    let sse = format!("{}{failed}{}", delta_frame("a"), delta_frame("never"));
    let mock = always({
        let sse = sse.clone();
        move || vec![sse_head(), write(&sse)]
    })
    .await;
    let c = client(&mock.base()).build().unwrap();
    let live: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    let replayed = responses_stream::replay::decode_sse_bytes(sse.as_bytes());
    assert_eq!(live.len(), replayed.len());
    assert_eq!(live.len(), 3);
    assert!(matches!(live[2], Err(Error::Api { .. })));
    for (l, r) in live.iter().zip(&replayed) {
        assert_eq!(format!("{l:?}"), format!("{r:?}"));
    }
}

#[tokio::test]
async fn http_error_carries_status_body_and_request_id() {
    let mock = always(|| {
        error_response(
            400,
            &[("x-request-id", "req_fake")],
            "{\"error\":{\"message\":\"bad model\",\"type\":\"invalid_request_error\",\"param\":\"model\",\"code\":null}}",
        )
    })
    .await;
    let c = client(&mock.base()).build().unwrap();
    let err = c.stream(req()).await.unwrap_err();
    let Error::Http {
        status,
        body,
        request_id,
        retryable,
        ..
    } = &err
    else {
        panic!("{err:?}");
    };
    assert_eq!(*status, 400);
    assert_eq!(request_id.as_deref(), Some("req_fake"));
    assert!(!retryable);
    let body = body.as_ref().unwrap();
    assert_eq!(body.message.as_deref(), Some("bad model"));
    assert_eq!(body.param.as_deref(), Some("model"));
    assert_eq!(err.status(), Some(400));
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn non_json_error_body_is_kept_raw() {
    let mock = always(|| error_response(502, &[("x-should-retry", "false")], "bad gateway")).await;
    let c = client(&mock.base()).build().unwrap();
    let Error::Http { body, raw_body, .. } = c.stream(req()).await.unwrap_err() else {
        panic!()
    };
    assert!(body.is_none());
    assert_eq!(raw_body, "bad gateway");
}

#[tokio::test]
async fn config_errors_surface_before_any_request() {
    let mock = always(ok_script).await;
    let c = client(&mock.base()).build().unwrap();
    let bad = req().extra("model", serde_json::json!("x"));
    assert!(matches!(c.stream(bad).await, Err(Error::Config(_))));
    assert_eq!(mock.count(), 0);
}
