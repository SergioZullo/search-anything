//! Windows and Linux: NOT DONE. Every reading is None, which the governor treats as unreadable: the footprint
//! gate then waits, so on these systems indexing does not run until real readings are written. That is on purpose:
//! a limit that cannot be checked is not a limit.
//! To do: Windows (GetProcessMemoryInfo PrivateUsage, GetSystemPowerStatus, QueryMemoryResourceNotification),
//! Linux (/proc/self/statm or smaps_rollup, /sys/class/power_supply, /proc/pressure/memory, thermal zones).

use crate::types::{PowerSource, Pressure, Thermal};
use std::io;
use std::time::Duration;

pub fn footprint_bytes() -> Option<u64> {
    None
}
pub fn footprint_of(_pid: u32) -> Option<u64> {
    None
}
pub fn cpu_time_of(_pid: u32) -> Option<Duration> {
    None
}
pub fn thermal() -> Option<Thermal> {
    None
}
pub fn low_power() -> Option<bool> {
    None
}
pub fn power() -> Option<PowerSource> {
    None
}
pub fn pressure() -> Option<Pressure> {
    None
}
pub fn perf_cores() -> Option<u32> {
    None
}
pub fn idle() -> Option<Duration> {
    None
}
pub fn local_minute() -> Option<u32> {
    None
}
pub fn qos(_background: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not done on this system",
    ))
}
pub fn current_qos() -> Option<u32> {
    None
}
pub fn qos_of_new_pthread() -> Option<u32> {
    None
}
