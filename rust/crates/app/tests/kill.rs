//! The service killed with SIGKILL in the middle, again and again, and started again: the index ends as it does after one
//! uninterrupted run. Words and vectors are two commits, so the kills land in each stage and between them: early (while
//! files are read and cut), with no model (the words are done and the vectors wait), and late (the model is encoding). Needs the real model (`DIGUP_MODELS`), so it is ignored by default:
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
    start_with(index, code, None)
}

/// `models`: where the program looks for the model (a folder with none in it: no vectors can be made).
fn start_with(index: &Path, code: &Path, models: Option<&Path>) -> std::process::Child {
    let mut command = Command::new("/usr/sbin/taskpolicy");
    command
        .args(["-c", "utility"])
        .arg(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--backfill", "--linger", "1"])
        .arg("--index")
        .arg(index)
        .arg("--code-root")
        .arg(code)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(models) = models {
        command.env("DIGUP_MODELS", models);
    }
    command.spawn().unwrap()
}

/// The index as text with each vector replaced by "v" (a vector may differ in the last digits with the batches' make-up):
/// a stretch with a vector and one without are still told apart.
fn dump_without_vectors(index: &Path) -> String {
    common::dump(&app::identity::Side::Code.dir(index))
        .lines()
        .map(|l| {
            if l.starts_with("stretch ") {
                let mut parts: Vec<&str> = l.splitn(8, ' ').collect();
                if parts.len() == 8 && parts[6] != "-" {
                    parts[6] = "v";
                }
                parts.join(" ")
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Like `start_with`, with the service's events on a pipe. Whoever starts it reads them to the end (`kill_on` does).
fn start_events(index: &Path, code: &Path, models: Option<&Path>) -> std::process::Child {
    let mut command = Command::new("/usr/sbin/taskpolicy");
    command
        .args(["-c", "utility"])
        .arg(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--backfill", "--linger", "1"])
        .arg("--index")
        .arg(index)
        .arg("--code-root")
        .arg(code)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(models) = models {
        command.env("DIGUP_MODELS", models);
    }
    command.spawn().unwrap()
}

/// Reads the service's events until `hit` says so and then kills it with SIGKILL. False if the events ended first (the
/// service ended without the event the test waited for).
fn kill_on(mut child: std::process::Child, hit: impl Fn(&serde_json::Value) -> bool) -> bool {
    use std::io::BufRead;
    let stdout = child.stdout.take().unwrap();
    let mut killed = false;
    for line in std::io::BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if hit(&event) {
            child.kill().unwrap(); // SIGKILL
            killed = true;
            break;
        }
    }
    let _ = child.wait();
    killed
}

fn files_in(dump: &str, state: &str) -> usize {
    dump.lines()
        .filter(|l| l.starts_with("file ") && l.contains(&format!(" code {state} ")))
        .count()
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

/// Many small files, so that the words stage commits more than once: a kill on the first commit's event lands in the
/// middle of the stage, with some files done and the rest still waiting. No model is needed (an empty folder stands in),
/// and the index after the kills and a last run is the index of one run.
#[test]
#[ignore = "runs the real program"]
fn a_service_killed_in_the_middle_of_the_words_stage_ends_with_the_index_of_an_uninterrupted_run() {
    let work: PathBuf =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.dev/fix-app/kill-words");
    let _ = std::fs::remove_dir_all(&work);
    let code = work.join("code");
    std::fs::create_dir_all(&code).unwrap();
    for n in 0..2500 {
        std::fs::write(
            code.join(format!("small_{n:04}.py")),
            format!("def routine_{n}(value):\n    return value + {n}  # small file number {n}\n"),
        )
        .unwrap();
    }
    let no_models = work.join("no-models");
    std::fs::create_dir_all(&no_models).unwrap();

    let whole = work.join("index-whole");
    assert_eq!(finish(start_with(&whole, &code, Some(&no_models))), 0);
    let whole_dump = dump_without_vectors(&whole);
    assert_eq!(files_in(&whole_dump, "done"), 2500);

    let broken = work.join("index-broken");
    let mut middle = 0;
    // Each round finds one commit's files (about a thousand) and is killed on it; the third finds the rest.
    for round in 0..3 {
        let child = start_events(&broken, &code, Some(&no_models));
        // The first commit's files are in; the others are not: the stage is half way.
        let seen = kill_on(child, |e| e["event"] == "file");
        assert!(seen, "the service ended before it said a file was found");
        let now = dump_without_vectors(&broken);
        let (done, pending) = (files_in(&now, "done"), files_in(&now, "pending"));
        assert_eq!(done + pending, 2500, "round {round}: every file is listed");
        if done > 0 && pending > 0 {
            middle += 1;
        }
    }
    assert!(
        middle >= 1,
        "no kill landed between the first and the last commit of the words stage"
    );
    assert_eq!(finish(start_with(&broken, &code, Some(&no_models))), 0);
    assert_eq!(dump_without_vectors(&broken), whole_dump);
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
    // During the words stage: killed almost at once, before the model has loaded.
    for wait in [0u64, 15, 40, 90] {
        let mut child = start(&broken, &code);
        std::thread::sleep(Duration::from_millis(wait));
        child.kill().unwrap(); // SIGKILL
        let _ = child.wait();
    }
    // Between the stages: with no model to be had the program makes the words, says it waits for the model and ends.
    // Every file is found by its words and no vector exists yet.
    let no_models = work.join("no-models");
    std::fs::create_dir_all(&no_models).unwrap();
    assert_eq!(finish(start_with(&broken, &code, Some(&no_models))), 0);
    let words = dump_without_vectors(&broken);
    assert!(!words.contains(" pending"), "{words}");
    let stretches = words.lines().filter(|l| l.starts_with("stretch ")).count();
    assert!(
        stretches >= 60,
        "the words of every file are in the index: {stretches} stretches"
    );
    assert!(
        words
            .lines()
            .filter(|l| l.starts_with("stretch "))
            .all(|l| l.split(' ').nth(6) == Some("-")),
        "no vector yet"
    );
    // During the meaning stage: long enough for the model to load and some vectors to be committed, short enough to
    // be in the middle.
    // The first is killed the moment the program says the meaning stage has begun: every file's words are already in.
    let child = start_events(&broken, &code, None);
    assert!(
        kill_on(child, |e| e["event"] == "meaning"
            && e["state"] == "started"),
        "the service ended without starting the meaning stage"
    );
    let now = dump_without_vectors(&broken);
    assert_eq!(files_in(&now, "pending"), 0, "the words come first");
    for round in 0..5 {
        let mut child = start(&broken, &code);
        std::thread::sleep(Duration::from_millis(2500 + 700 * round));
        child.kill().unwrap(); // SIGKILL
        let _ = child.wait();
    }
    assert_eq!(finish(start(&broken, &code)), 0);

    assert_eq!(dump_without_vectors(&broken), dump_without_vectors(&whole));
}
