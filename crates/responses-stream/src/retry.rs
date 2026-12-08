//! Retry rules as pure functions: no sleeping, no clock, no RNG of their own.
//!
//! The rules mirror the behaviour of the official OpenAI SDK for Node (status codes,
//! `x-should-retry`, `retry-after-ms` then `retry-after`, exponential backoff with
//! jitter), written from the behavioural spec rather than translated.

use std::time::{Duration, SystemTime};

use reqwest::header::HeaderMap;

/// Retry settings. `#[non_exhaustive]`: start from [`RetryConfig::default`] or
/// [`RetryConfig::disabled`] and use the setters.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RetryConfig {
    /// Retries after the first attempt. 0 disables retries.
    pub max_retries: u32,
    /// Backoff before the first retry.
    pub initial_delay: Duration,
    /// Backoff ceiling.
    pub max_delay: Duration,
    /// Fraction of the backoff that jitter may remove, `0.0..=1.0`.
    pub jitter: f64,
    /// Use `retry-after-ms` / `retry-after` from the server.
    pub honor_retry_after: bool,
    /// Retry connection, DNS, TLS and timeout failures.
    pub retry_on_connect_error: bool,
    /// A server-requested delay longer than this is ignored (the computed backoff is
    /// used instead; it is not clamped). Default `2^31 - 1` ms.
    pub max_server_delay: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        RetryConfig {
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
    /// No retries.
    pub fn disabled() -> Self {
        RetryConfig {
            max_retries: 0,
            ..Self::default()
        }
    }

    /// Set [`RetryConfig::max_retries`].
    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = n;
        self
    }

    /// Set [`RetryConfig::initial_delay`].
    pub fn initial_delay(mut self, d: Duration) -> Self {
        self.initial_delay = d;
        self
    }

    /// Set [`RetryConfig::max_delay`].
    pub fn max_delay(mut self, d: Duration) -> Self {
        self.max_delay = d;
        self
    }

    /// Set [`RetryConfig::jitter`].
    pub fn jitter(mut self, j: f64) -> Self {
        self.jitter = j;
        self
    }

    /// Set [`RetryConfig::honor_retry_after`].
    pub fn honor_retry_after(mut self, v: bool) -> Self {
        self.honor_retry_after = v;
        self
    }

    /// Set [`RetryConfig::retry_on_connect_error`].
    pub fn retry_on_connect_error(mut self, v: bool) -> Self {
        self.retry_on_connect_error = v;
        self
    }

    /// Set [`RetryConfig::max_server_delay`].
    pub fn max_server_delay(mut self, d: Duration) -> Self {
        self.max_server_delay = d;
        self
    }
}

/// Whether an HTTP response should be retried. `x-should-retry` wins over the status;
/// otherwise 408, 409, 429 and 5xx are retried.
pub fn should_retry_status(status: u16, headers: &HeaderMap) -> bool {
    match headers
        .get("x-should-retry")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(status, 408 | 409 | 429) || status >= 500
}

fn parse_float(value: &str) -> Option<f64> {
    value.trim().parse::<f64>().ok().filter(|f| f.is_finite())
}

/// The server-requested delay, in milliseconds, before the cap check. `retry-after-ms`
/// is read first; `retry-after` (seconds, fractional seconds or an HTTP date) is only
/// consulted when `retry-after-ms` gave nothing usable and non-zero.
fn server_delay_ms(headers: &HeaderMap, now: SystemTime) -> Option<f64> {
    let mut ms = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_float);
    if ms.is_none_or(|m| m == 0.0)
        && let Some(value) = headers.get("retry-after").and_then(|v| v.to_str().ok())
    {
        ms = match parse_float(value) {
            Some(seconds) => Some(seconds * 1000.0),
            None => httpdate::parse_http_date(value.trim()).ok().map(|date| {
                match date.duration_since(now) {
                    Ok(d) => d.as_secs_f64() * 1000.0,
                    Err(e) => -(e.duration().as_secs_f64() * 1000.0),
                }
            }),
        };
    }
    ms
}

/// A usable server-requested delay: strictly positive and no larger than
/// `max_server_delay`. Anything else is `None` (the caller falls back to backoff).
pub fn server_delay(
    headers: &HeaderMap,
    now: SystemTime,
    max_server_delay: Duration,
) -> Option<Duration> {
    let ms = server_delay_ms(headers, now)?;
    let cap_ms = max_server_delay.as_secs_f64() * 1000.0;
    if ms > 0.0 && ms <= cap_ms {
        Some(Duration::from_secs_f64(ms / 1000.0))
    } else {
        None
    }
}

/// Exponential backoff for the zero-based `attempt`: `min(initial * 2^attempt, max)`
/// reduced by up to `jitter` according to `rng` (`0.0..=1.0`). Saturating.
pub fn backoff(cfg: &RetryConfig, attempt: u32, rng: f64) -> Duration {
    let rng = if rng.is_finite() {
        rng.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let jitter = if cfg.jitter.is_finite() {
        cfg.jitter.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let base = cfg.initial_delay.as_secs_f64() * 2f64.powi(attempt.min(60) as i32);
    let capped = base.min(cfg.max_delay.as_secs_f64());
    Duration::from_secs_f64((capped * (1.0 - rng * jitter)).max(0.0))
}

/// The delay before the next attempt: the server's, when honoured and usable, else
/// the computed backoff.
pub fn delay_before_retry(
    cfg: &RetryConfig,
    headers: Option<&HeaderMap>,
    attempt: u32,
    rng: f64,
    now: SystemTime,
) -> Duration {
    if cfg.honor_retry_after
        && let Some(d) = headers.and_then(|h| server_delay(h, now, cfg.max_server_delay))
    {
        return d;
    }
    backoff(cfg, attempt, rng)
}
