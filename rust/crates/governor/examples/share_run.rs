//! A real-clock check of the graphics share: a fake batch that sleeps or spins for 100 ms, run for a while at QoS
//! background through the governor, resting as told. Prints the busy share (time inside batches over total time).
//!   share_run <quiet|balanced|full> <sleep|spin> [seconds=60]
//! Run it under `/usr/sbin/taskpolicy -c utility` to see what the app's helpers see.

use governor::{
    BatchCost, Decision, Governor, GraphicsShare, Limits, Readings, Scope, StopSignal, Work,
    lower_priority, wait_on,
};
use std::time::{Duration, Instant};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let share = match args.get(1).map(String::as_str) {
        Some("quiet") => GraphicsShare::Quiet,
        Some("balanced") => GraphicsShare::Balanced,
        Some("full") => GraphicsShare::Full,
        _ => {
            return Err(std::io::Error::other(
                "usage: share_run <quiet|balanced|full> <sleep|spin> [seconds]",
            ));
        }
    };
    let spin = args.get(2).map(String::as_str) == Some("spin");
    let seconds: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(60);

    lower_priority(Scope::Thread)?;
    let mut governor = Governor::new(Limits {
        share,
        ..Limits::default()
    });
    let stop = StopSignal::new();
    let readings = Readings::all_clear(100 << 20);
    let (start, end) = (Instant::now(), Duration::from_secs(seconds));
    let (mut busy, mut batches, mut rests, mut rested) =
        (Duration::ZERO, 0u32, 0u32, Duration::ZERO);
    while start.elapsed() < end {
        let decision = governor.before_batch(&readings, start.elapsed(), Work::Backlog);
        match decision {
            Decision::Go { .. } => {
                let t = Instant::now();
                if spin {
                    while t.elapsed() < Duration::from_millis(100) {
                        std::hint::spin_loop();
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let took = t.elapsed();
                busy += took;
                batches += 1;
                let cost = BatchCost {
                    wall: took,
                    process_time: took,
                    tokens: 512,
                };
                governor.after_batch(cost, &readings, start.elapsed());
            }
            Decision::Rest { .. } => {
                let t = Instant::now();
                wait_on(&decision, &stop);
                rests += 1;
                rested += t.elapsed();
            }
            other => return Err(std::io::Error::other(format!("unexpected {other:?}"))),
        }
    }
    let total = start.elapsed().as_secs_f64();
    println!(
        "{share:?} {} for {total:.1} s: {batches} batches, busy share {:.1}% (setting {:.1}%), {rests} rests averaging {:.0} ms",
        if spin { "spin" } else { "sleep" },
        busy.as_secs_f64() / total * 100.0,
        share.fraction() * 100.0,
        rested.as_secs_f64() * 1000.0 / f64::from(rests.max(1)),
    );
    Ok(())
}
