//! `index-service --supervise` with the real program: a killed child is started again, a killed parent takes the child
//! with it, and `stop` ends both. No model is needed: the folder is empty, so the child only waits for commands.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

struct Run {
    child: Child,
    lines: Receiver<Value>,
    _dir: tempfile::TempDir,
}

fn start() -> Run {
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--supervise", "--linger", "600"])
        .arg("--index")
        .arg(dir.path().join("index"))
        .arg("--code-root")
        .arg(&code)
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    Run {
        child,
        lines,
        _dir: dir,
    }
}

fn until(run: &Run, name: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Ok(v) = run.lines.recv_timeout(Duration::from_millis(200))
            && v["event"] == name
        {
            return v;
        }
    }
    panic!("no {name} event in 30 s");
}

fn children_of(pid: u32) -> Vec<u32> {
    let out = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|x| x.parse::<u32>().ok());
            match (it.next().flatten(), it.next().flatten()) {
                (Some(p), Some(pp)) if pp == pid => Some(p),
                _ => None,
            }
        })
        .collect()
}

fn alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn kill9(pid: u32) {
    Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
}

#[test]
fn a_killed_child_is_started_again_and_stop_ends_everything() {
    let mut run = start();
    until(&run, "idle");
    let parent = run.child.id();
    let first = children_of(parent);
    assert_eq!(first.len(), 1, "{first:?}");
    kill9(first[0]);
    let restarting = until(&run, "restarting");
    assert!(restarting["after"].is_null(), "{restarting}");
    until(&run, "idle");
    let second = children_of(parent);
    assert_eq!(second.len(), 1);
    assert_ne!(second[0], first[0]);
    // Stop goes through to the child; both end with 0.
    let stdin = run.child.stdin.as_mut().unwrap();
    writeln!(stdin, "stop").unwrap();
    stdin.flush().unwrap();
    let status = run.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    assert!(!alive(second[0]));
}

#[test]
fn a_killed_parent_takes_the_child_with_it() {
    let mut run = start();
    until(&run, "idle");
    let parent = run.child.id();
    let kids = children_of(parent);
    assert_eq!(kids.len(), 1);
    kill9(parent);
    run.child.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while alive(kids[0]) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!alive(kids[0]), "the child outlived its parent");
}

#[test]
fn the_end_of_stdin_stops_the_child_and_ends_with_zero() {
    let mut run = start();
    until(&run, "idle");
    drop(run.child.stdin.take());
    let status = run.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn every_command_refuses_to_run_without_an_index() {
    for command in [
        "index-service",
        "search-service",
        "index",
        "search",
        "count",
        "estimate",
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
            .arg(command)
            .arg("x")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{command}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--index"),
            "{command}"
        );
    }
}

// ---- what a restart keeps of what was said on stdin, with a stand-in for the child ----

/// Input the test writes into.
struct Pipe(Receiver<String>, Vec<u8>, usize);

impl std::io::Read for Pipe {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl std::io::BufRead for Pipe {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.1.is_empty()
            && let Ok(line) = self.0.recv()
        {
            self.1 = format!("{line}\n").into_bytes();
            self.2 = 0;
        }
        Ok(&self.1[self.2..])
    }
    fn consume(&mut self, n: usize) {
        self.2 += n;
        if self.2 >= self.1.len() {
            self.1.clear();
            self.2 = 0;
        }
    }
}

/// A supervisor over children that are a shell script: each logs how it was started and every line it is given, and
/// ends with the next of `codes` when told `die`.
struct Stand {
    dir: tempfile::TempDir,
    input: Option<std::sync::mpsc::Sender<String>>,
    done: std::thread::JoinHandle<i32>,
    /// The events the supervisor said.
    recorder: std::sync::Arc<app::emit::Recorder>,
    /// Where the supervisor makes its progress files.
    progress_dir: std::path::PathBuf,
}

fn stand(codes: &[i32], given: &[&str]) -> Stand {
    stand_with(codes, given, 0)
}

/// As `stand`, with a child that waits `slow` seconds before it reads anything.
fn stand_with(codes: &[i32], given: &[&str], slow: u32) -> Stand {
    let codes: Vec<String> = codes.iter().map(ToString::to_string).collect();
    let codes: Vec<&str> = codes.iter().map(String::as_str).collect();
    stand_codes(&codes, given, slow, "")
}

/// A stand-in whose children end with the next of `codes` when told `die`: a number is an exit code, `kill` is a death
/// by signal 9. `at_start` is shell run first by every child (a test writes the progress file there).
fn stand_codes(codes: &[&str], given: &[&str], slow: u32, at_start: &str) -> Stand {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("child.sh");
    // Only the first 40 characters of a line are logged: a test sends lines of nearly a megabyte.
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nn=$(cat \"$LOGDIR/count\" 2>/dev/null || echo 0)\necho $((n+1)) > \"$LOGDIR/count\"\n\
             echo \"start $n progress=[$(cat \"$SEARCH_ANYTHING_PROGRESS\" 2>/dev/null)] $*\" >> \"$LOGDIR/log\"\n\
             echo \"$SEARCH_ANYTHING_PROGRESS\" > \"$LOGDIR/progress_path\"\n{at_start}\nset -- {}\nsleep {slow}\n\
             while read l; do echo \"$n got $(printf %s \"$l\" | cut -c1-40)\" >> \"$LOGDIR/log\"; \
             if [ \"$l\" = die ]; then shift $n; if [ \"${{1:-0}}\" = kill ]; then kill -9 $$; fi; exit ${{1:-0}}; fi; done\nexit 0\n",
            codes.join(" ")
        ),
    )
    .unwrap();
    let (tx, rx) = channel::<String>();
    let log_dir = dir.path().to_path_buf();
    let given: Vec<String> = given.iter().map(ToString::to_string).collect();
    let recorder = std::sync::Arc::new(app::emit::Recorder::default());
    let sink: std::sync::Arc<dyn app::emit::Sink> = recorder.clone();
    let progress_dir = dir.path().join("progress");
    std::fs::create_dir(&progress_dir).unwrap();
    let progress_in = progress_dir.clone();
    let done = std::thread::spawn(move || {
        app::supervise::run_with(
            Pipe(rx, Vec::new(), 0),
            sink,
            &progress_in,
            move |carry, _restarted, _parent| {
                let mut command = Command::new("/bin/sh");
                command.arg(log_dir.join("child.sh"));
                command.args(carry.child_args(&given));
                command.env("LOGDIR", &log_dir);
                command.stdin(Stdio::piped()).stdout(Stdio::null());
                command
            },
        )
        .unwrap()
    });
    Stand {
        dir,
        input: Some(tx),
        done,
        recorder,
        progress_dir,
    }
}

impl Stand {
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    fn wait_for(&self, text: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if self.log().contains(text) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("never saw {text:?} in\n{}", self.log());
    }

    fn say(&self, line: &str) {
        self.input.as_ref().unwrap().send(line.to_string()).unwrap();
    }

    /// Waits for the supervisor to end: its exit code, and the log of the children after it.
    fn finish(self) -> (i32, String) {
        let code = self.done.join().unwrap();
        let log = std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        (code, log)
    }

    /// The program that started the supervisor goes away: its stdin ends.
    fn end_input(&mut self) {
        self.input = None;
    }

    /// Waits until the supervisor has said `n` events called `name`.
    fn wait_for_events(&self, name: &str, n: usize) -> Vec<Value> {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let seen = self.recorder.named(name);
            if seen.len() >= n {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("fewer than {n} {name} events: {:?}", self.recorder.all());
    }

    /// The files the supervisor has made for the children's progress, now.
    fn progress_files(&self) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&self.progress_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }
}

#[test]
fn backfill_turned_on_by_a_command_stays_on_after_a_child_that_waited_too_long_ends() {
    let s = stand(&[76, 0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("backfill on");
    s.wait_for("0 got backfill on");
    s.say("die");
    s.wait_for("start 1");
    assert!(
        s.log().contains("start 1 progress=[] --index i --backfill"),
        "{}",
        s.log()
    );
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn backfill_turned_off_by_a_command_stays_off_after_a_restart_over_the_memory_limit() {
    let s = stand(&[75, 0], &["--index", "i", "--backfill"]);
    s.wait_for("start 0 progress=[] --index i --backfill");
    s.say("backfill off");
    s.wait_for("0 got backfill off");
    s.say("die");
    s.wait_for("start 1");
    assert!(
        !s.log().contains("start 1 progress=[] --index i --backfill"),
        "{}",
        s.log()
    );
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn a_command_said_while_the_child_is_ending_reaches_the_next_one_as_state() {
    // Said as the child goes: the line may die with it, but the state it carried is in the next child's start.
    let s = stand(&[76, 0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("die");
    s.say("backfill on");
    s.wait_for("start 1");
    // The second child is started either before or after the parent saw the line; it gets the line itself then.
    let log = s.log();
    assert!(
        log.contains("start 1 progress=[] --index i --backfill") || {
            s.wait_for("1 got backfill on");
            true
        },
        "{log}"
    );
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn a_stop_said_before_a_child_ends_with_75_is_not_lost_and_no_child_follows() {
    let s = stand(&[75, 0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("stop");
    s.wait_for("0 got stop");
    s.say("die");
    std::thread::sleep(Duration::from_millis(1500));
    let log = s.log();
    assert_eq!(s.done.join().unwrap(), 0);
    assert!(!log.contains("start 1"), "{log}");
}

#[test]
fn a_stop_reaches_a_child_that_was_not_reading_while_hundreds_of_lines_piled_up() {
    let s = stand_with(&[0], &["--index", "i"], 2);
    s.wait_for("start 0");
    for _ in 0..600 {
        s.say("sync");
    }
    s.say("stop");
    s.wait_for("0 got stop");
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn a_line_over_a_megabyte_is_skipped_and_the_next_one_still_arrives() {
    let s = stand(&[0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say(&"x".repeat(2 << 20));
    s.say("sync");
    s.wait_for("0 got sync");
    assert!(!s.log().contains("xxxx"));
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn the_wait_after_restarts_without_progress_is_cut_short_by_a_stop() {
    let s = stand(&[75, 75, 75, 0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("die");
    s.wait_for("start 1");
    s.say("die");
    // The third start would come 5 s later; a stop ends it at once.
    std::thread::sleep(Duration::from_millis(800));
    let before = Instant::now();
    s.say("stop");
    let log_before = s.log();
    assert!(!log_before.contains("start 2"), "{log_before}");
    assert_eq!(s.done.join().unwrap(), 0);
    assert!(before.elapsed() < Duration::from_secs(3));
}

// ---- the backoff wait, the end of stdin, signals, the queue and the progress file ----

#[test]
fn the_end_of_stdin_during_the_backoff_wait_starts_no_child() {
    let mut s = stand(&[75, 75, 75, 0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("die");
    s.wait_for("start 1");
    s.say("die");
    // The third start would come 5 s later.
    s.wait_for_events("restarting", 2);
    s.end_input();
    let (code, log) = s.finish();
    assert!(!log.contains("start 2"), "{log}");
    assert_eq!(code, 0);
}

#[test]
fn the_backoff_wait_is_cut_short_by_sync_changed_and_backfill_on() {
    for line in ["sync", r#"changed ["/a/b.py"]"#, "backfill on"] {
        let s = stand(&[75, 75, 0], &["--index", "i"]);
        s.wait_for("start 0");
        s.say("die");
        s.wait_for("start 1");
        s.say("die");
        let events = s.wait_for_events("restarting", 2);
        assert_eq!(events[1]["wait_seconds"], 5, "{events:?}");
        let said = Instant::now();
        s.say(line);
        s.wait_for("start 2");
        assert!(
            said.elapsed() < Duration::from_secs(3),
            "{line:?} did not cut the wait: {:?}",
            said.elapsed()
        );
        s.say("die");
        assert_eq!(s.done.join().unwrap(), 0, "{line:?}");
    }
}

#[test]
fn a_stop_ends_with_zero_also_when_the_child_died_by_a_signal() {
    let s = stand_codes(&["kill"], &["--index", "i"], 0, "");
    s.wait_for("start 0");
    s.say("stop");
    s.wait_for("0 got stop");
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn a_child_killed_by_a_signal_without_a_stop_is_started_again() {
    let s = stand_codes(&["kill", "0"], &["--index", "i"], 0, "");
    s.wait_for("start 0");
    s.say("die");
    s.wait_for("start 1");
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn after_the_end_of_stdin_a_restart_gives_zero_and_a_failure_gives_its_own_code() {
    for (code, wanted) in [("75", 0), ("76", 0), ("3", 3)] {
        let mut s = stand_codes(&[code], &["--index", "i"], 0, "");
        s.wait_for("start 0");
        s.say("die");
        s.end_input();
        assert_eq!(s.done.join().unwrap(), wanted, "child ended with {code}");
    }
}

#[test]
fn a_line_said_just_before_the_end_of_stdin_reaches_the_child() {
    let mut s = stand(&[0], &["--index", "i"]);
    s.wait_for("start 0");
    s.say("sync");
    s.end_input();
    let (code, log) = s.finish();
    assert_eq!(code, 0);
    assert!(log.contains("0 got sync"), "{log}");
}

#[test]
fn the_queue_for_a_child_that_is_not_reading_holds_four_megabytes_and_then_remembers_one_sync() {
    let s = stand_with(&[0], &["--index", "i"], 2);
    s.wait_for("start 0");
    // Eight lines of 900 KB: the first is being written to the child, at most four more fit in 4 MB, and the rest is
    // one `sync`.
    let big = format!("changed [\"/{}\"]", "x".repeat(900_000));
    for _ in 0..8 {
        s.say(&big);
    }
    s.say("stop");
    s.wait_for("0 got stop");
    let log = s.log();
    let changed = log.matches("got changed").count();
    assert!(changed <= 5, "{changed} of 8 big lines were queued:\n{log}");
    assert!(log.contains("got sync"), "{log}");
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn a_restart_that_finished_files_does_not_wait_and_one_that_did_not_does() {
    let writes = r#"echo 3 > "$SEARCH_ANYTHING_PROGRESS""#;
    let s = stand_codes(&["75", "75", "0"], &["--index", "i"], 0, writes);
    s.wait_for("start 0");
    s.say("die");
    s.wait_for("start 1");
    s.say("die");
    s.wait_for("start 2");
    let waits: Vec<_> = s
        .recorder
        .named("restarting")
        .iter()
        .map(|e| e["wait_seconds"].clone())
        .collect();
    assert_eq!(waits, [0, 0]);
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);

    let s = stand_codes(&["75", "75", "0"], &["--index", "i"], 0, "");
    s.wait_for("start 0");
    s.say("die");
    s.wait_for("start 1");
    s.say("die");
    let events = s.wait_for_events("restarting", 2);
    assert_eq!(events[1]["wait_seconds"], 5, "{events:?}");
    s.say("stop");
    assert_eq!(s.done.join().unwrap(), 0);
}

#[test]
fn the_progress_file_is_private_is_gone_after_it_is_read_and_when_the_supervisor_ends() {
    use std::os::unix::fs::PermissionsExt;
    let writes = r#"echo 3 > "$SEARCH_ANYTHING_PROGRESS""#;
    let s = stand_codes(&["75", "0"], &["--index", "i"], 0, writes);
    s.wait_for("start 0");
    let end = Instant::now() + Duration::from_secs(5);
    while s.progress_files().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let files = s.progress_files();
    assert_eq!(files.len(), 1, "{files:?}");
    let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    s.say("die");
    s.wait_for("start 1");
    // The first child's number was read and the file is gone: the second child finds an empty one.
    assert!(s.log().contains("start 1 progress=[] "), "{}", s.log());
    s.say("die");
    let dir = s.progress_dir.clone();
    assert_eq!(s.done.join().unwrap(), 0);
    let left: Vec<_> = std::fs::read_dir(dir).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_symlink_where_the_progress_file_would_go_is_never_written_through() {
    let s = stand_codes(&["0"], &["--index", "i"], 0, "");
    // The supervisor has not been given a name to plan for: whatever it makes, a link planted at every name it could
    // have used is replaced, not followed. The victim is a file of the person's.
    let victim = s.dir.path().join("victim");
    std::fs::write(&victim, "keep").unwrap();
    for n in 0..4 {
        let name = format!("search-anything-{}-{n}.progress", std::process::id());
        let _ = std::os::unix::fs::symlink(&victim, s.progress_dir.join(name));
    }
    s.wait_for("start 0");
    s.say("stop");
    s.say("die");
    assert_eq!(s.done.join().unwrap(), 0);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
}

#[test]
fn the_child_writes_its_progress_into_the_file_it_was_given_and_never_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    let run = |progress: &std::path::Path| {
        let status = Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
            .args(["index-service", "--linger", "0"])
            .arg("--index")
            .arg(dir.path().join("index"))
            .arg("--code-root")
            .arg(&code)
            .env("DIGUP_MODELS", dir.path().join("no-models"))
            .env("SEARCH_ANYTHING_PROGRESS", progress)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0));
    };
    let made = dir.path().join("made");
    std::fs::write(&made, "").unwrap();
    run(&made);
    assert_eq!(std::fs::read_to_string(&made).unwrap(), "0");

    let victim = dir.path().join("victim");
    std::fs::write(&victim, "keep").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    run(&link);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
}
