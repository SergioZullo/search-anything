//! The memory the process holds, counted as Activity Monitor and `/usr/bin/time -l` count it (`phys_footprint`).
//! Shared by the example and the tests with `#[path]`.

/// The current footprint in bytes, or `None` where this is not available (every system but macOS).
#[cfg(target_os = "macos")]
pub fn current() -> Option<u64> {
    /// `struct rusage_info_v0` of `<sys/resource.h>` (checked against the SDK header, 2026-12-11).
    #[repr(C)]
    #[derive(Default)]
    struct RusageInfoV0 {
        uuid: [u8; 16],
        user_time: u64,
        system_time: u64,
        pkg_idle_wkups: u64,
        interrupt_wkups: u64,
        pageins: u64,
        wired_size: u64,
        resident_size: u64,
        phys_footprint: u64,
        proc_start_abstime: u64,
        proc_exit_abstime: u64,
    }
    const RUSAGE_INFO_V0: i32 = 0;
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV0) -> i32;
    }
    let pid = i32::try_from(std::process::id()).ok()?;
    let mut info = RusageInfoV0::default();
    // SAFETY: `info` is a writable, correctly laid out `rusage_info_v0` (the flavor asked for), alive for the call; the
    // call writes at most that struct.
    let status = unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V0, &raw mut info) };
    (status == 0).then_some(info.phys_footprint)
}

/// See the macOS version.
#[cfg(not(target_os = "macos"))]
pub fn current() -> Option<u64> {
    None
}
