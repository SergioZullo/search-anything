//! Kills a writer with SIGKILL at random moments and checks that the file always opens whole; and two processes at once.
//!
//! The child is this same test binary, started again with `kill_child` and the folder in the environment, as the
//! store's kill test does. It writes in a loop for ever: batches of outlines (new, replaced, with timeouts), tries,
//! and collections, so kills land in every kind of step.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use outline::Incomplete;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use symbols::{ContentKey, Error, Reader, Writer};
use tempfile::tempdir;

const DIR_VAR: &str = "SYMBOLS_KILL_DIR";
const SEED_VAR: &str = "SYMBOLS_KILL_SEED";

fn rng_below(rng: &mut Rng, n: u64) -> u64 {
    rng.below(n as usize) as u64
}

/// What the child does. Contents come from a small space (0..300) so replacements and collections happen.
#[test]
fn kill_child() {
    let Ok(dir) = std::env::var(DIR_VAR) else {
        return; // an ordinary run of the test binary: nothing to do
    };
    let seed: u64 = std::env::var(SEED_VAR).unwrap().parse().unwrap();
    let mut rng = Rng(seed | 1);
    let (mut w, _) = Writer::open(Path::new(&dir), config()).expect("child opens the file");
    loop {
        match rng_below(&mut rng, 10) {
            0..=6 => {
                let how_many = 1 + rng_below(&mut rng, 40);
                let numbers: Vec<u64> = (0..how_many).map(|_| rng_below(&mut rng, 300)).collect();
                let keys: Vec<ContentKey> = numbers.iter().map(|&n| key(n)).collect();
                let outlines: Vec<_> = numbers.iter().map(|&n| make_outline(n)).collect();
                let items: Vec<_> = keys.iter().zip(&outlines).collect();
                let items: Vec<(&ContentKey, &outline::Outline)> = items.into_iter().collect();
                w.put(&items).unwrap();
            }
            7 => {
                let n = rng_below(&mut rng, 300);
                w.failed(&key(1000 + n), Incomplete::ParseTimeout).unwrap();
            }
            8 => {
                let keep: Vec<ContentKey> = (0..300)
                    .filter(|_| rng_below(&mut rng, 3) != 0)
                    .map(key)
                    .collect();
                w.collect(keep).unwrap();
            }
            _ => {
                let _ = w.needs(&[key(1), key(2)]).unwrap();
            }
        }
    }
}

fn start_child(dir: &Path, seed: u64) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["kill_child", "--exact", "--nocapture", "--test-threads=1"])
        .env(DIR_VAR, dir)
        .env(SEED_VAR, seed.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn kill(mut child: Child) {
    child.kill().unwrap(); // SIGKILL
    let status = child.wait().unwrap();
    assert!(
        !status.success(),
        "the child was supposed to still be running"
    );
}

#[test]
fn the_file_is_whole_after_every_one_of_many_sigkills() {
    let base_seed: u64 = std::env::var("SYMBOLS_KILL_BASE_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
        });
    eprintln!("kill test base seed {base_seed} (SYMBOLS_KILL_BASE_SEED=<n> repeats it)");
    let dir = tempdir().unwrap();
    let mut rng = Rng(base_seed | 1);
    let (mut kills, mut most_outlines) = (0, 0);
    while kills < 60 {
        let child_seed = rng.next();
        let child = start_child(dir.path(), child_seed);
        std::thread::sleep(Duration::from_millis(80 + rng_below(&mut rng, 500)));
        kill(child);
        kills += 1;
        if dir.path().join("symbols.sqlite").exists() {
            // As a reader sees what a killed writer left (its lock went with it).
            match Reader::open(dir.path(), config()) {
                Ok(_) => most_outlines = most_outlines.max(verify_file(dir.path())),
                Err(Error::NotFound(_)) => {} // killed before the tables were committed
                Err(e) => panic!("kill {kills} (seed {child_seed}): reader failed: {e}"),
            }
        }
        // Then the next writer, which must open it as it is, with nothing set aside.
        let (w, report) = Writer::open(dir.path(), config()).unwrap_or_else(|e| {
            panic!("kill {kills} (seed {child_seed}): writer failed to open: {e}")
        });
        assert!(
            report.set_aside.is_none(),
            "kill {kills} (seed {child_seed}): {report:?}"
        );
        drop(w);
        verify_file(dir.path());
    }
    assert!(
        most_outlines > 0,
        "the children never got anything committed"
    );
    eprintln!("kills {kills}, most outlines in a killed file {most_outlines}");
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "gave up waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn two_processes_one_writes_and_the_other_reads_and_cannot_write() {
    let dir = tempdir().unwrap();
    let child = start_child(dir.path(), 12345);
    let ready = || {
        Reader::open(dir.path(), config())
            .and_then(|r| r.stats())
            .map(|s| s.outlines > 0)
            .unwrap_or(false)
    };
    wait_until("the child's first commits", ready);
    // While the child holds the writer: a second writer is refused, a reader reads, and keeps reading as it goes on.
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::WriterBusy)
    ));
    let reader = Reader::open(dir.path(), config()).unwrap();
    let mut last = 0;
    for _ in 0..20 {
        let stats = reader.stats().unwrap();
        for k in stored_keys(dir.path()).iter().take(5) {
            if let Some(o) = reader.get(k).unwrap() {
                assert!(same_bytes(&o, &make_outline(number_of(k))));
            }
        }
        last = stats.outlines;
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(last > 0);
    kill(child);
    // The lock goes with the process.
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.set_aside.is_none());
    drop(w);
    verify_file(dir.path());
}
