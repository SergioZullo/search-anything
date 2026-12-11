//! Prints this computer's readings, then what one `before_batch` costs. Compare with:
//!   /usr/bin/footprint <pid>      (the footprint printed here is this process's own; the pid is printed too)
//!   pmset -g batt, pmset -g therm, sysctl kern.memorystatus_vm_pressure_level
//! Pass `hold` to keep the process alive for 30 s so `footprint` can be run against it.

use governor::{Governor, Limits, Readings, System, Work};
use std::time::{Duration, Instant};

fn main() {
    let mut system = System::new();
    let cores = system.perf_cores();
    let r = system.read_uncached(true);
    println!("pid                 {}", std::process::id());
    println!("performance cores   {cores}");
    println!(
        "footprint           {}",
        r.footprint_bytes.map_or("unreadable".into(), |b| format!(
            "{b} bytes ({:.1} MB)",
            b as f64 / 1048576.0
        ))
    );
    println!("thermal             {:?}", r.thermal);
    println!("low power mode      {:?}", r.low_power);
    println!("power               {:?}", r.power);
    println!("battery charge     {:?}", system.battery_percent());
    println!("memory pressure     {:?}", r.pressure);
    println!("idle                {:?}", r.idle);
    println!(
        "local minute        {:?}",
        r.local_minute
            .map(|m| format!("{:02}:{:02}", m / 60, m % 60))
    );

    let clamped = Limits::default().clamped(cores);
    for change in &clamped.changes {
        println!("limit changed: {change}");
    }
    let mut governor = Governor::new(clamped.limits);
    println!(
        "decision now        {:?}",
        governor.before_batch(&r, Duration::ZERO, Work::Backlog)
    );

    // The cost of asking: readings (cached, as in a run) plus the rules; and with every cache expired.
    const N: u32 = 20_000;
    let mut readings = Readings::default();
    let started = Instant::now();
    for i in 0..N {
        readings = system.read(false);
        std::hint::black_box(governor.before_batch(
            &readings,
            Duration::from_millis(u64::from(i)),
            Work::Backlog,
        ));
    }
    println!(
        "before_batch with cached readings: {:.2} us each ({N} asks)",
        started.elapsed().as_secs_f64() * 1e6 / f64::from(N)
    );

    const M: u32 = 2_000;
    let started = Instant::now();
    for i in 0..M {
        readings = system.read_uncached(false);
        std::hint::black_box(governor.before_batch(
            &readings,
            Duration::from_millis(u64::from(i)),
            Work::Backlog,
        ));
    }
    println!(
        "before_batch with every cache expired: {:.2} us each ({M} asks)",
        started.elapsed().as_secs_f64() * 1e6 / f64::from(M)
    );
    let _ = readings;

    let started = Instant::now();
    for _ in 0..N {
        std::hint::black_box(governor.before_batch(&r, Duration::ZERO, Work::Backlog));
    }
    println!(
        "rules alone: {:.3} us each",
        started.elapsed().as_secs_f64() * 1e6 / f64::from(N)
    );

    if std::env::args().nth(1).as_deref() == Some("hold") {
        let now = system.read(false);
        println!(
            "footprint just before holding: {:?} bytes",
            now.footprint_bytes
        );
        std::thread::sleep(Duration::from_secs(30));
    }
}
