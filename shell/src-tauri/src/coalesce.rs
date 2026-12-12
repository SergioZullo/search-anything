//! Keeps the tray and the pages from being redrawn for every file indexed.
//!
//! The Rust engine says one `file` for every file, up to 1,000 in a burst, and each one used to post a refresh to the main
//! thread (the tray's items and icon, and a `state` to every window). The status still takes every event, so its counts are
//! exact; only the refresh is spaced out: at most one every `EVERY`, and a refresh that had to wait is owed, so the last state
//! always lands. At most one timer is ever waiting (`waiting`): never a queue, and no thread per event.

use std::time::{Duration, Instant};

/// The least time between two refreshes caused by `file` events.
pub const EVERY: Duration = Duration::from_millis(250);

/// What to do about one event.
#[derive(Debug, PartialEq, Eq)]
pub enum Ask {
    /// Refresh now.
    Now,
    /// Refresh after this long: the caller starts the one timer, and calls `fire` when it ends.
    Wait(Duration),
    /// A timer is already owed one: nothing to do.
    Waiting,
}

#[derive(Default)]
pub struct Gate {
    last: Option<Instant>,
    waiting: bool,
}

impl Gate {
    /// An event arrived. `urgent` ones (everything that is not a `file`: they end or change a phase, and pages switch views
    /// on them) always refresh at once.
    pub fn ask(&mut self, now: Instant, urgent: bool) -> Ask {
        if urgent {
            self.last = Some(now);
            return Ask::Now;
        }
        if self.waiting {
            return Ask::Waiting;
        }
        match self.last.map(|last| now.saturating_duration_since(last)) {
            Some(since) if since < EVERY => {
                self.waiting = true;
                Ask::Wait(EVERY - since)
            }
            _ => {
                self.last = Some(now);
                Ask::Now
            }
        }
    }

    /// The timer ended: its refresh is being done now.
    pub fn fire(&mut self, now: Instant) {
        self.waiting = false;
        self.last = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays events at the given times (ms from a start) through a gate, doing what the shell does with each answer: the
    /// timer of a `Wait` ends on time. Returns the times of every refresh.
    fn play(events: &[(u64, bool)]) -> Vec<u64> {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut gate = Gate::default();
        let (mut refreshes, mut timer): (Vec<u64>, Option<u64>) = (Vec::new(), None);
        for &(ms, urgent) in events {
            if let Some(due) = timer.filter(|due| *due <= ms) {
                gate.fire(at(due));
                refreshes.push(due);
                timer = None;
            }
            match gate.ask(at(ms), urgent) {
                Ask::Now => refreshes.push(ms),
                Ask::Wait(wait) => {
                    assert!(timer.is_none(), "a second timer");
                    timer = Some(ms + u64::try_from(wait.as_millis()).unwrap());
                }
                Ask::Waiting => assert!(timer.is_some(), "waiting with no timer"),
            }
        }
        if let Some(due) = timer {
            gate.fire(at(due));
            refreshes.push(due);
        }
        refreshes
    }

    #[test]
    fn a_burst_of_a_thousand_files_refreshes_a_few_times_and_the_last_state_lands() {
        // A thousand files in 300 ms: the first refreshes at once, the rest wait for the one timer.
        let events: Vec<(u64, bool)> = (0..1000).map(|file| (file * 3 / 10, false)).collect();
        let refreshes = play(&events);
        assert!(refreshes.len() <= 3, "{refreshes:?}");
        let last_event = events.last().map(|event| event.0).unwrap_or(0);
        assert!(refreshes.last().is_some_and(|last| *last >= last_event), "the last count was never shown: {refreshes:?}");
    }

    #[test]
    fn a_long_run_of_files_refreshes_at_most_every_250_ms() {
        let events: Vec<(u64, bool)> = (0..20_000).map(|file| (file / 10, false)).collect();   // 10 a millisecond for 2 s
        let refreshes = play(&events);
        assert!(refreshes.windows(2).all(|pair| pair[1] - pair[0] >= 250), "{refreshes:?}");
        assert!(refreshes.len() <= 9, "{refreshes:?}");
    }

    #[test]
    fn a_phase_event_refreshes_at_once_even_inside_a_burst() {
        let refreshes = play(&[(0, false), (10, false), (20, true), (30, false)]);
        assert!(refreshes.contains(&20), "{refreshes:?}");
    }

    #[test]
    fn one_file_after_a_quiet_time_refreshes_at_once() {
        assert_eq!(play(&[(0, false), (5000, false)]), vec![0, 5000]);
    }
}
