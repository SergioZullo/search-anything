//! The thin part that reads this computer. It holds no rules: it fills a `Readings` for the governor, each reading
//! cached for a stated time so that asking before every batch costs next to nothing.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as os;
#[cfg(not(target_os = "macos"))]
mod other;
#[cfg(not(target_os = "macos"))]
use other as os;

use crate::types::{PowerSource, Pressure, Readings, Thermal};
use std::io;
use std::time::{Duration, Instant};

/// How long each reading is kept. The footprint is not cached: it is one cheap call and the memory limit is checked
/// on it after every batch. The others change slowly, or only when a person does something, and a 100 ms batch
/// asked about every one of them would be asking 10 times a second.
pub const TTL_THERMAL_AND_LOW_POWER: Duration = Duration::from_secs(2);
pub const TTL_POWER: Duration = Duration::from_secs(5);
pub const TTL_PRESSURE: Duration = Duration::from_secs(1);
pub const TTL_IDLE: Duration = Duration::from_millis(250);
pub const TTL_CLOCK: Duration = Duration::from_secs(1);

/// A value, when it was read, how long it stays good. A failed read is cached too, so a failing call is not
/// repeated at every batch.
struct Cached<T: Copy> {
    ttl: Duration,
    at: Option<Instant>,
    value: Option<T>,
}

impl<T: Copy> Cached<T> {
    fn new(ttl: Duration) -> Self {
        Cached {
            ttl,
            at: None,
            value: None,
        }
    }

    fn get(&mut self, now: Instant, read: impl FnOnce() -> Option<T>) -> Option<T> {
        match self.at {
            Some(at) if now.saturating_duration_since(at) < self.ttl => self.value,
            _ => {
                self.value = read();
                self.at = Some(now);
                self.value
            }
        }
    }
}

/// Reads this computer.
pub struct System {
    thermal: Cached<Thermal>,
    low_power: Cached<bool>,
    power: Cached<PowerSource>,
    pressure: Cached<Pressure>,
    idle: Cached<Duration>,
    clock: Cached<u32>,
    perf_cores: Option<u32>,
}

impl Default for System {
    fn default() -> System {
        System::new()
    }
}

impl System {
    pub fn new() -> System {
        System {
            thermal: Cached::new(TTL_THERMAL_AND_LOW_POWER),
            low_power: Cached::new(TTL_THERMAL_AND_LOW_POWER),
            power: Cached::new(TTL_POWER),
            pressure: Cached::new(TTL_PRESSURE),
            idle: Cached::new(TTL_IDLE),
            clock: Cached::new(TTL_CLOCK),
            perf_cores: None,
        }
    }

    /// Performance cores: the most processor threads allowed. Falls back to half the logical cores, at least 1,
    /// where the system doesn't say.
    pub fn perf_cores(&mut self) -> u32 {
        *self.perf_cores.get_or_insert_with(|| {
            os::perf_cores()
                .or_else(|| {
                    std::thread::available_parallelism()
                        .ok()
                        .map(|n| (n.get() as u32 / 2).max(1))
                })
                .unwrap_or(1)
        })
    }

    /// The internal battery's charge, percent, on or off a charger. Not cached; for display and checking.
    pub fn battery_percent(&self) -> Option<u8> {
        os::battery_percent()
    }

    /// Everything the governor looks at. `idle` is only read when asked (the "person active" rule is off by
    /// default).
    pub fn read(&mut self, with_idle: bool) -> Readings {
        self.read_at(Instant::now(), with_idle)
    }

    /// As `read`, at a time the caller already has.
    pub fn read_at(&mut self, now: Instant, with_idle: bool) -> Readings {
        Readings {
            footprint_bytes: os::footprint_bytes(),
            thermal: self.thermal.get(now, os::thermal),
            low_power: self.low_power.get(now, os::low_power),
            power: self.power.get(now, os::power),
            pressure: self.pressure.get(now, os::pressure),
            idle: if with_idle {
                self.idle.get(now, os::idle)
            } else {
                None
            },
            local_minute: self.clock.get(now, os::local_minute),
        }
    }

    /// Reads everything again, ignoring what is cached. For the `readings` example and for timing the worst case.
    pub fn read_uncached(&mut self, with_idle: bool) -> Readings {
        *self = System {
            perf_cores: self.perf_cores,
            ..System::new()
        };
        self.read(with_idle)
    }
}

/// How far `lower_priority` goes. Measured on this Mac (M1 Max, 10 cores) with two threads of processor work, alone
/// and against 10 busy ordinary threads in another process (examples/priority.rs, three runs):
///
/// | | alone | against a full load |
/// |---|---|---|
/// | normal | 0.6 s | 0.9 s |
/// | thread, utility | 0.6 s | 1.4 to 2.0 s |
/// | thread, background | 1.0 to 1.2 s | 1.4 to 1.6 s |
/// | whole process, PRIO_DARWIN_BG | 2 to 8 s | 1 to 2% done in 13 s |
///
/// Whole-process background is pinned to the efficiency cores and is starved by a busy computer, and a stop could
/// not be promised within 100 ms under load, so it is not offered. Thread background still gets through. Indexing
/// is mostly waiting for the graphics chip, so a slower processor costs little: the choice is `Thread`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The calling thread: QoS class background. Call it on each worker thread (threads it makes may not inherit
    /// it: see `qos_probe`).
    Thread,
    /// The calling thread: QoS class utility, the milder one.
    ThreadUtility,
}

/// The footprint (phys_footprint) of another process of this user, such as a worker the caller started, in bytes. None
/// when it can't be read: the process has ended, or this system has no reading yet (see `other.rs`). A caller that
/// enforces a memory cap with it must say what None means for it.
pub fn footprint_of(pid: u32) -> Option<u64> {
    os::footprint_of(pid)
}

/// The CPU time (user plus system) another process of this user, such as a worker the caller started, has used so far.
/// None when it can't be read (the process has ended, or this system has no reading yet): a caller that holds a worker to
/// a CPU limit must say what None means for it.
pub fn cpu_time_of(pid: u32) -> Option<Duration> {
    os::cpu_time_of(pid)
}

/// Puts indexing behind the person's work. An error means the system refused; indexing then runs at normal
/// priority, so the caller should say so.
pub fn lower_priority(scope: Scope) -> io::Result<()> {
    match scope {
        Scope::Thread => os::qos(true),
        Scope::ThreadUtility => os::qos(false),
    }
}

/// What a thread's QoS class is (0x09 background, 0x11 utility, 0x15 default, 0x19 user initiated, 0x21 user
/// interactive, 0 unspecified), for the thread that asks. For diagnosing.
pub fn current_qos_class() -> Option<u32> {
    os::current_qos()
}

/// The QoS class of a new plain pthread made by the calling thread, as llama.cpp's threads are. For diagnosing.
pub fn qos_of_new_pthread() -> Option<u32> {
    os::qos_of_new_pthread()
}

/// The idle time for the seconds the system reported. Nothing for a number that is not one.
/// The longest idle time reported.
pub(crate) const MAX_IDLE: Duration = Duration::from_secs(365 * 24 * 3600);

pub(crate) fn idle_from_seconds(secs: f64) -> Option<Duration> {
    // A year is longer than any person's absence that matters: past it the number is a glitch, and a `Duration` can
    // not hold every float.
    (secs.is_finite() && secs >= 0.0)
        .then(|| Duration::from_secs_f64(secs.min(MAX_IDLE.as_secs_f64())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_cached_reading_is_not_read_again_within_its_time() {
        let calls = Cell::new(0);
        let mut c = Cached::new(Duration::from_secs(2));
        let t0 = Instant::now();
        let read = || {
            calls.set(calls.get() + 1);
            Some(7)
        };
        assert_eq!(c.get(t0, read), Some(7));
        assert_eq!(c.get(t0 + Duration::from_millis(1999), read), Some(7));
        assert_eq!(calls.get(), 1);
        assert_eq!(c.get(t0 + Duration::from_secs(2), read), Some(7));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_failed_reading_is_cached_too() {
        let calls = Cell::new(0);
        let mut c: Cached<u8> = Cached::new(Duration::from_secs(1));
        let t0 = Instant::now();
        let read = || {
            calls.set(calls.get() + 1);
            None
        };
        assert_eq!(c.get(t0, read), None);
        assert_eq!(c.get(t0 + Duration::from_millis(10), read), None);
        assert_eq!(calls.get(), 1);
    }

    /// The CPU time is in nanoseconds, not in the kernel's own units: a spin of 300 ms of this thread reads as about that
    /// much (the units differ by a factor of 41.67 on Apple silicon, so a wrong conversion is far outside the bounds).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cpu_time_of_a_process_is_in_real_time() {
        let before = cpu_time_of(std::process::id()).unwrap_or_default();
        let began = Instant::now();
        let mut n = 0u64;
        while began.elapsed() < Duration::from_millis(300) {
            n = std::hint::black_box(n.wrapping_add(1));
        }
        let used = cpu_time_of(std::process::id())
            .unwrap_or_default()
            .saturating_sub(before);
        // Other test threads may use CPU too, so only the lower bound is tight.
        assert!(
            used >= Duration::from_millis(250) && used < Duration::from_secs(30),
            "{used:?}"
        );
        assert_eq!(cpu_time_of(u32::MAX), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_gives_every_reading_but_the_charge_of_a_missing_battery() {
        let mut system = System::new();
        let r = system.read(true);
        assert!(r.footprint_bytes.is_some_and(|b| b > 0));
        assert!(
            r.thermal.is_some()
                && r.low_power.is_some()
                && r.power.is_some()
                && r.pressure.is_some()
        );
        assert!(r.idle.is_some() && r.local_minute.is_some_and(|m| m < 1440));
        assert!(system.perf_cores() >= 1);
    }

    #[test]
    fn an_idle_time_that_is_not_believable_is_capped_or_nothing() {
        assert_eq!(idle_from_seconds(f64::NAN), None);
        assert_eq!(idle_from_seconds(-1.0), None);
        assert_eq!(idle_from_seconds(f64::INFINITY), None);
        assert_eq!(idle_from_seconds(2.5), Some(Duration::from_millis(2500)));
        let huge = idle_from_seconds(1e30).expect("a number is a number");
        assert!(huge <= MAX_IDLE);
    }
}
