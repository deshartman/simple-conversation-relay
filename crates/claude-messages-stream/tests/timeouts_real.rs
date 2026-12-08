//! Section 7.4/7.5: header and idle timeouts, no whole-body timeout, and
//! retry-sleep cancellation, on the real clock.
//!
//! Paused time cannot be used here: a timeout timer is pending while socket
//! IO is in flight, and tokio's auto-advance would fire it early (see the note
//! in `retry_paused.rs`). Instead every wait is event driven or has a margin of
//! at least 10x: the server never answers (it parks until the client leaves),
//! timeouts are 100 to 300 ms, and assertions are lower bounds plus outcome and
//! request-count checks.
#![allow(clippy::field_reassign_with_default)]

mod common;

use std::time::{Duration, Instant};

use claude_messages_stream::{Client, Error, MessagesRequest, RetryConfig, TimeoutKind};
use common::mock::{Act, MockServer, chunk, full, head200};
use common::{fixture, ok_script};
use futures_util::StreamExt;
use serde_json::json;

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})])
}

fn fast_retry(max_retries: u32) -> RetryConfig {
    let mut c = RetryConfig::default();
    c.max_retries = max_retries;
    c.initial_delay = Duration::from_millis(20);
    c.jitter = 0.0;
    c
}

fn builder(server: &MockServer) -> claude_messages_stream::ClientBuilder {
    Client::builder().api_key("k").base_url(server.url())
}

const FOREVER: Duration = Duration::from_secs(3600);

fn first_frame() -> Vec<u8> {
    let all = fixture("text_basic.sse");
    let end = all.windows(2).position(|w| w == b"\n\n").unwrap() + 2;
    all[..end].to_vec()
}

#[tokio::test]
async fn slow_headers_time_out_are_retried_then_fail() {
    let server = MockServer::start(vec![vec![Act::Sleep(FOREVER), head200()]]).await;
    let c = builder(&server)
        .response_headers_timeout(Duration::from_millis(150))
        .retry(fast_retry(1))
        .build()
        .unwrap();
    let start = Instant::now();
    let err = c.stream(&req()).await.unwrap_err();
    assert!(
        matches!(err, Error::Timeout(TimeoutKind::Headers)),
        "{err:?}"
    );
    assert!(err.is_retryable());
    assert_eq!(server.count(), 2, "retried once");
    assert!(start.elapsed() >= Duration::from_millis(150 + 20 + 150));
}

#[tokio::test]
async fn slow_headers_then_fast_retry_succeeds() {
    let server = MockServer::start(vec![
        vec![Act::Sleep(FOREVER), head200()],
        ok_script("text_basic"),
    ])
    .await;
    let c = builder(&server)
        .response_headers_timeout(Duration::from_millis(300))
        .retry(fast_retry(1))
        .build()
        .unwrap();
    c.stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn long_stream_is_not_cut_by_the_headers_timeout() {
    // 8+ frames, 300 ms apart (2.4 s or more): about 5x the 500 ms headers timeout.
    let text = String::from_utf8(fixture("text_basic.sse")).unwrap();
    let mut script = vec![head200()];
    let mut frames = 0;
    for frame in text.split_inclusive("\n\n") {
        script.push(chunk(frame));
        script.push(Act::Sleep(Duration::from_millis(300)));
        frames += 1;
    }
    script.push(Act::End);
    assert!(frames >= 8, "{frames}");
    let server = MockServer::start(vec![script]).await;
    let c = builder(&server)
        .response_headers_timeout(Duration::from_millis(500))
        .idle_timeout(Duration::from_secs(5))
        .max_retries(0)
        .build()
        .unwrap();
    let start = Instant::now();
    let msg = c
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(3 * 500),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(msg.content[0]["text"], "Hello, world! café € 😀");
}

#[tokio::test]
async fn idle_gap_after_first_byte_times_out_and_is_not_retried() {
    let script = vec![head200(), chunk(first_frame()), Act::Sleep(FOREVER)];
    let server = MockServer::start(vec![script, ok_script("text_basic")]).await;
    let c = builder(&server)
        .idle_timeout(Duration::from_millis(150))
        .max_retries(3)
        .build()
        .unwrap();
    let mut stream = c.stream(&req()).await.unwrap();
    let start = Instant::now();
    let mut last = None;
    while let Some(item) = stream.next().await {
        last = Some(item);
    }
    assert!(
        matches!(last, Some(Err(Error::Timeout(TimeoutKind::Idle)))),
        "{last:?}"
    );
    assert!(start.elapsed() >= Duration::from_millis(150));
    assert!(matches!(
        stream.final_message(),
        Err(Error::Timeout(TimeoutKind::Idle))
    ));
    assert!(stream.snapshot().is_some());
    assert_eq!(server.count(), 1, "never retried after the first byte");
}

#[tokio::test]
async fn idle_before_first_body_byte_is_retried() {
    let server = MockServer::start(vec![vec![head200(), Act::Sleep(FOREVER)]]).await;
    let c = builder(&server)
        .idle_timeout(Duration::from_millis(150))
        .retry(fast_retry(1))
        .build()
        .unwrap();
    let err = c.stream(&req()).await.unwrap_err();
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn idle_timeout_can_be_switched_off() {
    let rest = fixture("text_basic.sse")[first_frame().len()..].to_vec();
    let script = vec![
        head200(),
        chunk(first_frame()),
        Act::Sleep(Duration::from_millis(400)),
        chunk(rest),
        Act::End,
    ];
    let server = MockServer::start(vec![script]).await;
    // Same 400 ms gap: a 100 ms idle timeout fires, Duration::MAX does not.
    let strict = builder(&server)
        .idle_timeout(Duration::from_millis(100))
        .max_retries(0)
        .build()
        .unwrap();
    let res = strict.stream(&req()).await.unwrap().collect_final().await;
    assert!(
        matches!(res, Err(Error::Timeout(TimeoutKind::Idle))),
        "{res:?}"
    );
    let off = builder(&server)
        .idle_timeout(Duration::MAX)
        .max_retries(0)
        .build()
        .unwrap();
    let msg = off
        .stream(&req())
        .await
        .unwrap()
        .collect_final()
        .await
        .unwrap();
    assert_eq!(msg.content[0]["text"], "Hello, world! café € 😀");
}

#[tokio::test]
async fn failure_after_first_byte_is_never_retried() {
    let script = vec![head200(), chunk(first_frame()), Act::Close];
    let server = MockServer::start(vec![script, ok_script("text_basic")]).await;
    let c = builder(&server).max_retries(3).build().unwrap();
    let res = c.stream(&req()).await.unwrap().collect_final().await;
    assert!(res.is_err(), "{res:?}");
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn dropping_the_stream_future_during_the_retry_sleep_stops_attempts() {
    let body = r#"{"type":"error","error":{"type":"x","message":"y"}}"#;
    let server = MockServer::start(vec![
        vec![full(503, &[("retry-after-ms", "800")], body)],
        ok_script("text_basic"),
    ])
    .await;
    let c = builder(&server).max_retries(3).build().unwrap();
    let task = tokio::spawn(async move { c.stream(&req()).await.map(|_| ()) });
    // Wait until the first attempt reached the server, then let the 503 arrive
    // so the client is sleeping (800 ms) before attempt 2.
    while server.count() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(server.count(), 1, "no extra request after the drop");
}
