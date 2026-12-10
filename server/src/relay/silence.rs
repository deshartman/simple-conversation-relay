//! `SilenceHandler`: the silence *timer* for one session. It measures silence and reports each breach; it has no wording
//! and never ends the call itself (the session applies the policy). A timer chain rather than a poll: while the caller
//! stays silent, `on_breach(n)` fires every `seconds_threshold` seconds with n = 1, 2, 3, ... until `reset()`,
//! `set_enabled(false)` or `stop()`.
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::AbortHandle;

struct State {
    enabled: bool,
    breach_count: u32,
    /// The pending timer: its epoch (so a stale firing can tell it was replaced) and a handle to cancel it.
    timer: Option<(u64, AbortHandle)>,
    next_epoch: u64,
}

struct Inner {
    threshold: Duration,
    on_breach: Box<dyn Fn(u32) + Send + Sync>,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct SilenceHandler(Arc<Inner>);

impl SilenceHandler {
    pub fn new(enabled: bool, seconds_threshold: f64, on_breach: impl Fn(u32) + Send + Sync + 'static) -> Self {
        // JS `setTimeout` takes a finite number of milliseconds; anything else fires immediately, so clamp rather than panic.
        let threshold = Duration::try_from_secs_f64(seconds_threshold).unwrap_or(Duration::ZERO);
        Self(Arc::new(Inner {
            threshold,
            on_breach: Box::new(on_breach),
            state: Mutex::new(State { enabled, breach_count: 0, timer: None, next_epoch: 0 }),
        }))
    }

    pub fn is_enabled(&self) -> bool {
        self.0.state.lock().unwrap().enabled
    }

    /// True while the clock is counting and no breach has fired since the last reset.
    pub fn is_running_without_breach(&self) -> bool {
        let st = self.0.state.lock().unwrap();
        st.timer.is_some() && st.breach_count == 0
    }

    /// Start (or restart) the timer. A no-op while disabled.
    pub fn start(&self) {
        self.reset();
        tracing::info!(target: "Silence", "Silence monitor started (enabled={})", self.is_enabled());
    }

    /// Reset the timer on a signal of life. Also restarts the breach count.
    pub fn reset(&self) {
        let mut st = self.0.state.lock().unwrap();
        clear_timer(&mut st);
        st.breach_count = 0;
        if st.enabled {
            schedule_next(&self.0, &mut st);
        }
    }

    /// Enable or disable. Disabling clears the pending timeout. Enabling does NOT start the clock: the caller decides
    /// when (typically on the next signal of life via `reset()`).
    pub fn set_enabled(&self, enabled: bool) {
        let mut st = self.0.state.lock().unwrap();
        if st.enabled == enabled {
            return;
        }
        st.enabled = enabled;
        if !enabled {
            clear_timer(&mut st);
        }
        tracing::info!(target: "Silence", "Silence detection {}", if enabled { "enabled" } else { "disabled" });
    }

    /// Stop monitoring (session end).
    pub fn stop(&self) {
        let mut st = self.0.state.lock().unwrap();
        clear_timer(&mut st);
        st.breach_count = 0;
    }
}

fn clear_timer(st: &mut State) {
    if let Some((_, handle)) = st.timer.take() {
        handle.abort();
    }
}

fn schedule_next(inner: &Arc<Inner>, st: &mut State) {
    let epoch = st.next_epoch;
    st.next_epoch += 1;
    let me = inner.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(me.threshold).await;
        let count = {
            let mut st = me.state.lock().unwrap();
            if st.timer.as_ref().map(|t| t.0) != Some(epoch) {
                return;
            }
            st.timer = None;
            if !st.enabled {
                return;
            }
            st.breach_count += 1;
            st.breach_count
        };
        tracing::info!(target: "Silence", "Silence breach {count} ({}s)", me.threshold.as_secs_f64());
        (me.on_breach)(count);
        // The breach handler may have toggled or stopped the timer.
        let mut st = me.state.lock().unwrap();
        if st.enabled && st.timer.is_none() {
            schedule_next(&me, &mut st);
        }
    });
    st.timer = Some((epoch, task.abort_handle()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn counter() -> (Arc<AtomicU32>, impl Fn(u32) + Send + Sync + 'static) {
        let last = Arc::new(AtomicU32::new(0));
        let l = last.clone();
        (last, move |n| l.store(n, Ordering::SeqCst))
    }

    async fn advance(secs: u64) {
        // Let a freshly spawned timer task reach its sleep before the clock moves.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(secs)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn breaches_repeat_every_threshold_with_a_rising_count() {
        let (last, cb) = counter();
        let h = SilenceHandler::new(true, 2.0, cb);
        h.start();
        advance(2).await;
        assert_eq!(last.load(Ordering::SeqCst), 1);
        advance(2).await;
        assert_eq!(last.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn reset_restarts_the_clock_and_the_count() {
        let (last, cb) = counter();
        let h = SilenceHandler::new(true, 2.0, cb);
        h.start();
        advance(2).await;
        assert_eq!(last.load(Ordering::SeqCst), 1);
        advance(1).await;
        h.reset();
        advance(1).await;
        assert_eq!(last.load(Ordering::SeqCst), 1, "no breach one second after a reset");
        advance(1).await;
        assert_eq!(last.load(Ordering::SeqCst), 1, "the count restarted at 1");
    }

    #[tokio::test(start_paused = true)]
    async fn disabled_and_stopped_timers_stay_quiet_and_enabling_does_not_start_the_clock() {
        let (last, cb) = counter();
        let h = SilenceHandler::new(false, 1.0, cb);
        h.start();
        advance(5).await;
        assert_eq!(last.load(Ordering::SeqCst), 0);
        h.set_enabled(true);
        advance(5).await;
        assert_eq!(last.load(Ordering::SeqCst), 0, "enabling alone does not start the clock");
        h.reset();
        advance(1).await;
        assert_eq!(last.load(Ordering::SeqCst), 1);
        h.set_enabled(false);
        advance(5).await;
        assert_eq!(last.load(Ordering::SeqCst), 1);
        h.set_enabled(true);
        h.reset();
        h.stop();
        advance(5).await;
        assert_eq!(last.load(Ordering::SeqCst), 1);
    }

    /// No TS test: `isRunningWithoutBreach` is exercised through the session's late-`on` case.
    #[tokio::test(start_paused = true)]
    async fn is_running_without_breach_is_true_only_between_a_reset_and_the_first_breach() {
        let (_, cb) = counter();
        let h = SilenceHandler::new(true, 2.0, cb);
        assert!(!h.is_running_without_breach());
        h.reset();
        assert!(h.is_running_without_breach());
        advance(2).await;
        assert!(!h.is_running_without_breach(), "a breach has fired");
        h.reset();
        h.stop();
        assert!(!h.is_running_without_breach());
    }
}
