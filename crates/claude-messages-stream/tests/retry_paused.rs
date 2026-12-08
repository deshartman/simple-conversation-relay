//! Section 7.4: retry delays and classification, on tokio's paused clock.
//!
//! Why no timeouts here: with paused time the runtime auto-advances to the
//! nearest timer whenever it looks idle, and loopback socket IO regularly
//! lags that check (measured: random multi-second jumps). So every client
//! below runs with NO pending timers (own `reqwest::Client`, headers and idle
//! timeouts off); the only timers are the retry sleeps under test, which makes
//! the elapsed virtual time exact. Timeout-vs-IO tests live in
//! `timeouts_real.rs`.
#![allow(clippy::field_reassign_with_default)]

mod common;

use std::time::Duration;

use claude_messages_stream::{Client, Error, MessagesRequest, RetryConfig};
use common::mock::{Act, MockServer, full, head200, refused_port};
use common::ok_script;
use serde_json::json;
use tokio::time::Instant;

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})])
}

fn client(url: String, cfg: RetryConfig) -> Client {
    Client::builder()
        .api_key("k")
        .base_url(url)
        .http_client(reqwest::Client::new())
        .response_headers_timeout(Duration::MAX)
        .idle_timeout(Duration::MAX)
        .retry(cfg)
        .build()
        .unwrap()
}

fn no_jitter(max_retries: u32) -> RetryConfig {
    let mut c = RetryConfig::default();
    c.max_retries = max_retries;
    c.jitter = 0.0;
    c
}

fn gap(server: &MockServer, a: usize, b: usize) -> Duration {
    server.request(b).at - server.request(a).at
}

fn status(code: u16, headers: &[(&str, &str)]) -> Vec<Act> {
    vec![full(
        code,
        headers,
        r#"{"type":"error","error":{"type":"x","message":"y"}}"#,
    )]
}

#[tokio::test(start_paused = true)]
async fn retries_503_then_succeeds_with_default_backoff() {
    let server = MockServer::start(vec![status(503, &[]), ok_script("text_basic")]).await;
    let mut cfg = RetryConfig::default();
    cfg.max_retries = 2;
    let c = client(server.url(), cfg);
    c.stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 2);
    let g = gap(&server, 0, 1).as_secs_f64();
    assert!((0.375..=0.5001).contains(&g), "{g}");
}

#[tokio::test(start_paused = true)]
async fn backoff_grows_between_attempts() {
    let server = MockServer::start(vec![
        status(500, &[]),
        status(500, &[]),
        ok_script("text_basic"),
    ])
    .await;
    client(server.url(), no_jitter(2))
        .stream(&req())
        .await
        .unwrap();
    assert_eq!(server.count(), 3);
    assert_eq!(gap(&server, 0, 1), Duration::from_millis(500));
    assert_eq!(gap(&server, 1, 2), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn retry_after_ms_and_retry_after_are_honoured() {
    let server = MockServer::start(vec![
        status(429, &[("retry-after-ms", "50")]),
        ok_script("text_basic"),
    ])
    .await;
    client(server.url(), no_jitter(1))
        .stream(&req())
        .await
        .unwrap();
    assert_eq!(gap(&server, 0, 1), Duration::from_millis(50));

    let server = MockServer::start(vec![
        status(429, &[("retry-after", "1")]),
        ok_script("text_basic"),
    ])
    .await;
    client(server.url(), no_jitter(1))
        .stream(&req())
        .await
        .unwrap();
    assert_eq!(gap(&server, 0, 1), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn retry_after_above_max_server_delay_is_ignored() {
    let server = MockServer::start(vec![
        status(429, &[("retry-after", "100")]),
        ok_script("text_basic"),
    ])
    .await;
    let mut cfg = no_jitter(1);
    cfg.max_server_delay = Duration::from_secs(2);
    client(server.url(), cfg).stream(&req()).await.unwrap();
    assert_eq!(gap(&server, 0, 1), Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn retry_after_ignored_when_honouring_is_off() {
    let server = MockServer::start(vec![
        status(429, &[("retry-after", "1")]),
        ok_script("text_basic"),
    ])
    .await;
    let mut cfg = no_jitter(1);
    cfg.honor_retry_after = false;
    client(server.url(), cfg).stream(&req()).await.unwrap();
    assert_eq!(gap(&server, 0, 1), Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn status_classification_on_the_wire() {
    for (code, hdrs, retried) in [
        (500, vec![("x-should-retry", "false")], false),
        (400, vec![("x-should-retry", "true")], true),
        (529, vec![], true),
        (408, vec![], true),
        (409, vec![], true),
        (429, vec![], true),
        (400, vec![], false),
        (401, vec![], false),
        (404, vec![], false),
    ] {
        let server = MockServer::start(vec![status(code, &hdrs), ok_script("text_basic")]).await;
        let r = client(server.url(), no_jitter(1)).stream(&req()).await;
        assert_eq!(
            server.count(),
            if retried { 2 } else { 1 },
            "{code} {hdrs:?}"
        );
        assert_eq!(r.is_ok(), retried, "{code} {hdrs:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn exhausted_retries_return_the_last_http_error() {
    let server = MockServer::start(vec![status(503, &[("request-id", "req_last")])]).await;
    let err = client(server.url(), no_jitter(2))
        .stream(&req())
        .await
        .unwrap_err();
    assert_eq!(server.count(), 3);
    assert!(
        matches!(&err, Error::Http { status: 503, request_id: Some(id), .. } if id == "req_last"),
        "{err:?}"
    );
    assert!(err.is_retryable());
}

#[tokio::test(start_paused = true)]
async fn max_retries_zero_disables_retrying() {
    let server = MockServer::start(vec![status(503, &[]), ok_script("text_basic")]).await;
    assert!(
        client(server.url(), RetryConfig::disabled())
            .stream(&req())
            .await
            .is_err()
    );
    assert_eq!(server.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn connection_closed_before_response_is_retried() {
    let server = MockServer::start(vec![vec![Act::Close], ok_script("text_basic")]).await;
    client(server.url(), no_jitter(1))
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 2);
}

#[tokio::test(start_paused = true)]
async fn empty_200_body_is_retried_like_the_sdk_resend_path() {
    let server = MockServer::start(vec![vec![head200(), Act::End], ok_script("text_basic")]).await;
    client(server.url(), no_jitter(1))
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 2);
}

#[tokio::test(start_paused = true)]
async fn connection_refused_is_retried_then_reported() {
    let port = refused_port().await;
    let url = format!("http://127.0.0.1:{port}");
    let start = Instant::now();
    let err = client(url.clone(), no_jitter(1))
        .stream(&req())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Transport {
                retryable: true,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(500),
        "one backoff between two attempts"
    );

    let mut cfg = no_jitter(3);
    cfg.retry_on_connect_error = false;
    let start = Instant::now();
    let err = client(url, cfg).stream(&req()).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::Transport {
                retryable: false,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
}
