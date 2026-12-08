#![allow(dead_code)]
//! Timing and retry tests against a scripted transport on tokio's paused clock: no
//! sockets, no wall-clock sleeps, exact virtual time.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::time::{Instant, sleep};

use super::*;
use crate::error::TimeoutKind;
use crate::event::EventKind;
use crate::transport::{BoxError, SendError, Transport, TransportResponse};

const S: fn(u64) -> Duration = Duration::from_secs;

const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"a\"}\n\n";
const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\"}}\n\n";

#[derive(Clone)]
enum Body {
    Chunk(&'static str),
    Sleep(Duration),
    Err,
    Hang,
}

#[derive(Clone)]
enum Attempt {
    /// `send()` never resolves (server never answers).
    Hang,
    ConnectTimeout,
    Io,
    Respond {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: Vec<Body>,
    },
}

fn ok(body: Vec<Body>) -> Attempt {
    Attempt::Respond {
        status: 200,
        headers: vec![],
        body,
    }
}

fn ok_stream() -> Attempt {
    ok(vec![Body::Chunk(DELTA), Body::Chunk(COMPLETED)])
}

fn status(code: u16, headers: Vec<(&'static str, &'static str)>) -> Attempt {
    Attempt::Respond {
        status: code,
        headers,
        body: vec![Body::Chunk("{\"error\":{\"message\":\"nope\"}}")],
    }
}

struct Seen {
    at: Instant,
    body: Bytes,
}

struct Fake {
    script: Vec<Attempt>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Transport for Fake {
    fn send(
        &self,
        _url: Url,
        _headers: HeaderMap,
        body: Bytes,
    ) -> Pin<Box<dyn Future<Output = Result<TransportResponse, SendError>> + Send + '_>> {
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(Seen {
                at: Instant::now(),
                body,
            });
            seen.len() - 1
        };
        let attempt = self.script[n.min(self.script.len() - 1)].clone();
        Box::pin(async move {
            match attempt {
                Attempt::Hang => std::future::pending().await,
                Attempt::ConnectTimeout => Err(SendError::ConnectTimeout),
                Attempt::Io => Err(SendError::Other("connection reset".into())),
                Attempt::Respond {
                    status,
                    headers,
                    body,
                } => {
                    let mut map = HeaderMap::new();
                    for (k, v) in headers {
                        map.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
                    }
                    let steps: VecDeque<Body> = body.into();
                    let body = futures_util::stream::unfold(steps, |mut steps| async move {
                        loop {
                            match steps.pop_front()? {
                                Body::Chunk(s) => return Some((Ok(Bytes::from(s)), steps)),
                                Body::Sleep(d) => sleep(d).await,
                                Body::Err => {
                                    return Some((Err::<Bytes, BoxError>("reset".into()), steps));
                                }
                                Body::Hang => std::future::pending::<()>().await,
                            }
                        }
                    });
                    Ok(TransportResponse {
                        status,
                        headers: map,
                        body: Box::pin(body),
                    })
                }
            }
        })
    }
}

fn client_with(
    script: Vec<Attempt>,
    tweak: impl FnOnce(&mut ClientConfig),
) -> (Client, Arc<Mutex<Vec<Seen>>>) {
    let mut cfg = ClientConfig::default();
    tweak(&mut cfg);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = responses_url(&cfg.base_url).unwrap();
    let fake = Fake {
        script,
        seen: seen.clone(),
    };
    (Client::with_transport(cfg, url, Box::new(fake)), seen)
}

fn req() -> Request {
    Request::new("gpt-fake")
}

fn count(seen: &Arc<Mutex<Vec<Seen>>>) -> usize {
    seen.lock().unwrap().len()
}

/// Virtual time between attempt `i` and `i + 1`.
fn gap(seen: &Arc<Mutex<Vec<Seen>>>, i: usize) -> Duration {
    let s = seen.lock().unwrap();
    s[i + 1].at - s[i].at
}

fn no_retry(cfg: &mut ClientConfig) {
    cfg.retry = RetryConfig::disabled();
}

fn no_jitter(cfg: &mut ClientConfig) {
    cfg.retry = RetryConfig::default().jitter(0.0);
}

// ---- Phase 3: timeouts -------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn idle_timeout_fires_when_the_server_stalls_between_chunks() {
    let script = vec![ok(vec![Body::Chunk(DELTA), Body::Hang])];
    let (c, _) = client_with(script, |c| {
        no_retry(c);
        c.idle_timeout = Some(S(5));
    });
    let mut stream = c.stream(req()).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap().kind(),
        EventKind::OutputTextDelta { .. }
    ));
    let t0 = Instant::now();
    let err = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
    assert_eq!(Instant::now() - t0, S(5));
    assert!(stream.next().await.is_none());
    assert!(!err.is_retryable());
}

#[tokio::test(start_paused = true)]
async fn steady_stream_longer_than_idle_and_header_timeouts_is_not_cut_off() {
    // 12 chunks 10 s apart: over 110 s, well past idle (30 s) and header (3 s) limits.
    let mut body = Vec::new();
    for _ in 0..12 {
        body.push(Body::Chunk(DELTA));
        body.push(Body::Sleep(S(10)));
    }
    body.push(Body::Chunk(COMPLETED));
    let (c, _) = client_with(vec![ok(body)], |c| {
        no_retry(c);
        c.idle_timeout = Some(S(30));
        c.response_headers_timeout = S(3);
    });
    let start = Instant::now();
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(Instant::now() - start >= S(110));
    assert_eq!(items.len(), 13);
    assert!(items.iter().all(Result::is_ok), "{items:?}");
}

#[tokio::test(start_paused = true)]
async fn keep_alive_comments_reset_the_idle_timer() {
    let mut body = Vec::new();
    for _ in 0..10 {
        body.push(Body::Chunk(": ping\n\n"));
        body.push(Body::Sleep(S(4)));
    }
    body.push(Body::Chunk(COMPLETED));
    let (c, _) = client_with(vec![ok(body)], |c| {
        no_retry(c);
        c.idle_timeout = Some(S(5));
    });
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert_eq!(items.len(), 1);
    assert!(items[0].is_ok());
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_can_be_disabled() {
    let body = vec![
        Body::Chunk(DELTA),
        Body::Sleep(S(36_000)),
        Body::Chunk(COMPLETED),
    ];
    let (c, _) = client_with(vec![ok(body)], |c| {
        no_retry(c);
        c.idle_timeout = None;
    });
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(Result::is_ok), "{items:?}");
}

#[tokio::test(start_paused = true)]
async fn per_request_idle_override_wins() {
    let body = vec![
        Body::Chunk(DELTA),
        Body::Sleep(S(100)),
        Body::Chunk(COMPLETED),
    ];
    let (c, _) = client_with(vec![ok(body)], |c| {
        no_retry(c);
        c.idle_timeout = Some(S(5));
    });
    for idle in [None, Some(S(500))] {
        let items: Vec<_> = c
            .stream(req().idle_timeout(idle))
            .await
            .unwrap()
            .collect()
            .await;
        assert!(items.iter().all(Result::is_ok), "{items:?}");
    }
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(matches!(
        items.last().unwrap(),
        Err(Error::Timeout(TimeoutKind::Idle))
    ));
}

#[tokio::test(start_paused = true)]
async fn header_timeout_fires_when_the_server_never_answers() {
    let (c, seen) = client_with(vec![Attempt::Hang], |c| {
        no_retry(c);
        c.response_headers_timeout = S(30);
    });
    let t0 = Instant::now();
    let err = c.stream(req()).await.unwrap_err();
    assert!(
        matches!(err, Error::Timeout(TimeoutKind::Headers)),
        "{err:?}"
    );
    assert!(err.is_retryable());
    assert_eq!(Instant::now() - t0, S(30));
    assert_eq!(count(&seen), 1);
}

#[tokio::test(start_paused = true)]
async fn header_timeout_bounds_headers_only_not_the_body() {
    // Headers arrive at once (limit 3 s); then a 100 s body gap with idle disabled.
    let body = vec![
        Body::Chunk(DELTA),
        Body::Sleep(S(100)),
        Body::Chunk(COMPLETED),
    ];
    let (c, _) = client_with(vec![ok(body)], |c| {
        no_retry(c);
        c.response_headers_timeout = S(3);
        c.idle_timeout = None;
    });
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(items.iter().all(Result::is_ok), "{items:?}");
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_before_the_first_body_byte() {
    let (c, _) = client_with(vec![ok(vec![Body::Hang])], |c| {
        no_retry(c);
        c.idle_timeout = Some(S(5));
    });
    let t0 = Instant::now();
    let err = c.stream(req()).await.unwrap_err();
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
    assert_eq!(Instant::now() - t0, S(5));
}

#[tokio::test(start_paused = true)]
async fn connect_timeout_maps_to_timeout_connect() {
    let (c, _) = client_with(vec![Attempt::ConnectTimeout], no_retry);
    let err = c.stream(req()).await.unwrap_err();
    assert!(
        matches!(err, Error::Timeout(TimeoutKind::Connect)),
        "{err:?}"
    );
    assert!(err.is_retryable());
}
