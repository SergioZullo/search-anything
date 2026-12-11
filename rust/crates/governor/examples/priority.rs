//! Compares ways to put work behind the person's: how long a fixed amount of processor work takes on this Mac
//! (a) alone, (b) while every core is kept busy by ordinary-priority threads (the person's work), for each way of
//! lowering priority. Changes this program's own priority only; restores the process after each run.
//! Run with --release.

use governor::{Scope, lower_priority};
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

fn spin(rounds: u64) -> u64 {
    let mut x = 0x9E3779B97F4A7C15u64;
    for i in 0..rounds {
        x = black_box(x.rotate_left(7) ^ i.wrapping_mul(0xBF58476D1CE4E5B9));
    }
    x
}

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    ThreadUtility,
    ThreadBackground,
}

/// Two worker threads (the governor's default) each try `ROUNDS` of work, in chunks, for at most `LIMIT` seconds.
/// Returns the wall time and the share of the work that got done: a process starved by a busy computer finishes
/// little, and waiting minutes to see it would say nothing more.
fn work(mode: Mode) -> (f64, f64) {
    const ROUNDS: u64 = 400_000_000;
    const CHUNK: u64 = 4_000_000;
    const LIMIT: f64 = 8.0;
    let started = Instant::now();
    let handles: Vec<_> = (0..2)
        .map(|_| {
            std::thread::spawn(move || {
                match mode {
                    Mode::ThreadUtility => drop(lower_priority(Scope::ThreadUtility)),
                    Mode::ThreadBackground => drop(lower_priority(Scope::Thread)),
                    Mode::Normal => {}
                }
                let mut done = 0;
                while done < ROUNDS && started.elapsed().as_secs_f64() < LIMIT {
                    black_box(spin(CHUNK));
                    done += CHUNK;
                }
                done
            })
        })
        .collect();
    let done: u64 = handles.into_iter().map(|h| h.join().unwrap_or(0)).sum();
    (
        started.elapsed().as_secs_f64(),
        done as f64 / (2 * ROUNDS) as f64,
    )
}

/// The person's work: `cores` ordinary threads spinning until stdin closes; prints how many units they did.
fn load_process(cores: usize) {
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Vec<_> = (0..cores)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let (mut done, mut x) = (0u64, 0u64);
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_add(spin(1_000_000));
                    done += 1;
                }
                black_box(x);
                done
            })
        })
        .collect();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    stop.store(true, Ordering::Relaxed);
    let done: u64 = threads.into_iter().map(|h| h.join().unwrap_or(0)).sum();
    println!("{done}");
}

/// Starts the load as a separate process (so it is not lowered with this one), returns it and the start time.
fn start_load(cores: usize) -> std::io::Result<(std::process::Child, Instant)> {
    let exe = std::env::current_exe()?;
    let child = std::process::Command::new(exe)
        .args(["load", &cores.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok((child, Instant::now()))
}

fn stop_load(mut child: std::process::Child, started: Instant) -> f64 {
    let span = started.elapsed().as_secs_f64();
    drop(child.stdin.take());
    let out = child
        .wait_with_output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    out.parse::<f64>().unwrap_or(0.0) / (span + 0.3)
}

fn main() -> std::io::Result<()> {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    if std::env::args().nth(1).as_deref() == Some("load") {
        load_process(cores);
        return Ok(());
    }
    println!(
        "{cores} logical cores; the load is a separate process with {cores} ordinary threads spinning"
    );
    for (name, mode) in [
        ("normal priority", Mode::Normal),
        ("thread QoS utility", Mode::ThreadUtility),
        ("thread QoS background", Mode::ThreadBackground),
    ] {
        let (child, started) = start_load(cores)?;
        let busy = work(mode);
        let rate = stop_load(child, started);
        let alone = work(mode);
        println!(
            "{name:<24} alone {:5.2} s ({:3.0}% done)   against a full load {:5.2} s ({:3.0}% done)   load's own rate {rate:.0} units/s",
            alone.0,
            alone.1 * 100.0,
            busy.0,
            busy.1 * 100.0
        );
    }
    let (child, started) = start_load(cores)?;
    std::thread::sleep(std::time::Duration::from_secs(3));
    println!(
        "the load alone, nothing competing: {:.0} units/s",
        stop_load(child, started)
    );
    Ok(())
}
