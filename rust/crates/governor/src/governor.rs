//! The rules. No clock, no sleeping, no system calls: the caller passes in what it read and what time it is (any
//! monotonic `Duration`), so every rule can be tested with a clock that is only a number.

use crate::limits::{GraphicsShare, Limits};
use crate::types::*;
use std::time::Duration;

/// A fresh process that goes over the memory limit before finishing this many files is not asked to restart again:
/// a restart would only load the same model and go over again. Proposed, not measured: the model alone peaks at
/// 252 MB (docs/BASELINE.md), so a process that cannot get through ten files under 300 MB or more has a limit that
/// is too low for this folder, not a leak that a fresh start would cure.
pub const MIN_FILES_BEFORE_RESTART: u32 = 10;

/// The longest single rest asked for. Longer debts are carried over and asked for in pieces, so a stop is seen
/// between them and the window can show a moving state.
pub const MAX_REST: Duration = Duration::from_secs(10);
/// The most rest that can be owed at once, whatever one batch cost. Past it the rest is forgiven: a batch that
/// took 10 s on a Quiet share would owe 30 s, and nothing longer is believable from a batch of 256 to 2048 tokens.
pub const MAX_DEBT: Duration = Duration::from_secs(30);
/// Process time that Fresh work may use through closed gates in any rolling hour.
pub const FRESH_BUDGET: Duration = Duration::from_secs(120);
/// Added before a batch while the system's memory pressure is at warning (once per batch).
pub const PRESSURE_REST: Duration = Duration::from_secs(2);
/// The most rest already taken (time slept past a rest, or spent between batches) that is carried to later batches.
/// Timers are coalesced and a sleep ends late: measured on this Mac, in a process at utility priority a 25 ms sleep
/// lasted 172 ms. That idle time is rest the graphics chip has had; without the credit a Balanced run was busy 25% of
/// the time instead of 50%.
pub const MAX_CREDIT: Duration = Duration::from_millis(250);
/// The least time between two batches, whatever the credit: the screen gets its turn. (A rest owed that is shorter
/// than this is asked for as owed.)
pub const MIN_GAP: Duration = Duration::from_millis(10);

/// How long to wait before asking again, per reason. Asking is cheap (readings are cached by `System`), and a
/// reason can go away sooner than any estimate.
const RECHECK_HOURS: Duration = Duration::from_secs(60); // also bounds the error over a clock change (an hour)
const RECHECK_HEAT: Duration = Duration::from_secs(10);
const RECHECK_POWER: Duration = Duration::from_secs(15);
const RECHECK_MEMORY: Duration = Duration::from_secs(5);

/// The most threads when the caller does not give the performance cores (`Governor::new`). Proposed: the Macs this runs
/// on have 4 to 12 of them, and a limit of 8 is the most that would not weigh on the computer.
pub const THREADS_WHEN_CORES_UNKNOWN: u32 = 8;

/// A person who used the keyboard or mouse this recently is at the computer.
const ACTIVE_WITHIN: Duration = Duration::from_secs(2);

/// Batch size: bounds, where it starts, and the grid it moves on.
pub const MIN_BATCH_TOKENS: u32 = 256;
pub const MAX_BATCH_TOKENS: u32 = 2048;
const START_BATCH_TOKENS: u32 = 512;
const BATCH_GRID: u32 = 64;
/// A batch is about this long, so a frame is never held for long: 125 ms in the middle of the proposed 100 to
/// 150 ms. Full may hold the chip longer (the person asked for full speed).
const TARGET_QUIET: f64 = 0.125;
const TARGET_FULL: f64 = 0.250;
/// The size only changes when the size that would fit differs by more than this, and then at most by half or double
/// at a time: a noisy chip makes no flicker, a changed one is followed in a few batches.
const DEADBAND: f64 = 0.20;
/// How much of the newest speed measurement is kept in the running average.
const SPEED_WEIGHT: f64 = 0.3;

/// What a question is about: a batch for the encoder, or files to read and cut.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Batch,
    Words,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Fresh,
    AfterRestart,
}

pub struct Governor {
    limits: Limits,
    start: Start,
    files_finished: u32,
    words_finished: u32,
    /// Set after a batch that left the process over its limit.
    over_limit: bool,
    stopped: bool,
    /// The time the graphics chip may work again. Absolute, so any waiting pays the debt by itself.
    gpu_ready_at: Duration,
    pressure_rested: bool,
    batch_tokens: u32,
    tokens_per_second: Option<f64>,
    missing: Missing,
    /// The batch just allowed is Fresh work let through a closed gate.
    bypassed: bool,
    /// Process time of such batches, in one-minute buckets of the last hour: (minute number, time).
    fresh_used: [(u64, Duration); 60],
    /// A `Go` was answered and not yet reported with `after_batch`: whether it was Fresh work let through a gate.
    go_open: Option<bool>,
    /// How many such `Go`s were never reported.
    unfinished: u32,
    /// Rest already taken and not yet counted against a debt, at most `MAX_CREDIT`.
    credit: Duration,
    /// A batch was charged a rest and nothing has been answered since the debt ran out.
    debt_open: bool,
    /// A gate was closed since the last batch: the time since then is waiting, not rest.
    waited: bool,
}

impl Governor {
    /// For the first process of a run. `limits` should come from `Limits::clamped`; what is still out of range is
    /// brought in without a report here.
    pub fn new(limits: Limits) -> Governor {
        Governor::make(limits, Start::Fresh, THREADS_WHEN_CORES_UNKNOWN)
    }

    /// Like [`Governor::new`], with the thread limit capped at this computer's performance cores (`System::perf_cores`).
    pub fn with_perf_cores(limits: Limits, perf_cores: u32) -> Governor {
        Governor::make(limits, Start::Fresh, perf_cores)
    }

    /// Like [`Governor::restarted`], with the thread limit capped at this computer's performance cores.
    pub fn restarted_with_perf_cores(limits: Limits, perf_cores: u32) -> Governor {
        Governor::make(limits, Start::AfterRestart, perf_cores)
    }

    /// How many batches were allowed (`Go`) and never reported with `after_batch`. Each was charged the target time of
    /// a batch, so a caller that loses its reports slows down instead of running free.
    pub fn unfinished_batches(&self) -> u32 {
        self.unfinished
    }

    /// For a process that was started because the one before it went over the memory limit (the caller tells it,
    /// for example with a flag). If this one also goes over before `MIN_FILES_BEFORE_RESTART` files, the answer is
    /// `Stop`, not another `Restart`.
    pub fn restarted(limits: Limits) -> Governor {
        Governor::make(limits, Start::AfterRestart, THREADS_WHEN_CORES_UNKNOWN)
    }

    fn make(limits: Limits, start: Start, perf_cores: u32) -> Governor {
        Governor {
            limits: limits.clamped(perf_cores).limits,
            start,
            files_finished: 0,
            words_finished: 0,
            over_limit: false,
            stopped: false,
            gpu_ready_at: Duration::ZERO,
            pressure_rested: false,
            batch_tokens: START_BATCH_TOKENS,
            tokens_per_second: None,
            missing: Missing::default(),
            bypassed: false,
            fresh_used: [(u64::MAX, Duration::ZERO); 60],
            go_open: None,
            unfinished: 0,
            credit: Duration::ZERO,
            debt_open: false,
            waited: false,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Which readings failed at the last `before_batch`: the window can say "can't read the battery, going slower".
    pub fn unreadable(&self) -> Missing {
        self.missing
    }

    /// One file is finished (all its batches). Counted for the restart-loop rule.
    pub fn file_finished(&mut self) {
        self.files_finished = self.files_finished.saturating_add(1);
    }

    /// Files whose words were committed: counted for the restart-loop rule, but only where the memory limit is met while
    /// reading words (`before_words`). A restart can't cure the limit if it is met with the encoder loaded and no
    /// vector committed, however many files' words were, so the encoder's gates count `file_finished` alone.
    pub fn words_committed(&mut self, files: usize) {
        self.words_finished = self
            .words_finished
            .saturating_add(u32::try_from(files).unwrap_or(u32::MAX));
    }

    /// May a batch run now? Asked before every batch; nothing else decides. Gates come in this order, the first that
    /// applies is the answer: memory limit, hours, memory pressure, heat, Low Power Mode, battery, the graphics
    /// share, then the pressure rest. `Work::Fresh` passes hours, Low Power Mode and battery (see `Work`).
    pub fn before_batch(&mut self, readings: &Readings, now: Duration, work: Work) -> Decision {
        self.before(readings, now, work, Asked::Batch)
    }

    /// May files be read and cut now? For the stage of indexing that makes words searchable and needs no model, so it
    /// takes no share of the graphics chip: the gates are the same (memory limit, hours, memory pressure, heat, Low Power
    /// Mode, battery; `Work::Fresh` passes the soft ones while the hour's budget lasts, a budget that only batches spend)
    /// and the answer is `Go` with the thread limit, never a rest. Nothing is reported back: there is no `after_batch` for
    /// it, and it leaves the debt and the batch size of the encoder's batches as they are.
    pub fn before_words(&mut self, readings: &Readings, now: Duration, work: Work) -> Decision {
        self.before(readings, now, work, Asked::Words)
    }

    fn before(&mut self, readings: &Readings, now: Duration, work: Work, asked: Asked) -> Decision {
        let decision = self.decide(readings, now, work, asked);
        if matches!(decision, Decision::Wait { .. }) {
            // Waiting for hours, heat or power is not rest taken in place of a debt: no credit comes from it, and
            // credit from before it is let go.
            self.waited = true;
            self.credit = Duration::ZERO;
        }
        decision
    }

    fn decide(&mut self, readings: &Readings, now: Duration, work: Work, asked: Asked) -> Decision {
        self.missing = Missing::default();
        // A batch that was allowed and never reported is charged when the next batch is asked for, not when words are.
        if asked == Asked::Batch
            && let Some(bypassed) = self.go_open.take()
        {
            // The caller never said how the last batch went: it is charged the time a batch is aimed at.
            self.unfinished = self.unfinished.saturating_add(1);
            let target = Duration::from_secs_f64(self.target_seconds());
            self.bypassed = bypassed;
            self.charge(target, readings, now);
        }
        if asked == Asked::Batch {
            self.bypassed = false;
        }
        if self.stopped {
            return Decision::Stop {
                why: Why::RestartLoop,
            };
        }

        // Memory first: a process over its limit is the one thing that must not go on, and ending it also frees
        // what it holds while the other gates would have it waiting.
        match readings.footprint_bytes {
            Some(bytes) if bytes > self.limits.memory_bytes() => self.over_limit = true,
            Some(_) => {}
            None => {
                self.missing.add(Reading::Footprint);
                if !self.over_limit {
                    return Decision::Wait {
                        recheck: RECHECK_MEMORY,
                        why: Why::Unreadable(Reading::Footprint),
                    };
                }
            }
        }
        if self.over_limit {
            let progress = match asked {
                Asked::Words => self.files_finished.saturating_add(self.words_finished),
                Asked::Batch => self.files_finished,
            };
            if self.start == Start::AfterRestart && progress < MIN_FILES_BEFORE_RESTART {
                self.stopped = true;
                return Decision::Stop {
                    why: Why::RestartLoop,
                };
            }
            return Decision::Restart {
                why: Why::OverMemoryLimit,
                finish_with_tokens: self.batch_tokens,
            };
        }

        // Every gate is looked at, so every unreadable reading is noted. `Backlog` takes the first that is closed, in
        // this order; `Fresh` passes the soft ones (hours, Low Power Mode, battery) and meets the hard ones.
        let hours = self.hours_gate(readings);
        let pressure = self.pressure_gate(readings);
        let heat = Self::heat_gate(readings, &mut self.missing);
        let low_power = self.low_power_gate(readings);
        let battery = self.battery_gate(readings);
        let hard = pressure.or(heat);
        let mut soft = hours.or(low_power).or(battery);
        match work {
            Work::Backlog => {
                if let Some(closed) = hours.or(pressure).or(heat).or(low_power).or(battery) {
                    return closed;
                }
            }
            Work::Fresh => {
                if let Some(closed) = hard {
                    return closed;
                }
                if soft.is_some() && self.fresh_used(now) < FRESH_BUDGET {
                    // Only a batch is charged to the budget: reading words costs no graphics time.
                    self.bypassed = asked == Asked::Batch;
                    soft = None;
                }
                if let Some(closed) = soft {
                    return closed;
                }
            }
        }

        if self.limits.quiet_when_person_active && readings.idle.is_none() {
            self.missing.add(Reading::Idle);
        }

        if asked == Asked::Words {
            return Decision::Go {
                max_tokens_in_batch: self.batch_tokens,
                threads: self.limits.threads,
            };
        }

        // A clock that went back must not leave a debt far in its future: no more is owed than `MAX_DEBT` from now.
        self.gpu_ready_at = self.gpu_ready_at.min(now.saturating_add(MAX_DEBT));
        if now < self.gpu_ready_at {
            return Decision::Rest {
                duration: (self.gpu_ready_at - now).min(MAX_REST),
                why: Why::GraphicsShare,
            };
        }
        // The debt is paid. Whatever time has passed beyond it (a sleep that ended late, files read, a commit) was
        // rest too: it is credited against the next debts. Not after a wait, which is not rest in place of a debt.
        if std::mem::take(&mut self.debt_open) && !self.waited {
            let late = now - self.gpu_ready_at;
            self.credit = self.credit.saturating_add(late).min(MAX_CREDIT);
        }
        self.waited = false;

        if readings.pressure == Some(Pressure::Warning) && !self.pressure_rested {
            self.pressure_rested = true;
            return Decision::Rest {
                duration: PRESSURE_REST,
                why: Why::MemoryPressure,
            };
        }

        self.go_open = Some(self.bypassed);
        Decision::Go {
            max_tokens_in_batch: self.batch_tokens,
            threads: self.limits.threads,
        }
    }

    /// A batch is done: what it cost and what was read now. Sets the rest owed to the graphics chip, notes whether
    /// the process is over its memory limit (the next `before_batch` then says Restart) and steers the batch size.
    pub fn after_batch(&mut self, cost: BatchCost, readings: &Readings, now: Duration) {
        self.pressure_rested = false;
        self.go_open = None;
        if readings
            .footprint_bytes
            .is_some_and(|b| b > self.limits.memory_bytes())
        {
            self.over_limit = true;
        }
        self.charge(cost.process_time, readings, now);
        self.steer(cost);
    }

    /// Charges a batch that took `process_time`: Fresh work let through a gate uses up its budget, and the graphics chip
    /// is owed the rest that keeps it to its share. Every sum saturates: a time can be anything a clock says.
    fn charge(&mut self, process_time: Duration, readings: &Readings, now: Duration) {
        let mut quiet = false;
        if std::mem::take(&mut self.bypassed) {
            let minute = now.as_secs() / 60;
            let slot = &mut self.fresh_used[(minute % 60) as usize];
            if slot.0 != minute {
                *slot = (minute, Duration::ZERO);
            }
            slot.1 = slot.1.saturating_add(process_time);
            quiet = true;
        }
        let share = self.share(readings, quiet);
        if share < 1.0 {
            let factor = (1.0 - share) / share;
            let owed = Duration::try_from_secs_f64(process_time.as_secs_f64() * factor)
                .unwrap_or(MAX_DEBT)
                .min(MAX_DEBT);
            // Credit pays part of it, but two batches are never closer than `MIN_GAP` (or than the debt itself, if
            // that is smaller).
            let rest = owed.saturating_sub(self.credit).max(owed.min(MIN_GAP));
            self.credit = self.credit.saturating_sub(owed - rest);
            self.debt_open = true;
            self.gpu_ready_at = self
                .gpu_ready_at
                .max(now)
                .saturating_add(rest)
                .min(now.saturating_add(MAX_DEBT));
        }
    }

    /// The share now: the chosen one; Quiet while a person is at the keyboard (if that rule is on); halved when
    /// the Mac is fairly warm or a reading that matters could not be read.
    fn share(&self, readings: &Readings, quiet: bool) -> f64 {
        let mut share = self.limits.share.fraction();
        if quiet {
            share = share.min(GraphicsShare::Quiet.fraction());
        }
        if self.limits.quiet_when_person_active
            && readings.idle.is_some_and(|idle| idle < ACTIVE_WITHIN)
        {
            share = share.min(GraphicsShare::Quiet.fraction());
        }
        let unsure = readings.thermal.is_none()
            || readings.pressure.is_none()
            || (self.limits.pause_on_low_power && readings.low_power.is_none())
            || readings.power.is_none()
            || (self.limits.quiet_when_person_active && readings.idle.is_none());
        if readings.thermal == Some(Thermal::Fair) || unsure {
            share *= 0.5;
        }
        share
    }

    /// Process time Fresh work used through closed gates in the last hour.
    fn fresh_used(&self, now: Duration) -> Duration {
        let minute = now.as_secs() / 60;
        self.fresh_used
            .iter()
            .filter(|(m, _)| *m <= minute && minute - *m < 60)
            .map(|(_, t)| *t)
            .fold(Duration::ZERO, Duration::saturating_add)
    }

    fn hours_gate(&mut self, readings: &Readings) -> Option<Decision> {
        if !self.limits.index_hours_on {
            return None;
        }
        match readings.local_minute {
            Some(minute) if self.limits.index_hours.contains(minute) => None,
            Some(_) => Some(Decision::Wait {
                recheck: RECHECK_HOURS,
                why: Why::OutsideHours,
            }),
            None => {
                self.missing.add(Reading::Clock);
                Some(Decision::Wait {
                    recheck: RECHECK_HOURS,
                    why: Why::Unreadable(Reading::Clock),
                })
            }
        }
    }

    fn pressure_gate(&mut self, readings: &Readings) -> Option<Decision> {
        match readings.pressure {
            Some(Pressure::Critical) => Some(Decision::Wait {
                recheck: RECHECK_MEMORY,
                why: Why::MemoryPressureCritical,
            }),
            Some(_) => None,
            None => {
                self.missing.add(Reading::Pressure);
                None
            }
        }
    }

    fn heat_gate(readings: &Readings, missing: &mut Missing) -> Option<Decision> {
        match readings.thermal {
            Some(Thermal::Serious | Thermal::Critical) => Some(Decision::Wait {
                recheck: RECHECK_HEAT,
                why: Why::Hot,
            }),
            Some(_) => None,
            None => {
                missing.add(Reading::Thermal);
                None
            }
        }
    }

    fn low_power_gate(&mut self, readings: &Readings) -> Option<Decision> {
        if !self.limits.pause_on_low_power {
            return None;
        }
        match readings.low_power {
            Some(true) => Some(Decision::Wait {
                recheck: RECHECK_POWER,
                why: Why::LowPowerMode,
            }),
            Some(false) => None,
            None => {
                self.missing.add(Reading::LowPower);
                None
            }
        }
    }

    fn battery_gate(&mut self, readings: &Readings) -> Option<Decision> {
        match readings.power {
            Some(PowerSource::Ac) => None,
            Some(PowerSource::Battery { percent }) => {
                if !self.limits.index_on_battery {
                    return Some(Decision::Wait {
                        recheck: RECHECK_POWER,
                        why: Why::OnBattery,
                    });
                }
                match percent {
                    Some(p) if p < self.limits.min_battery_percent => {
                        let why = Why::BatteryLow {
                            percent: p,
                            min: self.limits.min_battery_percent,
                        };
                        Some(Decision::Wait {
                            recheck: RECHECK_POWER,
                            why,
                        })
                    }
                    Some(_) => None,
                    None => {
                        if self.limits.min_battery_percent > 0 {
                            self.missing.add(Reading::Power);
                        }
                        None
                    }
                }
            }
            None => {
                self.missing.add(Reading::Power);
                // It may be on battery, and the person said not to.
                (!self.limits.index_on_battery).then_some(Decision::Wait {
                    recheck: RECHECK_POWER,
                    why: Why::Unreadable(Reading::Power),
                })
            }
        }
    }

    fn target_seconds(&self) -> f64 {
        if self.limits.share == GraphicsShare::Full {
            TARGET_FULL
        } else {
            TARGET_QUIET
        }
    }

    /// Moves the batch size so a batch tends to its target time.
    fn steer(&mut self, cost: BatchCost) {
        // A batch much smaller than asked for (the last of a file) is mostly fixed cost: not a speed.
        if cost.tokens < self.batch_tokens / 2 || cost.wall.is_zero() {
            return;
        }
        let speed = f64::from(cost.tokens) / cost.wall.as_secs_f64();
        let average = match self.tokens_per_second {
            Some(old) => old * (1.0 - SPEED_WEIGHT) + speed * SPEED_WEIGHT,
            None => speed,
        };
        self.tokens_per_second = Some(average);

        let fit = average * self.target_seconds();
        let current = f64::from(self.batch_tokens);
        if (fit - current).abs() / current <= DEADBAND {
            return;
        }
        let step = fit.clamp(current / 2.0, current * 2.0);
        let on_grid = (step / f64::from(BATCH_GRID)).round() as u32 * BATCH_GRID;
        self.batch_tokens = on_grid.clamp(MIN_BATCH_TOKENS, MAX_BATCH_TOKENS);
    }
}
