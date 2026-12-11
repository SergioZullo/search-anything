//! How late does a sleep wake up? For sleeps of 5, 25, 125 and 500 ms on a thread at default, utility and
//! background QoS, with `thread::sleep` and with a condition variable's timed wait (what `StopSignal` uses).
//! Prints the median and 95th percentile of the overshoot. Run it plain and under
//! `/usr/sbin/taskpolicy -c utility` (the process's own class, which the app's helpers run under).

use governor::{Scope, lower_priority};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted.get(i).copied().unwrap_or(f64::NAN)
}

fn measure(label: &str, class: &str, ms: u64, n: usize, sleeper: &mut dyn FnMut(Duration)) {
    let mut over: Vec<f64> = (0..n)
        .map(|_| {
            let t = Instant::now();
            sleeper(Duration::from_millis(ms));
            (t.elapsed().as_secs_f64() - ms as f64 / 1000.0) * 1000.0
        })
        .collect();
    over.sort_by(f64::total_cmp);
    println!(
        "{label:<8} {class:<11} sleep {ms:>3} ms  median overshoot {:6.2} ms   p95 {:6.2} ms   max {:6.2} ms  (n={n})",
        percentile(&over, 0.5),
        percentile(&over, 0.95),
        over.last().copied().unwrap_or(f64::NAN)
    );
}

fn main() -> std::io::Result<()> {
    for class in ["default", "utility", "background"] {
        let class = class.to_string();
        std::thread::spawn(move || -> std::io::Result<()> {
            match class.as_str() {
                "utility" => lower_priority(Scope::ThreadUtility)?,
                "background" => lower_priority(Scope::Thread)?,
                _ => {}
            }
            let pair = (Mutex::new(()), Condvar::new());
            for ms in [5u64, 25, 125, 500] {
                let n = match ms {
                    5 | 25 => 40,
                    125 => 20,
                    _ => 10,
                };
                measure("sleep", &class, ms, n, &mut |d| std::thread::sleep(d));
                measure("condvar", &class, ms, n, &mut |d| {
                    if let Ok(guard) = pair.0.lock() {
                        let _ = pair.1.wait_timeout(guard, d);
                    }
                });
            }
            Ok(())
        })
        .join()
        .map_err(|_| std::io::Error::other("thread panicked"))??;
    }
    Ok(())
}
