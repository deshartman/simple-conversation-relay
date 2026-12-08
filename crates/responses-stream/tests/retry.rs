//! Phase 4: pure-function tables, plus retry sequences against real sockets. The mock
//! tests use millisecond backoff and assert request counts, bodies and outcomes only;
//! exact delay values are asserted on the paused clock in `src/client_tests.rs`.

mod support;

use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use responses_stream::retry::{backoff, delay_before_retry, server_delay, should_retry_status};
use responses_stream::{Client, Error, Request, RetryConfig};
use support::*;

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.insert(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    h
}

const MS: fn(u64) -> Duration = Duration::from_millis;

// ---- should_retry_status ----------------------------------------------------

#[test]
fn status_table() {
    let none = HeaderMap::new();
    for (status, want) in [
        (200, false),
        (301, false),
        (400, false),
        (401, false),
        (403, false),
        (404, false),
        (408, true),
        (409, true),
        (422, false),
        (429, true),
        (499, false),
        (500, true),
        (502, true),
        (503, true),
        (504, true),
        (529, true),
        (599, true),
    ] {
        assert_eq!(should_retry_status(status, &none), want, "status {status}");
    }
}

#[test]
fn x_should_retry_beats_the_status() {
    let t = headers(&[("x-should-retry", "true")]);
    let f = headers(&[("x-should-retry", "false")]);
    for status in [400, 401, 404, 422, 200] {
        assert!(should_retry_status(status, &t), "true on {status}");
    }
    for status in [408, 409, 429, 500, 503] {
        assert!(!should_retry_status(status, &f), "false on {status}");
    }
    // Unrecognised values fall through to the status rules.
    let junk = headers(&[("x-should-retry", "maybe")]);
    assert!(should_retry_status(500, &junk));
    assert!(!should_retry_status(400, &junk));
}

// ---- server_delay -----------------------------------------------------------

fn sd(pairs: &[(&str, &str)], cap_ms: u64) -> Option<Duration> {
    server_delay(&headers(pairs), SystemTime::now(), MS(cap_ms))
}

const CAP: u64 = i32::MAX as u64;

#[test]
fn retry_after_ms_table() {
    assert_eq!(sd(&[("retry-after-ms", "10")], CAP), Some(MS(10)));
    assert_eq!(sd(&[("retry-after-ms", "1500")], CAP), Some(MS(1500)));
    assert_eq!(
        sd(&[("retry-after-ms", "0.5")], CAP),
        Some(Duration::from_micros(500))
    );
    assert_eq!(sd(&[("retry-after-ms", " 250 ")], CAP), Some(MS(250)));
    assert_eq!(sd(&[("retry-after-ms", "0")], CAP), None);
    assert_eq!(sd(&[("retry-after-ms", "-5")], CAP), None);
    assert_eq!(sd(&[("retry-after-ms", "NaN")], CAP), None);
    assert_eq!(sd(&[("retry-after-ms", "inf")], CAP), None);
    assert_eq!(sd(&[("retry-after-ms", "garbage")], CAP), None);
    assert_eq!(sd(&[("retry-after-ms", "")], CAP), None);
}

#[test]
fn retry_after_seconds_table() {
    assert_eq!(
        sd(&[("retry-after", "2")], CAP),
        Some(Duration::from_secs(2))
    );
    assert_eq!(sd(&[("retry-after", "1.5")], CAP), Some(MS(1500)));
    assert_eq!(sd(&[("retry-after", "0")], CAP), None);
    assert_eq!(sd(&[("retry-after", "-1")], CAP), None);
    assert_eq!(sd(&[("retry-after", "NaN")], CAP), None);
    assert_eq!(sd(&[("retry-after", "later")], CAP), None);
}

#[test]
fn retry_after_ms_wins_and_zero_or_garbage_defers_to_retry_after() {
    assert_eq!(
        sd(&[("retry-after-ms", "10"), ("retry-after", "5")], CAP),
        Some(MS(10))
    );
    // Quirk shared with the official SDKs: retry-after is consulted only when
    // retry-after-ms gave nothing usable and non-zero.
    assert_eq!(
        sd(&[("retry-after-ms", "0"), ("retry-after", "5")], CAP),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        sd(&[("retry-after-ms", "junk"), ("retry-after", "5")], CAP),
        Some(Duration::from_secs(5))
    );
    // A negative retry-after-ms is "usable and non-zero": retry-after is not consulted.
    assert_eq!(
        sd(&[("retry-after-ms", "-5"), ("retry-after", "5")], CAP),
        None
    );
}

#[test]
fn retry_after_http_date() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let at = |secs: i64| {
        let t = if secs >= 0 {
            now + Duration::from_secs(secs as u64)
        } else {
            now - Duration::from_secs((-secs) as u64)
        };
        httpdate::fmt_http_date(t)
    };
    let h = |v: String| headers(&[("retry-after", &v)]);
    assert_eq!(
        server_delay(&h(at(30)), now, MS(CAP)),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        server_delay(&h(at(-30)), now, MS(CAP)),
        None,
        "date in the past"
    );
    assert_eq!(server_delay(&h(at(0)), now, MS(CAP)), None, "date is now");
    assert_eq!(
        server_delay(&h("Mon, 99 Foo 2024 25:61:61 GMT".into()), now, MS(CAP)),
        None
    );
}

#[test]
fn max_server_delay_is_a_cutoff_not_a_clamp() {
    // At the cap: honoured. Above: ignored.
    assert_eq!(sd(&[("retry-after-ms", "2000")], 2000), Some(MS(2000)));
    assert_eq!(sd(&[("retry-after-ms", "2001")], 2000), None);
    assert_eq!(sd(&[("retry-after", "30")], 2000), None);
    // Default cap is 2^31 - 1 ms.
    assert_eq!(RetryConfig::default().max_server_delay, MS(2_147_483_647));
    assert!(sd(&[("retry-after-ms", "2147483647")], CAP).is_some());
    assert_eq!(sd(&[("retry-after-ms", "2147483648")], CAP), None);
    assert_eq!(sd(&[("retry-after", "3000000")], CAP), None);
}

// ---- backoff ----------------------------------------------------------------

#[test]
fn backoff_sequence_table() {
    let cfg = RetryConfig::default();
    // rng = 0: no jitter taken off.
    let max: Vec<_> = (0..8).map(|n| backoff(&cfg, n, 0.0)).collect();
    assert_eq!(max, [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000].map(MS));
    // rng = 1: removes the full jitter fraction (25 %).
    let min: Vec<_> = (0..8).map(|n| backoff(&cfg, n, 1.0)).collect();
    assert_eq!(min, [375, 750, 1500, 3000, 6000, 6000, 6000, 6000].map(MS));
    // Anything between stays within bounds.
    for n in 0..8 {
        for step in 0..=20 {
            let d = backoff(&cfg, n, step as f64 / 20.0);
            assert!(
                d >= min[n as usize] && d <= max[n as usize],
                "n={n} step={step}"
            );
        }
    }
}

#[test]
fn backoff_saturates_and_sanitises_inputs() {
    let cfg = RetryConfig::default();
    assert_eq!(backoff(&cfg, u32::MAX, 0.0), MS(8000));
    assert_eq!(backoff(&cfg, 1_000, 0.0), MS(8000));
    assert_eq!(backoff(&cfg, 0, f64::NAN), MS(500));
    assert_eq!(backoff(&cfg, 0, -3.0), MS(500));
    assert_eq!(backoff(&cfg, 0, 9.0), MS(375));
    let weird = RetryConfig::default().jitter(f64::NAN);
    assert_eq!(backoff(&weird, 0, 1.0), MS(500));
    let zero = RetryConfig::default().initial_delay(Duration::ZERO);
    assert_eq!(backoff(&zero, 5, 0.5), Duration::ZERO);
    let custom = RetryConfig::default()
        .initial_delay(MS(100))
        .max_delay(MS(350))
        .jitter(0.5);
    assert_eq!(backoff(&custom, 0, 0.0), MS(100));
    assert_eq!(backoff(&custom, 1, 0.0), MS(200));
    assert_eq!(backoff(&custom, 2, 0.0), MS(350));
    assert_eq!(backoff(&custom, 2, 1.0), MS(175));
}

#[test]
fn delay_before_retry_prefers_a_usable_server_delay() {
    let cfg = RetryConfig::default();
    let now = SystemTime::now();
    let h = headers(&[("retry-after-ms", "40")]);
    assert_eq!(delay_before_retry(&cfg, Some(&h), 3, 0.0, now), MS(40));
    assert_eq!(delay_before_retry(&cfg, None, 3, 0.0, now), MS(4000));
    let off = RetryConfig::default().honor_retry_after(false);
    assert_eq!(delay_before_retry(&off, Some(&h), 3, 0.0, now), MS(4000));
    let capped = RetryConfig::default().max_server_delay(MS(10));
    assert_eq!(delay_before_retry(&capped, Some(&h), 0, 0.0, now), MS(500));
}

// ---- mock sequences (real sockets, millisecond backoff) ---------------------

fn fast() -> RetryConfig {
    RetryConfig::default()
        .initial_delay(MS(1))
        .max_delay(MS(4))
        .jitter(0.0)
}

fn client(mock: &Mock, retry: RetryConfig) -> Client {
    Client::builder()
        .base_url(mock.base())
        .api_key("sk-fake-key")
        .retry(retry)
        .build()
        .unwrap()
}

fn req() -> Request {
    Request::new("gpt-fake").input(vec![serde_json::json!({"role": "user", "content": "hi"})])
}

const ERR: &str = "{\"error\":{\"message\":\"x\"}}";

#[tokio::test]
async fn mock_429_then_200_resends_the_identical_request() {
    let mock = start(|i, _| {
        if i == 0 {
            error_response(429, &[("retry-after-ms", "10")], ERR)
        } else {
            ok_script()
        }
    })
    .await;
    let c = client(&mock, fast());
    let (meta, stream) = c.stream_with_meta(req()).await.unwrap();
    assert_eq!(meta.retries, 1);
    let items: Vec<_> = stream.collect().await;
    assert!(items.iter().all(Result::is_ok), "{items:?}");
    assert_eq!(mock.count(), 2);
    let (a, b) = (mock.request(0), mock.request(1));
    assert_eq!(a.body, b.body);
    assert_eq!(a.headers.len(), b.headers.len());
    assert_eq!(a.header("authorization"), b.header("authorization"));
}

#[tokio::test]
async fn mock_500_three_times_returns_the_last_error() {
    let mock = always(|| error_response(500, &[], ERR)).await;
    let err = client(&mock, fast()).stream(req()).await.unwrap_err();
    assert_eq!(err.status(), Some(500));
    assert_eq!(mock.count(), 3);
}

#[tokio::test]
async fn mock_x_should_retry_false_on_503_is_not_retried() {
    let mock = always(|| error_response(503, &[("x-should-retry", "false")], ERR)).await;
    let err = client(&mock, fast()).stream(req()).await.unwrap_err();
    assert_eq!(err.status(), Some(503));
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn mock_max_retries_zero_is_honoured() {
    let mock = always(|| error_response(500, &[], ERR)).await;
    let c = client(&mock, RetryConfig::disabled());
    assert!(c.stream(req()).await.is_err());
    assert_eq!(mock.count(), 1);
    let c = Client::builder()
        .base_url(mock.base())
        .max_retries(0)
        .build()
        .unwrap();
    assert!(c.stream(req()).await.is_err());
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn mock_client_errors_are_not_retried() {
    for code in [400, 401, 404, 422] {
        let mock = always(move || error_response(code, &[], ERR)).await;
        assert!(client(&mock, fast()).stream(req()).await.is_err());
        assert_eq!(mock.count(), 1, "status {code}");
    }
}

#[tokio::test]
async fn mock_connection_closed_without_a_response_is_retried() {
    let mock = start(|i, _| if i == 0 { vec![] } else { ok_script() }).await;
    let (meta, _) = client(&mock, fast()).stream_with_meta(req()).await.unwrap();
    assert_eq!(meta.retries, 1);
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn mock_200_closed_before_any_body_byte_is_retried() {
    let mock = start(|i, _| {
        if i == 0 {
            vec![sse_head()]
        } else {
            ok_script()
        }
    })
    .await;
    let (meta, stream) = client(&mock, fast()).stream_with_meta(req()).await.unwrap();
    assert_eq!(meta.retries, 1);
    let items: Vec<_> = stream.collect().await;
    assert!(items.iter().all(Result::is_ok), "{items:?}");
}

#[tokio::test]
async fn mock_no_retry_after_the_first_body_byte() {
    // A 200 that delivers one frame and then closes with no terminal event.
    let mock = always(|| vec![sse_head(), write(&delta_frame("a"))]).await;
    let items: Vec<_> = client(&mock, fast())
        .stream(req())
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(items.len(), 2);
    assert!(items[0].is_ok());
    assert!(matches!(items[1], Err(Error::StreamEnded)));
    assert_eq!(mock.count(), 1, "no retry once a body byte was delivered");
}

#[tokio::test]
async fn mock_in_stream_error_event_is_not_retried() {
    let error =
        "event: error\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"x\"}\n\n";
    let mock = always(move || vec![sse_head(), write(error)]).await;
    let items: Vec<_> = client(&mock, fast())
        .stream(req())
        .await
        .unwrap()
        .collect()
        .await;
    assert!(matches!(items.last().unwrap(), Err(Error::Api { .. })));
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn mock_header_timeout_is_retried() {
    let mock = start(|i, _| {
        if i == 0 {
            vec![Step::Hang]
        } else {
            ok_script()
        }
    })
    .await;
    let c = Client::builder()
        .base_url(mock.base())
        .response_headers_timeout(Duration::from_millis(250))
        .retry(fast())
        .build()
        .unwrap();
    let (meta, _) = c.stream_with_meta(req()).await.unwrap();
    assert_eq!(meta.retries, 1);
    assert_eq!(mock.count(), 2);
}
