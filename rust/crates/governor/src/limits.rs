//! What the person (or the settings) may choose, with defaults and allowed ranges. A value outside its range is
//! brought to the nearest end and reported (`Limits::clamped`); nothing is changed without a note.

use crate::hours::Hours;
use serde::{Deserialize, Serialize};
use std::fmt;

/// The share of time the graphics chip may work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GraphicsShare {
    Quiet,
    Balanced,
    Full,
}

impl GraphicsShare {
    /// 0.25, 0.5, 1.0.
    pub fn fraction(self) -> f64 {
        match self {
            GraphicsShare::Quiet => 0.25,
            GraphicsShare::Balanced => 0.5,
            GraphicsShare::Full => 1.0,
        }
    }
}

/// Lowest memory limit allowed, MB. The text model peaked at 252 MB at a context of 2048 (docs/BASELINE.md, measured
/// 2026-12-11); the index's writer and the queues need room beside it, so below 300 the model could not run.
pub const MIN_MEMORY_MB: u32 = 300;
/// Highest memory limit allowed, MB. Proposed: past 4 GB indexing would be weighing on the computer, which is what
/// the limit is for.
pub const MAX_MEMORY_MB: u32 = 4096;
/// Highest "stop below this charge", percent. Past it, indexing would hardly ever run on battery.
pub const MAX_MIN_BATTERY: u8 = 95;

/// The limits. Field names are the settings file's (camelCase), as the shell's `Settings` keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    /// Memory the indexing process may hold (its footprint), MB. Default 400, 300 to 4096.
    pub memory_mb: u32,
    /// Processor threads. Default 2, 1 to the number of performance cores.
    pub threads: u32,
    /// Default Balanced.
    pub share: GraphicsShare,
    /// Index on battery too. Default yes (the Mac app's default).
    pub index_on_battery: bool,
    /// On battery, wait below this charge, percent. Default 20, 0 (never) to 95. New: the Mac app has none.
    pub min_battery_percent: u8,
    /// Only between `index_hours`. Default off.
    pub index_hours_on: bool,
    /// Default 01:00-07:00. Numbers past a day wrap, as Swift's do.
    pub index_hours: Hours,
    /// Wait while Low Power Mode is on. Default yes.
    pub pause_on_low_power: bool,
    /// While a key or the mouse was used in the last 2 seconds, use the Quiet share. Default off.
    pub quiet_when_person_active: bool,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            memory_mb: 400,
            threads: 2,
            share: GraphicsShare::Balanced,
            index_on_battery: true,
            min_battery_percent: 20,
            index_hours_on: false,
            index_hours: Hours::NIGHT,
            pause_on_low_power: true,
            quiet_when_person_active: false,
        }
    }
}

/// One value that was changed to fit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clamp {
    pub field: &'static str,
    pub given: u64,
    pub used: u64,
    pub why: &'static str,
}

impl fmt::Display for Clamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} is not allowed ({}); using {}",
            self.field, self.given, self.why, self.used
        )
    }
}

/// Limits that fit, and what was changed to make them.
#[derive(Clone, Debug, PartialEq)]
pub struct Clamped {
    pub limits: Limits,
    pub changes: Vec<Clamp>,
}

impl Limits {
    /// Brings every value into its range. `perf_cores` is this computer's number of performance cores
    /// (`System::perf_cores`), the most threads allowed.
    pub fn clamped(self, perf_cores: u32) -> Clamped {
        let mut out = self;
        let mut changes = Vec::new();
        let cores = perf_cores.max(1);
        let mut fit =
            |field: &'static str, given: u32, lo: u32, hi: u32, why: &'static str| -> u32 {
                let used = given.clamp(lo, hi);
                if used != given {
                    changes.push(Clamp {
                        field,
                        given: given.into(),
                        used: used.into(),
                        why,
                    });
                }
                used
            };
        out.memory_mb = fit(
            "memoryMb",
            self.memory_mb,
            MIN_MEMORY_MB,
            MAX_MEMORY_MB,
            "300 to 4096 MB",
        );
        out.threads = fit(
            "threads",
            self.threads,
            1,
            cores,
            "1 to the number of performance cores",
        );
        out.min_battery_percent = fit(
            "minBatteryPercent",
            self.min_battery_percent.into(),
            0,
            MAX_MIN_BATTERY.into(),
            "0 to 95",
        ) as u8;
        for (field, given, slot) in [
            (
                "indexHours.start",
                self.index_hours.start,
                &mut out.index_hours.start,
            ),
            (
                "indexHours.end",
                self.index_hours.end,
                &mut out.index_hours.end,
            ),
        ] {
            // Not clamped but wrapped, as Swift's `IndexHours.init` does: 25:00 is 01:00.
            *slot = given % 1440;
            if *slot != given {
                changes.push(Clamp {
                    field,
                    given: given.into(),
                    used: (*slot).into(),
                    why: "wrapped into one day",
                });
            }
        }
        Clamped {
            limits: out,
            changes,
        }
    }

    pub fn memory_bytes(&self) -> u64 {
        u64::from(self.memory_mb) * 1024 * 1024
    }
}
