//! `retry_after_success_headers(false)`: a failure after 2xx headers is
//! returned, never retried (Node SDK parity). Defaults keep retrying.
//!
//! Drop and empty-body cases run on the paused clock with no timers pending
//! (see `retry_paused.rs`); the idle case needs a real timer, so it runs on the
//! real clock like `timeouts_real.rs`.
#![allow(clippy::field_reassign_with_default)]

mod common;

use std::time::Duration;

use claude_messages_stream::{
    Client, ClientBuilder, Error, MessagesRequest, RetryConfig, TimeoutKind,
};
use common::mock::{Act, MockServer, head200};
use common::ok_script;
use serde_json::json;

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})])
}

fn retry() -> RetryConfig {
    let mut c = RetryConfig::default();
    c.max_retries = 2;
    c.initial_delay = Duration::from_millis(5);
    c.jitter = 0.0;
    c
}

fn builder(server: &MockServer) -> ClientBuilder {
    Client::builder()
        .api_key("k")
        .base_url(server.url())
        .http_client(reqwest::Client::new())
        .response_headers_timeout(Duration::MAX)
        .idle_timeout(Duration::MAX)
        .retry(retry())
}

#[tokio::test(start_paused = true)]
async fn body_dropped_after_200_headers_is_returned_not_retried() {
    let server =
        MockServer::start(vec![vec![head200(), Act::Close], ok_script("text_basic")]).await;
    let err = builder(&server)
        .retry_after_success_headers(false)
        .build()
        .unwrap()
        .stream(&req())
        .await
        .unwrap_err();
    assert_eq!(server.count(), 1);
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
}

#[tokio::test(start_paused = true)]
async fn empty_200_body_is_returned_not_retried() {
    let server = MockServer::start(vec![vec![head200(), Act::End], ok_script("text_basic")]).await;
    let err = builder(&server)
        .retry_after_success_headers(false)
        .build()
        .unwrap()
        .stream(&req())
        .await
        .unwrap_err();
    assert_eq!(server.count(), 1);
    assert!(matches!(err, Error::StreamEnded), "{err:?}");
}

#[tokio::test(start_paused = true)]
async fn default_still_retries_both_cases() {
    for first in [vec![head200(), Act::Close], vec![head200(), Act::End]] {
        let server = MockServer::start(vec![first, ok_script("text_basic")]).await;
        builder(&server)
            .build()
            .unwrap()
            .stream(&req())
            .await
            .unwrap()
            .collect_final()
            .await
            .unwrap();
        assert_eq!(server.count(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn retryable_statuses_and_connect_errors_are_still_retried_when_off() {
    let server = MockServer::start(vec![
        vec![common::mock::full(
            503,
            &[],
            r#"{"type":"error","error":{"type":"x","message":"y"}}"#,
        )],
        vec![Act::Close],
        ok_script("text_basic"),
    ])
    .await;
    builder(&server)
        .retry_after_success_headers(false)
        .build()
        .unwrap()
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 3);
}

#[tokio::test]
async fn idle_before_first_byte_is_returned_not_retried() {
    let server = MockServer::start(vec![
        vec![head200(), Act::Sleep(Duration::from_secs(3600))],
        ok_script("text_basic"),
    ])
    .await;
    let err = Client::builder()
        .api_key("k")
        .base_url(server.url())
        .idle_timeout(Duration::from_millis(150))
        .retry(retry())
        .retry_after_success_headers(false)
        .build()
        .unwrap()
        .stream(&req())
        .await
        .unwrap_err();
    assert_eq!(server.count(), 1);
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
}

#[tokio::test]
async fn idle_before_first_byte_is_retried_by_default() {
    let server = MockServer::start(vec![
        vec![head200(), Act::Sleep(Duration::from_secs(3600))],
        ok_script("text_basic"),
    ])
    .await;
    Client::builder()
        .api_key("k")
        .base_url(server.url())
        .idle_timeout(Duration::from_millis(150))
        .retry(retry())
        .build()
        .unwrap()
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 2);
}
