//! Retry policy for rate limits, matching twilio-node 6.4.0's opt-in `autoRetry`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::error::Error;

/// The future returned by an injected sleeper.
pub type SleepFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

type RandomFn = Arc<dyn Fn() -> f64 + Send + Sync>;
type SleepFn = Arc<dyn Fn(Duration) -> SleepFuture + Send + Sync>;

/// When and how long to wait before sending a request again.
///
/// [`RetryPolicy::none`] (the default) sends exactly one attempt, which is what twilio-node does
/// unless `autoRetry` is set. [`RetryPolicy::twilio_node`] reproduces `autoRetry`: only HTTP 429
/// is retried, at most 3 times, with full jitter: retry `n` (1-based) waits
/// `floor(min(max_delay, initial_delay * 2^n) * random())`, so at most 200, 400 and 800 ms.
/// Network errors and 5xx are never retried (`retry_on_connect_error` is the one opt-in), because
/// repeating a `calls.create` that may have been processed would place a second, billable call.
///
/// The random source and the sleeper are injectable for tests. The timeout applies per attempt.
#[derive(Clone)]
pub struct RetryPolicy {
    max_retries: u32,
    initial_delay: Duration,
    max_delay: Duration,
    honor_retry_after: bool,
    retry_on_connect_error: bool,
    random: RandomFn,
    sleeper: Option<SleepFn>,
}

impl fmt::Debug for RetryPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryPolicy")
            .field("max_retries", &self.max_retries)
            .field("initial_delay", &self.initial_delay)
            .field("max_delay", &self.max_delay)
            .field("honor_retry_after", &self.honor_retry_after)
            .field("retry_on_connect_error", &self.retry_on_connect_error)
            .finish_non_exhaustive()
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::none()
    }
}

impl RetryPolicy {
    /// Never retry: exactly one attempt.
    pub fn none() -> Self {
        RetryPolicy {
            max_retries: 0,
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(3000),
            honor_retry_after: false,
            retry_on_connect_error: false,
            random: Arc::new(default_random),
            sleeper: None,
        }
    }

    /// twilio-node's `autoRetry`: 429 only, 3 retries, 100 ms base, 3000 ms cap, full jitter,
    /// `Retry-After` ignored.
    pub fn twilio_node() -> Self {
        RetryPolicy {
            max_retries: 3,
            ..Self::none()
        }
    }

    /// How many times to retry after the first attempt (0 means one attempt in total; unlike
    /// node, where an explicit 0 turns into 3).
    #[must_use]
    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = n;
        self
    }

    /// The base of the exponential delay (default 100 ms).
    #[must_use]
    pub fn initial_delay(mut self, d: Duration) -> Self {
        self.initial_delay = d;
        self
    }

    /// The cap of the exponential delay (default 3000 ms).
    #[must_use]
    pub fn max_delay(mut self, d: Duration) -> Self {
        self.max_delay = d;
        self
    }

    /// Wait for a numeric `Retry-After` (seconds) instead of the jittered delay, capped at
    /// `max_delay`. Off by default, like node.
    #[must_use]
    pub fn honor_retry_after(mut self, yes: bool) -> Self {
        self.honor_retry_after = yes;
        self
    }

    /// Also retry when the connection could not be established (the request never reached
    /// Twilio). Off by default.
    #[must_use]
    pub fn retry_on_connect_error(mut self, yes: bool) -> Self {
        self.retry_on_connect_error = yes;
        self
    }

    /// Inject the random source: a function returning a value in `[0, 1)`.
    #[must_use]
    pub fn with_random(mut self, f: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        self.random = Arc::new(f);
        self
    }

    /// Inject the clock: replace `tokio::time::sleep` (for example with a recorder that returns
    /// immediately).
    #[must_use]
    pub fn with_sleeper<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.sleeper = Some(Arc::new(move |d| Box::pin(f(d))));
        self
    }

    /// The configured number of retries.
    pub fn retries(&self) -> u32 {
        self.max_retries
    }

    /// The delay before retry number `retry` (1-based):
    /// `floor(min(max_delay, initial_delay * 2^retry) * random())` in whole milliseconds, or
    /// the capped `Retry-After` when that is honoured and given.
    pub fn delay_for(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        if self.honor_retry_after
            && let Some(after) = retry_after
        {
            return after.min(self.max_delay);
        }
        let factor = 1u128 << retry.min(40);
        let ceiling = self
            .initial_delay
            .as_millis()
            .saturating_mul(factor)
            .min(self.max_delay.as_millis());
        let r = (self.random)().clamp(0.0, 1.0 - f64::EPSILON);
        Duration::from_millis((ceiling as f64 * r).floor() as u64)
    }

    /// Whether `err` is worth another attempt under this policy.
    pub(crate) fn should_retry(&self, err: &Error) -> bool {
        match err {
            Error::Api(api) => api.is_rate_limited(),
            Error::Http(e) => self.retry_on_connect_error && e.is_connect(),
            _ => false,
        }
    }

    /// Wait the way the client does: through the injected sleeper, else `tokio::time::sleep`
    /// (which a test can run on paused time).
    pub async fn sleep(&self, d: Duration) {
        match &self.sleeper {
            Some(s) => s(d).await,
            None => tokio::time::sleep(d).await,
        }
    }
}

/// A small xorshift generator seeded from the clock and a counter. Jitter only, not for secrets.
fn default_random() -> f64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        x = nanos | 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Ordering::Relaxed);
    (x >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_bounds_follow_node_formula() {
        let max_random = RetryPolicy::twilio_node().with_random(|| 0.999_999);
        assert_eq!(max_random.delay_for(1, None), Duration::from_millis(199));
        assert_eq!(max_random.delay_for(2, None), Duration::from_millis(399));
        assert_eq!(max_random.delay_for(3, None), Duration::from_millis(799));
        assert_eq!(max_random.delay_for(10, None), Duration::from_millis(2999));
        let half = RetryPolicy::twilio_node().with_random(|| 0.5);
        assert_eq!(half.delay_for(1, None), Duration::from_millis(100));
        assert_eq!(half.delay_for(3, None), Duration::from_millis(400));
        let zero = RetryPolicy::twilio_node().with_random(|| 0.0);
        assert_eq!(zero.delay_for(2, None), Duration::ZERO);
    }

    #[test]
    fn huge_retry_numbers_do_not_overflow() {
        let p = RetryPolicy::twilio_node().with_random(|| 0.5);
        assert_eq!(p.delay_for(u32::MAX, None), Duration::from_millis(1500));
    }

    #[test]
    fn retry_after_is_ignored_unless_honoured() {
        let secs = Some(Duration::from_secs(2));
        let p = RetryPolicy::twilio_node().with_random(|| 0.5);
        assert_eq!(p.delay_for(1, secs), Duration::from_millis(100));
        let p = p.honor_retry_after(true);
        assert_eq!(p.delay_for(1, secs), Duration::from_secs(2));
        assert_eq!(
            p.delay_for(1, Some(Duration::from_secs(60))),
            Duration::from_millis(3000)
        );
        assert_eq!(p.delay_for(1, None), Duration::from_millis(100));
    }

    #[test]
    fn default_random_is_in_unit_interval() {
        for _ in 0..1000 {
            let r = default_random();
            assert!((0.0..1.0).contains(&r));
        }
    }

    #[test]
    fn none_means_zero_retries() {
        assert_eq!(RetryPolicy::none().retries(), 0);
        assert_eq!(RetryPolicy::default().retries(), 0);
        assert_eq!(RetryPolicy::twilio_node().retries(), 3);
    }
}
