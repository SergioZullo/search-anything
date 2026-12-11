//! The service killed with SIGKILL in the middle, five times, and started again: the index ends as it does after one
//! uninterrupted run. Needs the real model (`DIGUP_MODELS`), so it is ignored by default:
//! `DIGUP_MODELS=... cargo test --release -p search-anything-engine --test kill -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn made_up_files(root: &Path) {
    let code = root.join("code");
    std::fs::create_dir_all(&code).unwrap();
    for n in 0..60 {
        let body: String = (0..40)
            .map(|l| format!("    total_{n}_{l} = compute_{l}(value_{n}) + {}\n", n * l))
            .collect();
        std::fs::write(
            code.join(format!("module_{n:02}.py")),
            format!("def routine_{n}(value_{n}):\n{body}    return total_{n}_0\n"),
        )
        .unwrap();
    }
}

fn start(index: &Path, code: &Path) -> std::process::Child {
    Command::new("/usr/sbin/taskpolicy")
        .args(["-c", "utility"])
        .arg(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--backfill", "--linger", "1"])
        .arg("--index")
        .arg(index)
        .arg("--code-root")
        .arg(code)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// The index as text without the vectors (a vector may differ in the last digits with the batches' make-up).
fn dump_without_vectors(index: &Path) -> String {
    common::dump(&app::identity::Side::Code.dir(index))
        .lines()
        .map(|l| {
            if l.starts_with("stretch ") {
                let mut parts: Vec<&str> = l.splitn(8, ' ').collect();
                if parts.len() == 8 {
                    parts[6] = "-";
                }
                parts.join(" ")
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn finish(mut child: std::process::Child) -> i32 {
    let end = Instant::now() + Duration::from_secs(300);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap_or(-1);
        }
        assert!(Instant::now() < end, "the service didn't end in 5 minutes");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "needs the real model"]
fn a_service_killed_five_times_ends_with_the_index_of_an_uninterrupted_run() {
    let work: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.dev/fix-app/kill");
    let _ = std::fs::remove_dir_all(&work);
    made_up_files(&work);
    let code = work.join("code");

    let whole = work.join("index-whole");
    assert_eq!(finish(start(&whole, &code)), 0);

    let broken = work.join("index-broken");
    for round in 0..5 {
        let mut child = start(&broken, &code);
        // Long enough for the model to load and some files to be committed, short enough to be in the middle.
        std::thread::sleep(Duration::from_millis(2500 + 700 * round));
        child.kill().unwrap(); // SIGKILL
        let _ = child.wait();
    }
    assert_eq!(finish(start(&broken, &code)), 0);

    assert_eq!(dump_without_vectors(&broken), dump_without_vectors(&whole));
}
