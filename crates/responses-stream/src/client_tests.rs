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

// ---- Phase 4: retries --------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn retries_429_then_succeeds_with_backoff_within_bounds() {
    let (c, seen) = client_with(vec![status(429, vec![]), ok_stream()], |_| {});
    let (meta, stream) = c
        .stream_with_meta(req().extra("temperature", serde_json::json!(0.5)))
        .await
        .unwrap();
    assert_eq!(meta.retries, 1);
    assert_eq!(count(&seen), 2);
    let d = gap(&seen, 0);
    // initial 0.5 s, jitter removes up to 25 %.
    assert!(
        d >= Duration::from_millis(375) && d <= Duration::from_millis(500),
        "{d:?}"
    );
    let items: Vec<_> = stream.collect().await;
    assert!(items.iter().all(Result::is_ok));
    let s = seen.lock().unwrap();
    assert_eq!(s[0].body, s[1].body, "identical body on every attempt");
}

#[tokio::test(start_paused = true)]
async fn exhausts_retries_on_500_and_returns_the_last_error() {
    let (c, seen) = client_with(vec![status(500, vec![])], |_| {});
    let err = c.stream(req()).await.unwrap_err();
    assert_eq!(err.status(), Some(500));
    assert_eq!(count(&seen), 3, "1 attempt + 2 retries");
    let (d0, d1) = (gap(&seen, 0), gap(&seen, 1));
    assert!(
        d0 >= Duration::from_millis(375) && d0 <= Duration::from_millis(500),
        "{d0:?}"
    );
    assert!(
        d1 >= Duration::from_millis(750) && d1 <= Duration::from_millis(1000),
        "{d1:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn exact_backoff_sequence_without_jitter_is_capped_at_max_delay() {
    let (c, seen) = client_with(vec![status(503, vec![])], |c| {
        c.retry = RetryConfig::default().jitter(0.0).max_retries(6);
    });
    let _ = c.stream(req()).await.unwrap_err();
    assert_eq!(count(&seen), 7);
    let gaps: Vec<_> = (0..6).map(|i| gap(&seen, i)).collect();
    let want = [500, 1000, 2000, 4000, 8000, 8000].map(Duration::from_millis);
    assert_eq!(gaps, want);
}

#[tokio::test(start_paused = true)]
async fn max_retries_zero_means_one_attempt() {
    let (c, seen) = client_with(vec![status(429, vec![])], |c| {
        c.retry = RetryConfig::default().max_retries(0);
    });
    let err = c.stream(req()).await.unwrap_err();
    assert_eq!(err.status(), Some(429));
    assert_eq!(count(&seen), 1);

    let (c, seen) = client_with(vec![Attempt::Io], no_retry);
    assert!(matches!(
        c.stream(req()).await.unwrap_err(),
        Error::Transport { .. }
    ));
    assert_eq!(count(&seen), 1);
}

#[tokio::test(start_paused = true)]
async fn per_request_retry_override_wins() {
    let (c, seen) = client_with(vec![status(500, vec![])], |_| {});
    let _ = c
        .stream(req().retry(RetryConfig::disabled()))
        .await
        .unwrap_err();
    assert_eq!(count(&seen), 1);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_other_4xx() {
    for code in [400, 401, 403, 404, 422] {
        let (c, seen) = client_with(vec![status(code, vec![])], |_| {});
        let err = c.stream(req()).await.unwrap_err();
        assert_eq!(err.status(), Some(code));
        assert!(!err.is_retryable());
        assert_eq!(count(&seen), 1, "status {code}");
    }
}

#[tokio::test(start_paused = true)]
async fn retries_408_409_and_every_5xx_class_status() {
    for code in [408, 409, 500, 502, 503, 504] {
        let (c, seen) = client_with(vec![status(code, vec![]), ok_stream()], |_| {});
        let (meta, _) = c.stream_with_meta(req()).await.unwrap();
        assert_eq!(meta.retries, 1, "status {code}");
        assert_eq!(count(&seen), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn x_should_retry_overrides_the_status() {
    let (c, seen) = client_with(vec![status(503, vec![("x-should-retry", "false")])], |_| {});
    let _ = c.stream(req()).await.unwrap_err();
    assert_eq!(count(&seen), 1);

    let (c, seen) = client_with(
        vec![status(400, vec![("x-should-retry", "true")]), ok_stream()],
        |_| {},
    );
    let (meta, _) = c.stream_with_meta(req()).await.unwrap();
    assert_eq!((meta.retries, count(&seen)), (1, 2));
}

#[tokio::test(start_paused = true)]
async fn honours_retry_after_ms_then_retry_after() {
    let (c, seen) = client_with(
        vec![status(429, vec![("retry-after-ms", "10")]), ok_stream()],
        no_jitter,
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), Duration::from_millis(10));

    let (c, seen) = client_with(
        vec![status(429, vec![("retry-after", "2")]), ok_stream()],
        no_jitter,
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), S(2));

    let (c, seen) = client_with(
        vec![
            status(429, vec![("retry-after-ms", "0"), ("retry-after", "1.5")]),
            ok_stream(),
        ],
        no_jitter,
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), Duration::from_millis(1500));
}

#[tokio::test(start_paused = true)]
async fn server_delay_above_max_server_delay_falls_back_to_backoff() {
    // Voice-server setting: cap of 2 s. A 30 s request is ignored, not clamped.
    let (c, seen) = client_with(
        vec![status(429, vec![("retry-after", "30")]), ok_stream()],
        |c| c.retry = RetryConfig::default().jitter(0.0).max_server_delay(S(2)),
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), Duration::from_millis(500));

    // Just under the cap is honoured.
    let (c, seen) = client_with(
        vec![status(429, vec![("retry-after-ms", "1900")]), ok_stream()],
        |c| c.retry = RetryConfig::default().jitter(0.0).max_server_delay(S(2)),
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), Duration::from_millis(1900));
}

#[tokio::test(start_paused = true)]
async fn honor_retry_after_false_uses_backoff() {
    let (c, seen) = client_with(
        vec![status(429, vec![("retry-after-ms", "10")]), ok_stream()],
        |c| c.retry = RetryConfig::default().jitter(0.0).honor_retry_after(false),
    );
    c.stream(req()).await.unwrap();
    assert_eq!(gap(&seen, 0), Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn retries_transport_errors_header_timeouts_and_connect_timeouts() {
    for first in [Attempt::Io, Attempt::Hang, Attempt::ConnectTimeout] {
        let (c, seen) = client_with(vec![first, ok_stream()], |c| {
            c.response_headers_timeout = S(30)
        });
        let (meta, _) = c.stream_with_meta(req()).await.unwrap();
        assert_eq!((meta.retries, count(&seen)), (1, 2));
    }
}

#[tokio::test(start_paused = true)]
async fn retry_on_connect_error_false_disables_those_retries() {
    for first in [Attempt::Io, Attempt::Hang, Attempt::ConnectTimeout] {
        let (c, seen) = client_with(vec![first, ok_stream()], |c| {
            c.retry = RetryConfig::default().retry_on_connect_error(false);
        });
        assert!(c.stream(req()).await.is_err());
        assert_eq!(count(&seen), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn retries_a_200_whose_connection_drops_before_any_body_byte() {
    // Empty body (clean close), body error, and silence past the idle timeout.
    for first in [ok(vec![]), ok(vec![Body::Err]), ok(vec![Body::Hang])] {
        let (c, seen) = client_with(vec![first, ok_stream()], |c| c.idle_timeout = Some(S(5)));
        let (meta, stream) = c.stream_with_meta(req()).await.unwrap();
        assert_eq!((meta.retries, count(&seen)), (1, 2));
        let items: Vec<_> = stream.collect().await;
        assert!(items.iter().all(Result::is_ok));
    }
}

#[tokio::test(start_paused = true)]
async fn retry_after_success_headers_false_returns_the_failure_after_a_200() {
    // Empty body (clean close), body error, and silence past the idle timeout.
    for (first, kind) in [
        (ok(vec![]), "transport"),
        (ok(vec![Body::Err]), "transport"),
        (ok(vec![Body::Hang]), "idle"),
    ] {
        let (c, seen) = client_with(vec![first, ok_stream()], |c| {
            c.idle_timeout = Some(S(5));
            c.retry_after_success_headers = false;
        });
        let err = c.stream(req()).await.unwrap_err();
        assert_eq!(count(&seen), 1, "{kind}");
        match (kind, &err) {
            (
                "transport",
                Error::Transport {
                    retryable: false, ..
                },
            ) => {}
            ("idle", Error::Timeout(TimeoutKind::Idle)) => {}
            _ => panic!("{kind}: {err:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn retry_after_success_headers_false_keeps_other_retries() {
    for first in [
        Attempt::Io,
        Attempt::Hang,
        Attempt::ConnectTimeout,
        status(503, vec![]),
        status(429, vec![]),
    ] {
        let (c, seen) = client_with(vec![first, ok_stream()], |c| {
            c.response_headers_timeout = S(30);
            c.retry_after_success_headers = false;
        });
        let (meta, _) = c.stream_with_meta(req()).await.unwrap();
        assert_eq!((meta.retries, count(&seen)), (1, 2));
    }
}

#[tokio::test(start_paused = true)]
async fn never_retries_after_the_first_body_byte() {
    // Body error after a byte.
    let (c, seen) = client_with(
        vec![ok(vec![Body::Chunk(DELTA), Body::Err]), ok_stream()],
        |_| {},
    );
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    assert!(matches!(
        items[1],
        Err(Error::Transport {
            retryable: false,
            ..
        })
    ));
    assert_eq!(count(&seen), 1);

    // Clean EOF without a terminal event.
    let (c, seen) = client_with(vec![ok(vec![Body::Chunk(DELTA)]), ok_stream()], |_| {});
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(matches!(items[1], Err(Error::StreamEnded)));
    assert_eq!(count(&seen), 1);

    // Idle timeout after a byte.
    let (c, seen) = client_with(
        vec![ok(vec![Body::Chunk(DELTA), Body::Hang]), ok_stream()],
        |c| c.idle_timeout = Some(S(5)),
    );
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(matches!(items[1], Err(Error::Timeout(TimeoutKind::Idle))));
    assert_eq!(count(&seen), 1);

    // In-stream API errors are never retried either.
    let failed = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\"}}}\n\n";
    let (c, seen) = client_with(vec![ok(vec![Body::Chunk(failed)]), ok_stream()], |_| {});
    let items: Vec<_> = c.stream(req()).await.unwrap().collect().await;
    assert!(matches!(items[1], Err(Error::Api { .. })));
    assert_eq!(count(&seen), 1);
}

#[tokio::test(start_paused = true)]
async fn dropping_during_backoff_cancels_the_retry() {
    let (c, seen) = client_with(vec![status(500, vec![])], no_jitter);
    let r = tokio::time::timeout(Duration::from_millis(100), c.stream(req())).await;
    assert!(r.is_err(), "still in the backoff sleep");
    sleep(S(60)).await;
    assert_eq!(count(&seen), 1, "no further attempt after the drop");
}

#[tokio::test(start_paused = true)]
async fn http_error_exposes_retry_after_and_request_id() {
    let (c, _) = client_with(
        vec![status(
            429,
            vec![("retry-after-ms", "250"), ("x-request-id", "req_fake")],
        )],
        no_retry,
    );
    let Error::Http {
        retry_after,
        request_id,
        retryable,
        ..
    } = c.stream(req()).await.unwrap_err()
    else {
        panic!()
    };
    assert_eq!(retry_after, Some(Duration::from_millis(250)));
    assert_eq!(request_id.as_deref(), Some("req_fake"));
    assert!(retryable);
}

#[test]
fn from_env_reads_key_base_org_and_project() {
    let env = |k: &str| match k {
        "OPENAI_API_KEY" => Some("sk-test-FAKE".to_owned()),
        "OPENAI_BASE_URL" => Some("http://localhost:4000/v1".to_owned()),
        "OPENAI_ORG_ID" => Some("org-fake".to_owned()),
        "OPENAI_PROJECT_ID" => Some(String::new()),
        _ => None,
    };
    let c = Client::from_env_with(env).unwrap();
    assert_eq!(c.url().as_str(), "http://localhost:4000/v1/responses");
    let h = c.build_headers().unwrap();
    assert_eq!(h["authorization"], "Bearer sk-test-FAKE");
    assert_eq!(h["openai-organization"], "org-fake");
    assert!(h.get("openai-project").is_none(), "empty counts as unset");
}

#[test]
fn from_env_requires_the_key_and_defaults_the_base() {
    let err = Client::from_env_with(|_| None).unwrap_err();
    assert!(matches!(err, Error::Config(_)), "{err:?}");
    let c = Client::from_env_with(|k| (k == "OPENAI_API_KEY").then(|| "sk-test-FAKE".to_owned()))
        .unwrap();
    assert_eq!(c.url().as_str(), "https://api.openai.com/v1/responses");
}
