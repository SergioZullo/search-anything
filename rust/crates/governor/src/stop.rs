//! A stop that does not depend on a timer. A rest is one sleep on a condition variable that a stop wakes at once,
//! so there are no wake-ups every 25 ms while waiting, and a stop is not late when the system coalesces timers (in a
//! process at utility priority a 25 ms sleep was measured to last 172 ms; a notified wake-up is not a timer).

use crate::types::Decision;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    /// The time is up (or there was nothing to wait for).
    Done,
    /// The stop was given first.
    Stopped,
}

#[derive(Default)]
struct Inner {
    stopped: Mutex<bool>,
    wake: Condvar,
    /// The same fact as a flag, for code that takes an `&AtomicBool` to cancel by (`outline`'s parser). Set by `stop`
    /// together with `stopped`, never cleared.
    flag: AtomicBool,
}

/// "Stop now", shared between the thread that waits and the one that stops it. Cloning gives another handle to the
/// same signal. Once stopped it stays stopped.
#[derive(Clone, Default)]
pub struct StopSignal {
    inner: Arc<Inner>,
}

impl StopSignal {
    pub fn new() -> StopSignal {
        StopSignal::default()
    }

    /// Stops, and wakes every thread that is waiting on this signal.
    pub fn stop(&self) {
        // A poisoned lock only means a thread panicked while holding it; the flag is a plain bool, still valid.
        let mut stopped = self
            .inner
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *stopped = true;
        self.inner.flag.store(true, Ordering::SeqCst);
        self.inner.wake.notify_all();
    }

    /// A flag that is true once this signal is stopped, for work that is cancelled by an `AtomicBool`. It is the same
    /// stop: it is not a copy that can fall behind.
    pub fn flag(&self) -> &AtomicBool {
        &self.inner.flag
    }

    pub fn is_stopped(&self) -> bool {
        *self
            .inner
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sleeps up to `total` or until stopped, in one wait. Returns whether it was stopped.
    fn sleep(&self, total: Duration) -> Waited {
        let end = Instant::now().checked_add(total);
        let mut stopped = self
            .inner
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if *stopped {
                return Waited::Stopped;
            }
            let left = match end {
                Some(end) => end.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                return Waited::Done;
            }
            // Spurious wake-ups and a timeout that came a little early go round again with what is left.
            stopped = match self.inner.wake.wait_timeout(stopped, left) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

/// Sleeps for a Rest or Wait: once, for the whole time, until a stop wakes it. Go, Restart and Stop have nothing to
/// sleep on and return `Done` at once. A stop that was already given is seen before sleeping.
pub fn wait_on(decision: &Decision, stop: &StopSignal) -> Waited {
    match decision {
        Decision::Rest { duration, .. } => stop.sleep(*duration),
        Decision::Wait { recheck, .. } => stop.sleep(*recheck),
        Decision::Go { .. } | Decision::Restart { .. } | Decision::Stop { .. } => Waited::Done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_follows_the_stop_and_never_goes_back() {
        let signal = StopSignal::new();
        let flag = signal.flag();
        assert!(!flag.load(Ordering::SeqCst));
        signal.clone().stop();
        assert!(flag.load(Ordering::SeqCst), "a clone's stop is this one's");
        assert!(signal.is_stopped());
    }
}
