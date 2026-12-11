//! Kills a writer with SIGKILL at random moments and checks that the index always opens whole.
//!
//! The child is this same test binary, started again with `kill_child` and the folder in the environment. The child
//! writes in a loop forever: commits (new contents, copies of known ones), changed files, deletions, moves, purges and
//! compactions, so kills land in every kind of step and not only in appends.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use std::process::{Command, Stdio};
use std::time::Duration;
use store::{Batch, FileOutcome, Outcome, Writer};
use tempfile::tempdir;

const DIR_VAR: &str = "STORE_KILL_DIR";
const SEED_VAR: &str = "STORE_KILL_SEED";

fn path(p: u64, q: u64) -> String {
    format!("/Users/test/src/d{p}/file{q}.rs")
}

/// What the child does. Contents come from a small space (0..300) so copies and re-reads happen; the vector of every
/// stretch is worked out from its text, so the parent can check them.
#[test]
fn kill_child() {
    let Ok(dir) = std::env::var(DIR_VAR) else {
        return; // an ordinary run of the test binary: nothing to do
    };
    let seed: u64 = std::env::var(SEED_VAR).unwrap().parse().unwrap();
    let mut rng = Rng(seed | 1);
    let (mut w, _) =
        Writer::open(std::path::Path::new(&dir), config()).expect("child opens the index");
    let mut round = 0u64;
    loop {
        round += 1;
        match rng.below(12) {
            0..=6 => {
                // Several files, each of a content from the small space: new ones go in with their vectors, known ones
                // only get a row.
                let mut files = Vec::new();
                let mut contents = Vec::new();
                let mut batch_keys = std::collections::HashSet::new();
                for _ in 0..1 + rng.below(4) {
                    let (p, q) = (rng.below(20), rng.below(4));
                    let n = rng.below(300);
                    let file = path(p, q);
                    // A new mtime on every visit, so the file counts as changed and gets read again.
                    w.see_files(&[seen(&file, round as i64)]).unwrap();
                    let k = key(n);
                    if w.known(&k).unwrap().is_none() && batch_keys.insert(n) {
                        contents.push(content(n, 1 + (n % 9) as usize));
                    }
                    files.push(outcome(&file, n));
                }
                w.commit(&Batch { contents, files }).unwrap();
            }
            7 => {
                let gone: Vec<String> = (0..1 + rng.below(3))
                    .map(|_| path(rng.below(20), rng.below(4)))
                    .collect();
                w.mark_gone(&gone).unwrap();
            }
            8 => {
                w.purge_unreferenced(1 + rng.below(40) as usize).unwrap();
            }
            9 => {
                let (from, to) = (
                    path(rng.below(20), rng.below(4)),
                    path(20 + rng.below(5), rng.below(4)),
                );
                let _ = w.move_file(&from, &to, "/Users/test/src");
            }
            10 => {
                if rng.below(4) == 0 {
                    w.purge_unreferenced(1000).unwrap();
                    w.compact().unwrap();
                }
            }
            _ => {
                w.set_meta("note", &round.to_string()).unwrap();
                w.commit(&Batch {
                    contents: vec![],
                    files: vec![FileOutcome {
                        path: path(rng.below(20), rng.below(4)),
                        outcome: Outcome::Mark {
                            state: store::State::Skipped,
                            detail: Some("test".into()),
                        },
                    }],
                })
                .unwrap();
            }
        }
    }
}

#[test]
fn the_index_is_whole_after_every_one_of_many_sigkills() {
    let base_seed: u64 = std::env::var("STORE_KILL_BASE_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64
        });
    eprintln!("kill test base seed {base_seed} (STORE_KILL_BASE_SEED=<n> repeats it)");
    let dir = tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut rng = Rng(base_seed | 1);
    let (mut kills, mut tail_cuts, mut stale, mut max_stretches, mut max_tail) = (0, 0, 0, 0, 0u64);
    // At least 50 kills; more, up to 150, until a recovery has really cut a tail (otherwise the cut isn't being tried).
    while kills < 50 || (tail_cuts == 0 && kills < 150) {
        let child_seed = rng.next();
        let mut child = Command::new(&exe)
            .args(["kill_child", "--exact", "--nocapture", "--test-threads=1"])
            .env(DIR_VAR, dir.path())
            .env(SEED_VAR, child_seed.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(60 + rng.below(500)));
        child.kill().unwrap(); // SIGKILL
        let status = child.wait().unwrap();
        assert!(
            !status.success(),
            "the child was supposed to still be running"
        );
        kills += 1;

        // What a killed writer left. First, as a reader sees it (the writer's lock is gone with the process).
        let db = dir.path().join("engine.sqlite");
        if db.exists() {
            match store::Reader::open(dir.path(), FINGERPRINT) {
                Ok(_) => {
                    max_stretches = max_stretches.max(verify(dir.path()));
                }
                // Killed before the tables were committed: the next writer makes them.
                Err(store::Error::NotFound(_)) => {}
                Err(e) => panic!("kill {kills} (seed {child_seed}): reader failed: {e}"),
            }
        }
        // Then the writer, which recovers.
        let (w, report) = Writer::open(dir.path(), config()).unwrap_or_else(|e| {
            panic!("kill {kills} (seed {child_seed}): writer failed to open: {e}")
        });
        assert!(
            report.set_aside.is_none(),
            "nothing may be set aside after a kill: {report:?}"
        );
        if report.tail_cut_bytes > 0 {
            tail_cuts += 1;
            max_tail = max_tail.max(report.tail_cut_bytes);
        }
        stale += report.stale_files_removed;
        // A kill can leave at most one batch of vectors past what was committed.
        assert!(
            report.tail_cut_bytes <= (store::MAX_BATCH_STRETCHES * store::ROW_BYTES) as u64,
            "tail of {} bytes",
            report.tail_cut_bytes
        );
        assert_eq!(
            w.integrity_check().unwrap(),
            vec!["ok"],
            "kill {kills} (seed {child_seed})"
        );
        let counts = w.counts().unwrap();
        // The file holds the committed rows and nothing past them.
        assert!(
            counts.dead_rows <= counts.rows,
            "kill {kills} (seed {child_seed})"
        );
        let size = std::fs::metadata(dir.path().join(if w.generation() == 1 {
            "vectors.f16".to_owned()
        } else {
            format!("vectors-{}.f16", w.generation())
        }))
        .unwrap()
        .len();
        assert_eq!(
            size,
            (store::HEADER_BYTES as u64) + counts.rows * store::ROW_BYTES as u64
        );
        drop(w);
        max_stretches = max_stretches.max(verify(dir.path()));
    }

    // Nothing leaks: after the last kill, taking out what nobody uses and compacting leaves exactly the live rows, and
    // the folder holds one vector file.
    let (mut w, _) = Writer::open(dir.path(), config()).unwrap();
    while w.purge_unreferenced(1000).unwrap().contents > 0 {}
    assert_eq!(w.unreferenced_count().unwrap(), 0);
    w.compact().unwrap();
    let counts = w.counts().unwrap();
    assert_eq!((counts.dead_rows, counts.rows), (0, counts.vectors));
    // Every content is pointed at by some file, and every file that is done has a content.
    drop(w);
    verify(dir.path());
    let vector_files = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("vectors")
        })
        .count();
    assert_eq!(vector_files, 1);
    eprintln!(
        "kills {kills}, recoveries that cut a tail {tail_cuts} (largest {max_tail} bytes), stale vector files removed {stale}, \
         most stretches checked in one pass {max_stretches}"
    );
    assert!(
        tail_cuts > 0,
        "no kill landed between the vector write and the commit: recovery was never exercised"
    );
}
