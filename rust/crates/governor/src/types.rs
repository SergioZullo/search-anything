//! What the governor is told (readings), what it answers (decisions) and why, in words the window can show.

use std::fmt;
use std::time::Duration;

/// How hot the Mac says it is (NSProcessInfo.thermalState).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    Nominal,
    Fair,
    Serious,
    Critical,
}

/// The system's memory pressure level (kern.memorystatus_vm_pressure_level: 1, 2, 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

/// Where the power comes from. A Mac with no battery is `Ac`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    /// `percent` is None when the battery is there but its charge could not be read.
    Battery {
        percent: Option<u8>,
    },
}

/// One thing the governor reads, for saying which one could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Footprint,
    Thermal,
    LowPower,
    Power,
    Pressure,
    Idle,
    Clock,
}

impl Reading {
    const ALL: [Reading; 7] = [
        Reading::Footprint,
        Reading::Thermal,
        Reading::LowPower,
        Reading::Power,
        Reading::Pressure,
        Reading::Idle,
        Reading::Clock,
    ];

    fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// What the person would call it.
    pub fn words(self) -> &'static str {
        match self {
            Reading::Footprint => "memory use",
            Reading::Thermal => "temperature",
            Reading::LowPower => "Low Power Mode",
            Reading::Power => "power source",
            Reading::Pressure => "memory pressure",
            Reading::Idle => "keyboard and mouse use",
            Reading::Clock => "the time of day",
        }
    }
}

/// A set of readings that failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Missing(u8);

impl Missing {
    pub(crate) fn add(&mut self, reading: Reading) {
        self.0 |= reading.bit();
    }

    pub fn contains(self, reading: Reading) -> bool {
        self.0 & reading.bit() != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Reading> {
        Reading::ALL.into_iter().filter(move |r| self.contains(*r))
    }
}

/// Everything the governor looks at, read by the caller (see `System`) so the rules need no system calls. `None`
/// means the reading failed; the governor then does the cautious thing and says so (`Governor::unreadable`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Readings {
    /// The process's own footprint (phys_footprint), in bytes.
    pub footprint_bytes: Option<u64>,
    pub thermal: Option<Thermal>,
    pub low_power: Option<bool>,
    pub power: Option<PowerSource>,
    pub pressure: Option<Pressure>,
    /// Time since the last keyboard or mouse event. Only read when the "person active" rule is on.
    pub idle: Option<Duration>,
    /// Minutes since local midnight, on the computer's clock.
    pub local_minute: Option<u32>,
}

impl Readings {
    /// Everything read and nothing to worry about: cool, on a charger, no pressure, a person away, at noon.
    pub fn all_clear(footprint_bytes: u64) -> Readings {
        Readings {
            footprint_bytes: Some(footprint_bytes),
            thermal: Some(Thermal::Nominal),
            low_power: Some(false),
            power: Some(PowerSource::Ac),
            pressure: Some(Pressure::Normal),
            idle: Some(Duration::from_secs(3600)),
            local_minute: Some(12 * 60),
        }
    }
}

/// What one batch cost, measured by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BatchCost {
    /// The batch from first to last step.
    pub wall: Duration,
    /// How long the model took (`EmbeddedBatch::process_time`, which includes the wait for the graphics chip). This
    /// is what the share is measured on.
    pub process_time: Duration,
    pub tokens: u32,
}

/// Why the governor said Rest, Wait, Restart or Stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Resting so the graphics chip works only its share of the time.
    GraphicsShare,
    /// The system is short of memory: slowing down.
    MemoryPressure,
    /// The system is very short of memory: stopped until it eases.
    MemoryPressureCritical,
    LowPowerMode,
    OnBattery,
    /// On battery below the chosen charge.
    BatteryLow {
        percent: u8,
        min: u8,
    },
    /// The Mac is hot (serious or critical).
    Hot,
    OutsideHours,
    /// This process went over its memory limit.
    OverMemoryLimit,
    /// A fresh process went over the limit too before getting through enough files. Starting another would loop.
    RestartLoop,
    /// A reading that has to be known could not be read.
    Unreadable(Reading),
}

impl fmt::Display for Why {
    /// Short, naming what the person sees.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Why::GraphicsShare => f.write_str("Giving the graphics chip a rest"),
            Why::MemoryPressure => f.write_str("The Mac is short of memory"),
            Why::MemoryPressureCritical => f.write_str("The Mac is very short of memory"),
            Why::LowPowerMode => f.write_str("Low Power Mode is on"),
            Why::OnBattery => f.write_str("On battery"),
            Why::BatteryLow { percent, min } => write!(f, "Battery at {percent}%, below {min}%"),
            Why::Hot => f.write_str("The Mac is hot"),
            Why::OutsideHours => f.write_str("Outside the set hours"),
            Why::OverMemoryLimit => f.write_str("Over the memory limit"),
            Why::RestartLoop => f.write_str(
                "Stopped: the memory limit is too low for this folder. Raise it in Settings",
            ),
            Why::Unreadable(r) => write!(f, "Can't read {}", r.words()),
        }
    }
}

/// The answer to "may I work on a batch now?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Work: at most `max_tokens_in_batch` tokens in the batch, on `threads` processor threads. A single text longer
    /// than that is run alone as a batch of its own: never split (the vector would change) and never skipped. The
    /// batch then costs more than asked; `after_batch` takes its real `tokens` and time, so the size follows the
    /// speed it showed.
    Go {
        max_tokens_in_batch: u32,
        threads: u32,
    },
    /// Sleep `duration`, then ask again. Short.
    Rest { duration: Duration, why: Why },
    /// Don't work now. Ask again after `recheck` (the reason may have gone sooner than anyone can say). The caller
    /// may let go of memory it can get back (the encoder) while it waits long.
    Wait { recheck: Duration, why: Why },
    /// Over the memory limit. Finish the file that is open (batches of at most `finish_with_tokens`; no rests are
    /// asked for meanwhile), call `file_finished`, then end the process so a fresh one, made with
    /// `Governor::restarted`, goes on.
    Restart { why: Why, finish_with_tokens: u32 },
    /// Don't work, and don't start another process: it would only loop. The caller says why (`Why::RestartLoop`) and
    /// waits for the person to change the limit. Sticky: every later question gets the same answer.
    Stop { why: Why },
}

/// What kind of work the next batch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// A file the person just added or changed. They are waiting for it to be findable, and it is a few files, so
    /// it passes the gates for hours, Low Power Mode and battery, at the Quiet share or less, within a budget
    /// (`FRESH_BUDGET`). It never passes the memory limit, critical memory pressure or heat.
    Fresh,
    /// The first reading of a folder, and re-reads after a settings change: all the gates apply.
    Backlog,
}
