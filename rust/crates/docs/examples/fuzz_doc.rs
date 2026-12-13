//! A quick fuzz of the `.doc` reader: mutates real files (flips, runs of zero or 0xFF, truncation, and more of both in the
//! first 4 KiB, where the headers and tables are) and reads each result, to find a panic, a hang or a file that costs much
//! time. Not cargo-fuzz: no coverage guidance, so it finds what is easy to find. The slowest input is written to
//! `fuzz-slowest.doc` in the current folder, so it can be measured alone (`/usr/bin/time -l`).
//!
//! ```sh
//! cargo run --release -p docs --example fuzz_doc -- <iterations> <file.doc>...
//! ```

use std::process::ExitCode;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(iterations) = args.first().and_then(|n| n.parse::<u64>().ok()) else {
        eprintln!("usage: fuzz_doc <iterations> <file.doc>...");
        return ExitCode::from(2);
    };
    let files: Vec<Vec<u8>> = args[1..]
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .collect();
    if files.is_empty() {
        eprintln!("no files");
        return ExitCode::from(2);
    }
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let (mut slowest, mut total) = (Duration::ZERO, Duration::ZERO);
    let (mut ok, mut failed) = (0u64, 0u64);
    for i in 0..iterations {
        let mut data = files[(next() % files.len() as u64) as usize].clone();
        for _ in 0..=(next() % 6) {
            let len = data.len();
            if len == 0 {
                break;
            }
            // Half the damage lands in the first 4 KiB or the last, where the structure is.
            let at = match next() % 4 {
                0 => (next() % len.min(4096) as u64) as usize,
                1 => len - 1 - (next() % len.min(4096) as u64) as usize,
                _ => (next() % len as u64) as usize,
            };
            match next() % 5 {
                0 => data[at] = next() as u8,
                1 => data[at] ^= 1 << (next() % 8),
                2 => {
                    let run = (next() % 4096) as usize;
                    let fill = if next() % 2 == 0 { 0 } else { 0xFF };
                    let end = (at + run).min(len);
                    data[at..end].fill(fill);
                }
                3 => data.truncate(at.max(1)),
                _ => {
                    let at4 = at & !3;
                    if at4 + 4 <= data.len() {
                        data[at4..at4 + 4].copy_from_slice(&(next() as u32).to_le_bytes());
                    }
                }
            }
        }
        let started = Instant::now();
        let result = std::panic::catch_unwind(|| docs::text("doc", &data));
        let took = started.elapsed();
        total += took;
        match result {
            Err(_) => {
                std::fs::write("fuzz-panic.doc", &data).ok();
                eprintln!("PANIC at iteration {i}; the input is in fuzz-panic.doc");
                return ExitCode::from(1);
            }
            Ok(Ok(_)) => ok += 1,
            Ok(Err(_)) => failed += 1,
        }
        if took > slowest {
            slowest = took;
            std::fs::write("fuzz-slowest.doc", &data).ok();
        }
    }
    println!(
        "{iterations} inputs: {ok} read, {failed} refused, no panic; total {:.2?}, slowest {:.2?}",
        total, slowest
    );
    ExitCode::SUCCESS
}
