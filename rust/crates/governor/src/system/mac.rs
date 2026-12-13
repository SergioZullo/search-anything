//! The Mac's readings. Every `unsafe` block in this crate is in this file. Each reading returns None when the
//! system call fails; nothing here panics.

use crate::types::{PowerSource, Pressure, Thermal};
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::time::Duration;

// ---- the process's own memory ----

/// phys_footprint of this process: what Activity Monitor calls Memory and `footprint` reports. Compressed and
/// swapped pages count, mapped files the system can drop do not. From proc_pid_rusage (libc has its struct, so no
/// layout is counted by hand here).
pub fn footprint_bytes() -> Option<u64> {
    footprint_of(std::process::id())
}

/// phys_footprint of another process of this user (a worker the caller started), by the same call. None when the
/// process is gone (a child that just exited and was reaped) or may not be looked at, and for a number that is no pid.
pub fn footprint_of(pid: u32) -> Option<u64> {
    footprint_of_pid(libc::pid_t::try_from(pid).ok()?)
}

fn footprint_of_pid(pid: libc::pid_t) -> Option<u64> {
    rusage_of(pid).map(|info| info.ri_phys_footprint)
}

/// The CPU time (user and system) a process of this user has used so far. None when the process is gone or may not be
/// looked at. The kernel counts it in mach absolute time units, which are not nanoseconds on Apple silicon, so it is
/// converted with the system's own ratio.
pub fn cpu_time_of(pid: u32) -> Option<std::time::Duration> {
    let info = rusage_of(libc::pid_t::try_from(pid).ok()?)?;
    let ticks = u128::from(info.ri_user_time).saturating_add(u128::from(info.ri_system_time));
    let (numer, denom) = timebase()?;
    let nanos = ticks.saturating_mul(u128::from(numer)) / u128::from(denom);
    Some(std::time::Duration::from_nanos(
        u64::try_from(nanos).unwrap_or(u64::MAX),
    ))
}

/// The layout of mach's `mach_timebase_info_data_t` (two 32-bit integers), declared here because the `libc` crate marks
/// its own copy deprecated.
#[repr(C)]
struct TimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut TimebaseInfo) -> libc::c_int;
}

/// The ratio of mach absolute time units to nanoseconds, as `mach_timebase_info` gives it (never a zero denominator).
fn timebase() -> Option<(u32, u32)> {
    static RATIO: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *RATIO.get_or_init(|| {
        let mut info = TimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid, writable struct with the C layout of mach_timebase_info_data_t, which the call
        // fills in and that is not kept after it; the call takes no other argument and reads no memory of ours.
        let status = unsafe { mach_timebase_info(&raw mut info) };
        (status == 0 && info.denom != 0).then_some((info.numer, info.denom))
    })
}

fn rusage_of(pid: libc::pid_t) -> Option<libc::rusage_info_v4> {
    // SAFETY: `info` is a zeroed rusage_info_v4, which proc_pid_rusage fills for `pid` when it returns 0; the pointer
    // is cast to the `rusage_info_t` (void pointer) the C signature takes, and is not kept after the call. A pid that
    // doesn't exist (or isn't ours to look at) makes the call return -1 and leaves `info` unread.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let out = std::ptr::from_mut(&mut info).cast::<libc::rusage_info_t>();
        (libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, out) == 0).then_some(info)
    }
}

// ---- heat and Low Power Mode (NSProcessInfo, which has a safe wrapper) ----

pub fn thermal() -> Option<Thermal> {
    let state = NSProcessInfo::processInfo().thermalState();
    // NSProcessInfoThermalState is an open set of numbers; a value this code does not know is treated as the worst
    // known one, not as fine.
    Some(if state == NSProcessInfoThermalState::Nominal {
        Thermal::Nominal
    } else if state == NSProcessInfoThermalState::Fair {
        Thermal::Fair
    } else if state == NSProcessInfoThermalState::Serious {
        Thermal::Serious
    } else {
        Thermal::Critical
    })
}

pub fn low_power() -> Option<bool> {
    Some(NSProcessInfo::processInfo().isLowPowerModeEnabled())
}

// ---- power source (IOKit) ----

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> *const c_void;
    fn IOPSCopyPowerSourcesList(blob: *const c_void) -> *const c_void;
    fn IOPSGetPowerSourceDescription(blob: *const c_void, source: *const c_void) -> *const c_void;
    fn IOPSGetProvidingPowerSourceType(blob: *const c_void) -> CFStringRef;
}

/// AC or battery, and the charge. A Mac with no power-source information at all is a desktop: `Ac`, as Swift
/// takes it. Where the providing source can't be told, None.
pub fn power() -> Option<PowerSource> {
    // SAFETY: IOPSCopyPowerSourcesInfo follows the Create rule (we own the returned CFType, or it is null); wrapping
    // it in a CFType releases it when it goes out of scope, and `blob` borrows from it only while `info` lives.
    // IOPSGetProvidingPowerSourceType follows the Get rule: a string owned by `blob`, which we only read inside this
    // function. The list is Create-rule too and is wrapped the same way; each description is a Get-rule dictionary
    // kept alive by the list, read only here.
    unsafe {
        let blob_ref = IOPSCopyPowerSourcesInfo();
        if blob_ref.is_null() {
            return None;
        }
        let info = CFType::wrap_under_create_rule(blob_ref);
        let blob = info.as_CFTypeRef();
        let kind = IOPSGetProvidingPowerSourceType(blob);
        if kind.is_null() {
            return Some(PowerSource::Ac);
        }
        let kind = CFString::wrap_under_get_rule(kind).to_string();
        if kind != "Battery Power" {
            return Some(PowerSource::Ac);
        }
        Some(PowerSource::Battery {
            percent: charge_percent(blob),
        })
    }
}

/// The internal battery's charge whether or not it is the providing source (for showing it, and for the example
/// that compares it with `pmset -g batt`).
pub fn battery_percent() -> Option<u8> {
    // SAFETY: as in `power`: the snapshot is owned (Create rule) and released when `info` drops, after the read.
    unsafe {
        let blob_ref = IOPSCopyPowerSourcesInfo();
        if blob_ref.is_null() {
            return None;
        }
        let info = CFType::wrap_under_create_rule(blob_ref);
        charge_percent(info.as_CFTypeRef())
    }
}

/// SAFETY of callers: `blob` is a live power-sources snapshot.
unsafe fn charge_percent(blob: *const c_void) -> Option<u8> {
    // SAFETY: see `power`: the list is owned here (Create rule) and released on drop; descriptions are borrowed from
    // `blob`, which the caller keeps alive, and only read before this function returns.
    unsafe {
        let list_ref = IOPSCopyPowerSourcesList(blob);
        if list_ref.is_null() {
            return None;
        }
        let list =
            core_foundation::array::CFArray::<CFType>::wrap_under_create_rule(list_ref.cast());
        for source in list.iter() {
            let desc_ref = IOPSGetPowerSourceDescription(blob, source.as_CFTypeRef());
            if desc_ref.is_null() {
                continue;
            }
            let desc: CFDictionary<CFString, CFType> =
                CFDictionary::wrap_under_get_rule(desc_ref.cast());
            let get = |key: &str| {
                desc.find(CFString::new(key))
                    .and_then(|v| v.downcast::<CFNumber>())
                    .and_then(|n| n.to_i64())
            };
            let is_internal = desc
                .find(CFString::new("Type"))
                .and_then(|v| v.downcast::<CFString>())
                .is_some_and(|s| s == "InternalBattery");
            if !is_internal {
                continue;
            }
            let (now, max) = (get("Current Capacity")?, get("Max Capacity")?);
            if max <= 0 {
                return None;
            }
            return Some((now * 100 / max).clamp(0, 100) as u8);
        }
        None
    }
}

// ---- memory pressure and cores (sysctl) ----

fn sysctl_u32(name: &CStr) -> Option<u32> {
    let mut value: u32 = 0;
    let mut size = size_of::<u32>();
    // SAFETY: `name` is NUL-terminated (CStr); `value` is a u32 and `size` says so, which is what these sysctls
    // return; the new-value pointer is null with length 0, so nothing is set.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr().cast::<c_char>(),
            std::ptr::from_mut(&mut value).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && size == size_of::<u32>()).then_some(value)
}

/// kern.memorystatus_vm_pressure_level: 1 normal, 2 warning, 4 critical. Anything else is not guessed.
pub fn pressure() -> Option<Pressure> {
    match sysctl_u32(c"kern.memorystatus_vm_pressure_level")? {
        1 => Some(Pressure::Normal),
        2 => Some(Pressure::Warning),
        4 => Some(Pressure::Critical),
        _ => None,
    }
}

/// Performance cores (hw.perflevel0.physicalcpu on Apple silicon), else physical cores (Intel).
pub fn perf_cores() -> Option<u32> {
    sysctl_u32(c"hw.perflevel0.physicalcpu")
        .or_else(|| sysctl_u32(c"hw.physicalcpu"))
        .filter(|n| *n > 0)
}

// ---- the person (Core Graphics; needs no permission, unlike an event tap) ----

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
}

/// kCGEventSourceStateCombinedSessionState.
const COMBINED_SESSION_STATE: i32 = 0;
/// kCGAnyInputEventType: (uint32_t)(~0).
const ANY_INPUT_EVENT: u32 = !0;

/// Time since the last keyboard, mouse or trackpad event in this login session.
pub fn idle() -> Option<Duration> {
    // SAFETY: a plain function of two integers that returns a number of seconds; it takes no pointers.
    let secs =
        unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
    super::idle_from_seconds(secs)
}

// ---- the clock's face ----

/// Minutes after local midnight.
pub fn local_minute() -> Option<u32> {
    // SAFETY: time(NULL) only returns; localtime_r fills the zeroed `tm` it is given (and returns null on failure,
    // which is checked) and keeps no pointer to it.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut parts).is_null() {
            return None;
        }
        u32::try_from(parts.tm_hour * 60 + parts.tm_min).ok()
    }
}

// ---- priority ----

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    fn qos_class_self() -> u32;
}

const QOS_CLASS_UTILITY: u32 = 0x11;
const QOS_CLASS_BACKGROUND: u32 = 0x09;

pub fn qos(background: bool) -> io::Result<()> {
    let class = if background {
        QOS_CLASS_BACKGROUND
    } else {
        QOS_CLASS_UTILITY
    };
    // SAFETY: sets the calling thread's own QoS class; takes two integers and no pointers.
    let rc = unsafe { pthread_set_qos_class_self_np(class, 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

pub fn current_qos() -> Option<u32> {
    // SAFETY: takes no arguments and returns the calling thread's QoS class number.
    Some(unsafe { qos_class_self() })
}

extern "C" fn report_qos(_: *mut c_void) -> *mut c_void {
    // SAFETY: as `current_qos`; the class number is returned through the thread's result pointer.
    unsafe { qos_class_self() as usize as *mut c_void }
}

/// Makes a pthread the way a C library does (default attributes), has it report its own QoS class, joins it.
pub fn qos_of_new_pthread() -> Option<u32> {
    // SAFETY: `thread` is written by pthread_create on success (0) and only then joined once; the start routine has
    // the C signature pthread_create wants, takes a null argument it ignores and returns a number cast to a pointer,
    // which pthread_join hands back in `result` without dereferencing it.
    unsafe {
        let mut thread: libc::pthread_t = std::mem::zeroed();
        if libc::pthread_create(
            &mut thread,
            std::ptr::null(),
            report_qos,
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        let mut result: *mut c_void = std::ptr::null_mut();
        if libc::pthread_join(thread, &mut result) != 0 {
            return None;
        }
        u32::try_from(result as usize).ok()
    }
}
