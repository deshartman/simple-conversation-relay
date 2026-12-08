//! Retry rules: pure functions, no IO.
//!
//! Derived from `anthropics/anthropic-sdk-typescript` (Apache-2.0),
//! `src/client.ts` `shouldRetry`, `retryRequest` and
//! `calculateDefaultRetryTimeoutMillis`; translated to Rust with changes.

use std::time::{Duration, SystemTime};

use http::HeaderMap;

/// Retry policy.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RetryConfig {
    /// Retries after the first attempt (`0` disables retrying).
    pub max_retries: u32,
    /// Backoff for the first retry.
    pub initial_delay: Duration,
    /// Backoff cap.
    pub max_delay: Duration,
    /// Fraction of the backoff removed at random (`0.25` = up to 25 %).
    pub jitter: f64,
    /// Honour `retry-after-ms` / `retry-after`.
    pub honor_retry_after: bool,
    /// Retry connection level failures.
    pub retry_on_connect_error: bool,
    /// A server supplied delay above this is ignored (not clamped).
    pub max_server_delay: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 2,
            initial_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            jitter: 0.25,
            honor_retry_after: true,
            retry_on_connect_error: true,
            max_server_delay: Duration::from_millis(i32::MAX as u64),
        }
    }
}

impl RetryConfig {
    /// A policy that never retries.
    pub fn disabled() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    /// Set [`RetryConfig::max_retries`].
    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = n;
        self
    }

    /// Set [`RetryConfig::max_server_delay`].
    pub fn max_server_delay(mut self, d: Duration) -> Self {
        self.max_server_delay = d;
        self
    }
}

/// Whether a non-2xx response should be retried (SDK `shouldRetry` order):
/// `x-should-retry` first, then 408, 409, 429 and any 5xx.
pub fn should_retry(status: u16, headers: &HeaderMap) -> bool {
    match headers.get("x-should-retry").and_then(|v| v.to_str().ok()) {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(status, 408 | 409 | 429) || status >= 500
}

/// The delay the server asked for, if it is usable: `retry-after-ms` first;
/// `retry-after` (seconds or HTTP date) only if that gave nothing. Valid when
/// `> 0` and `<= max_server_delay`; otherwise `None` (ignored, not clamped).
pub fn server_delay(headers: &HeaderMap, now: SystemTime, max: Duration) -> Option<Duration> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let mut millis: Option<f64> = text("retry-after-ms")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    if millis.is_none_or(|m| m == 0.0)
        && let Some(value) = text("retry-after")
    {
        let value = value.trim();
        millis = match value.parse::<f64>() {
            Ok(secs) if secs.is_finite() => Some(secs * 1000.0),
            _ => httpdate::parse_http_date(value)
                .ok()
                .map(|date| match date.duration_since(now) {
                    Ok(d) => d.as_secs_f64() * 1000.0,
                    Err(e) => -(e.duration().as_secs_f64() * 1000.0),
                }),
        };
    }
    let millis = millis?;
    if millis > 0.0 && millis <= max.as_millis() as f64 {
        Some(Duration::from_secs_f64(millis / 1000.0))
    } else {
        None
    }
}

/// Default backoff: `min(initial * 2^n, max) * (1 - rand * jitter)` where `n`
/// is the number of retries already made and `rand` is in `[0, 1)`.
///
/// ```
/// use std::time::Duration;
/// use claude_messages_stream::RetryConfig;
/// use claude_messages_stream::retry::backoff;
///
/// let cfg = RetryConfig::default();
/// assert_eq!(backoff(0, &cfg, 0.0), Duration::from_millis(500));
/// assert_eq!(backoff(1, &cfg, 0.0), Duration::from_secs(1));
/// assert_eq!(backoff(10, &cfg, 0.0), Duration::from_secs(8)); // capped
/// ```
pub fn backoff(retries_made: u32, cfg: &RetryConfig, rand: f64) -> Duration {
    let base = cfg
        .initial_delay
        .as_secs_f64()
        .mul_add(2f64.powi(retries_made.min(30) as i32), 0.0)
        .min(cfg.max_delay.as_secs_f64());
    Duration::from_secs_f64(base * (1.0 - rand * cfg.jitter))
}

/// How long to sleep before the next attempt: the server's delay if honoured
/// and usable, else [`backoff`].
pub fn retry_delay(
    headers: &HeaderMap,
    retries_made: u32,
    cfg: &RetryConfig,
    now: SystemTime,
    rand: f64,
) -> Duration {
    if cfg.honor_retry_after
        && let Some(d) = server_delay(headers, now, cfg.max_server_delay)
    {
        return d;
    }
    backoff(retries_made, cfg, rand)
}
