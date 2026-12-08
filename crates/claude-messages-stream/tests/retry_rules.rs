//! Pure retry rules (section 7.4, unit level): no IO, injected RNG and clock.

use std::time::{Duration, SystemTime};

use claude_messages_stream::RetryConfig;
use claude_messages_stream::retry::{backoff, retry_delay, server_delay, should_retry};
use http::HeaderMap;

fn h(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in pairs {
        m.insert(
            http::HeaderName::try_from(*k).unwrap(),
            http::HeaderValue::from_str(v).unwrap(),
        );
    }
    m
}

#[test]
fn status_rules() {
    let none = h(&[]);
    for s in [408, 409, 429, 500, 502, 503, 529, 599] {
        assert!(should_retry(s, &none), "{s}");
    }
    for s in [400, 401, 403, 404, 413, 422, 200] {
        assert!(!should_retry(s, &none), "{s}");
    }
    assert!(!should_retry(500, &h(&[("x-should-retry", "false")])));
    assert!(should_retry(400, &h(&[("x-should-retry", "true")])));
    assert!(!should_retry(400, &h(&[("x-should-retry", "TRUE")])));
}

#[test]
fn backoff_bounds_and_cap() {
    let cfg = RetryConfig::default();
    let secs = |n, r| backoff(n, &cfg, r).as_secs_f64();
    // rand = 0 -> full value, rand -> 1 -> 75 %
    assert_eq!(secs(0, 0.0), 0.5);
    assert_eq!(secs(1, 0.0), 1.0);
    assert_eq!(secs(2, 0.0), 2.0);
    assert_eq!(secs(3, 0.0), 4.0);
    assert_eq!(secs(4, 0.0), 8.0);
    assert_eq!(secs(5, 0.0), 8.0, "cap");
    assert_eq!(secs(40, 0.0), 8.0, "no overflow");
    assert!((secs(0, 0.999_999) - 0.375).abs() < 1e-3);
    assert!((secs(1, 0.999_999) - 0.75).abs() < 1e-3);
    assert!((secs(9, 0.999_999) - 6.0).abs() < 1e-3);
    for n in 0..10 {
        for r in [0.0, 0.3, 0.7, 0.99] {
            let v = secs(n, r);
            let full = (0.5 * 2f64.powi(n as i32)).min(8.0);
            assert!(v <= full && v >= full * 0.75 - 1e-9, "n={n} r={r} v={v}");
        }
    }
}

#[test]
fn server_delay_rules() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let max = Duration::from_secs(60);
    let d = |pairs: &[(&str, &str)]| server_delay(&h(pairs), now, max);
    assert_eq!(
        d(&[("retry-after-ms", "50")]),
        Some(Duration::from_millis(50))
    );
    assert_eq!(
        d(&[("retry-after-ms", "1.5")]),
        Some(Duration::from_micros(1500))
    );
    assert_eq!(d(&[("retry-after", "1")]), Some(Duration::from_secs(1)));
    assert_eq!(
        d(&[("retry-after", "0.5")]),
        Some(Duration::from_millis(500))
    );
    // ms wins over seconds
    assert_eq!(
        d(&[("retry-after-ms", "20"), ("retry-after", "5")]),
        Some(Duration::from_millis(20))
    );
    // unusable ms falls through to retry-after
    assert_eq!(
        d(&[("retry-after-ms", "abc"), ("retry-after", "2")]),
        Some(Duration::from_secs(2))
    );
    assert_eq!(
        d(&[("retry-after-ms", "0"), ("retry-after", "2")]),
        Some(Duration::from_secs(2))
    );
    // zero, negative, garbage, too large: ignored (not clamped)
    assert_eq!(d(&[("retry-after", "0")]), None);
    assert_eq!(d(&[("retry-after", "-3")]), None);
    assert_eq!(d(&[("retry-after", "soon")]), None);
    assert_eq!(d(&[("retry-after", "61")]), None);
    assert_eq!(d(&[("retry-after", "60")]), Some(Duration::from_secs(60)));
    assert_eq!(d(&[]), None);
    // HTTP date: now is 2023-11-14 22:13:20 GMT
    assert_eq!(
        d(&[("retry-after", "Tue, 14 Nov 2023 22:13:30 GMT")]),
        Some(Duration::from_secs(10))
    );
    assert_eq!(d(&[("retry-after", "Tue, 14 Nov 2023 22:13:00 GMT")]), None);
}

#[test]
fn retry_delay_prefers_server_unless_disabled_or_out_of_range() {
    let now = SystemTime::UNIX_EPOCH;
    let mut cfg = RetryConfig::default();
    let headers = h(&[("retry-after-ms", "70")]);
    assert_eq!(
        retry_delay(&headers, 0, &cfg, now, 0.0),
        Duration::from_millis(70)
    );
    cfg.honor_retry_after = false;
    assert_eq!(
        retry_delay(&headers, 0, &cfg, now, 0.0),
        Duration::from_millis(500)
    );
    cfg.honor_retry_after = true;
    cfg.max_server_delay = Duration::from_millis(10);
    assert_eq!(
        retry_delay(&headers, 0, &cfg, now, 0.0),
        Duration::from_millis(500)
    );
}

#[test]
fn defaults_match_the_contract() {
    let c = RetryConfig::default();
    assert_eq!(c.max_retries, 2);
    assert_eq!(c.initial_delay, Duration::from_millis(500));
    assert_eq!(c.max_delay, Duration::from_secs(8));
    assert_eq!(c.jitter, 0.25);
    assert!(c.honor_retry_after && c.retry_on_connect_error);
    assert_eq!(c.max_server_delay, Duration::from_millis(2_147_483_647));
    assert_eq!(RetryConfig::disabled().max_retries, 0);
}
