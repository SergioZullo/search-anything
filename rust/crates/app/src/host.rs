//! The computer as the indexer sees it: a clock, the governor's readings and sleeping. A trait, so the flow can be
//! run with a clock that is only a number.

use governor::{Decision, Readings, System, Waited};
use std::time::{Duration, Instant};

/// What the rests the governor asked for came to: how long it asked to sleep, and how long the sleeps took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rests {
    /// Rests taken.
    pub count: u64,
    /// The time the governor asked for, all together.
    pub asked: Duration,
    /// The time the sleeps took, all together.
    pub slept: Duration,
    /// The longest a single sleep ran past what was asked.
    pub worst_overshoot: Duration,
}

/// Time, readings and waiting.
pub trait Host {
    /// What the rests came to so far (a host that doesn't measure says nothing).
    fn rests(&self) -> Rests {
        Rests::default()
    }
    /// Time since the program started, monotonic (what the governor is given as `now`).
    fn now(&self) -> Duration;
    /// What the computer says now.
    fn readings(&mut self, with_idle: bool) -> Readings;
    /// Sleeps for a Rest or a Wait, in short steps, looking at `stop`.
    fn wait(&mut self, decision: &Decision, stop: &governor::StopSignal) -> Waited;
    /// Sleeps for `duration`, or until `stop`. For a turn of the service's loop that had nothing to do, so that a loop
    /// that finds nothing never goes round without resting.
    fn pause(&mut self, duration: Duration, stop: &governor::StopSignal) -> Waited;
    /// Performance cores: the most threads allowed.
    fn perf_cores(&mut self) -> u32;
}

/// This computer.
pub struct RealHost {
    start: Instant,
    system: System,
    rests: Rests,
}

impl RealHost {
    /// Starts the clock.
    pub fn new() -> RealHost {
        RealHost {
            start: Instant::now(),
            system: System::new(),
            rests: Rests::default(),
        }
    }
}

impl Default for RealHost {
    fn default() -> Self {
        RealHost::new()
    }
}

impl Host for RealHost {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn readings(&mut self, with_idle: bool) -> Readings {
        self.system.read(with_idle)
    }

    fn rests(&self) -> Rests {
        self.rests
    }

    fn wait(&mut self, decision: &Decision, stop: &governor::StopSignal) -> Waited {
        let began = Instant::now();
        let waited = governor::wait_on(decision, stop);
        if let Decision::Rest { duration, .. } = decision {
            let took = began.elapsed();
            self.rests.count += 1;
            self.rests.asked += *duration;
            self.rests.slept += took;
            self.rests.worst_overshoot = self
                .rests
                .worst_overshoot
                .max(took.saturating_sub(*duration));
        }
        waited
    }

    fn pause(&mut self, duration: Duration, stop: &governor::StopSignal) -> Waited {
        // The reason is never looked at: `wait_on` goes by the time alone.
        governor::wait_on(
            &Decision::Wait {
                recheck: duration,
                why: governor::Why::GraphicsShare,
            },
            stop,
        )
    }

    fn perf_cores(&mut self) -> u32 {
        self.system.perf_cores()
    }
}
