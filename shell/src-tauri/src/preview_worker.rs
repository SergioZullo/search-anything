//! The colors of a preview are made by another process: the shell's own program started with a hidden argument, one
//! request at a time, JSON lines on stdin and stdout. The syntax library can loop for ever on some text (found by an audit,
//! 2026-12-11: a comment that ends on the line after the one it began on, in several languages), no deadline can stop code
//! that never comes back to look at it, and a thread can't be killed. A process can.
//!
//! The shell (the parent) checks the path, reads the file and keeps every safety rule in preview.rs; the worker gets only
//! text and a name and answers with classes. No answer in time: the worker is killed and the preview is plain text; the
//! next request starts a new one. A newer request for the same window kills the one running for an older. The worker ends
//! itself after `IDLE_EXIT` without a request and when its stdin closes, so its memory (the syntaxes, about 25 MB) goes back
//! to the system, and the shell itself never loads the syntaxes.

use crate::preview::{self, FileText, Options, PreviewError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// The argument that makes the program a worker. Handled first thing in `main`, before Tauri, the single-instance check or
/// any window.
pub const ARG: &str = "--preview-worker";
/// The worker ends itself after this long without a request.
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// A started worker says "ready" within this long, or the preview is plain.
const READY_WAIT: Duration = Duration::from_millis(1_500);
/// How often the parent looks at the clock and at newer requests while the worker works.
const POLL: Duration = Duration::from_millis(10);
/// Past the coloring's own budget the worker gets this long to send the reply (serializing a long file takes a few
/// milliseconds) before it is taken to be stuck. The first reply's is short: 150 + 75 ms is the longest a person waits on a
/// stuck file. The second's is longer, 2 s + 300 ms, because the reply is bigger.
const QUICK_MARGIN: Duration = Duration::from_millis(75);
const FULL_MARGIN: Duration = Duration::from_millis(300);
/// An overtaken request is let finish if it has run for less than this: most are done in a few milliseconds, and killing
/// the worker for each would start a new one (about 20 ms and 20 MB of syntaxes to load again) for every arrow-key repeat.
/// One that has run longer is killed. A worker that has answered nothing yet may still be loading the syntaxes (killing it
/// would only start the same work again), so it gets `STALE_KILL_COLD`.
const STALE_KILL_AFTER: Duration = Duration::from_millis(100);
const STALE_KILL_COLD: Duration = Duration::from_millis(500);
/// How many files that stopped a worker are remembered (by path, change time and size), so that they are not tried again.
const KILLED_KEPT: usize = 32;

// MARK: The worker's side

/// What the parent asks for: the text of a file and its name.
#[derive(Serialize, Deserialize)]
struct Request {
    id: u64,
    name: String,
    text: String,
    encoding: String,
    truncated: bool,
    around: Option<usize>,
    format: bool,
    budget_ms: u64,
}

#[derive(Serialize)]
struct Answer<'a> {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<&'a preview::Preview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn say(line: &str) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
}

/// The worker's whole life: say "ready", answer requests one at a time, end when stdin closes or nothing comes for
/// `IDLE_EXIT`. Runs in the process started with `ARG`.
pub fn run() {
    // stdin is read on a thread so that the wait for the next request can run out.
    let (sender, requests) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            let read = stdin.lock().read_line(&mut line);
            match read {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    if !say("{\"ready\":true}") {
        return;
    }
    while let Ok(line) = requests.recv_timeout(IDLE_EXIT) {
        let answer = match serde_json::from_str::<Request>(&line) {
            Ok(request) => {
                let options = Options { around: request.around, format: request.format };
                let done = preview::compute(
                    Path::new(&request.name),
                    request.text,
                    &request.encoding,
                    request.truncated,
                    &options,
                    Duration::from_millis(request.budget_ms),
                    &|| false,
                );
                match done {
                    Ok(preview) => serde_json::to_string(&Answer { id: request.id, preview: Some(&preview), error: None }),
                    Err(error) => serde_json::to_string(&Answer { id: request.id, preview: None, error: Some(error.to_string()) }),
                }
            }
            Err(error) => serde_json::to_string(&Answer { id: 0, preview: None, error: Some(error.to_string()) }),
        };
        let Ok(answer) = answer else { continue };
        if !say(&answer) {
            return;
        }
    }
}

// MARK: The parent's side

struct Worker {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<String>,
    /// Requests answered so far: a worker's first request also pays for compiling the syntax it needs (about 120 ms for
    /// TypeScript, more when the machine is busy).
    served: u32,
}

impl Worker {
    fn start(mut command: Command) -> Option<Worker> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let worker = Worker { child, stdin, replies, served: 0 };
        // The first line says it is ready; a worker that doesn't is dropped (and killed) here.
        match worker.replies.recv_timeout(READY_WAIT) {
            Ok(line) if line.contains("ready") => Some(worker),
            _ => None,
        }
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A file as the list of those that stopped a worker knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    length: u64,
}

impl FileKey {
    pub fn of(file: &FileText) -> FileKey {
        FileKey { path: file.real.clone(), modified: file.modified, length: file.length }
    }
}

/// What a request came to.
#[derive(Debug)]
pub enum Outcome {
    /// The worker's preview.
    Reply(Value),
    /// No colors: the worker could not be used, ran out of time (and was killed), or the file did so before.
    Plain,
    /// A newer request for the window was made; the worker, if it was running this one, was killed.
    Cancelled,
}

/// The one worker and who may use it. Requests wait in turn; the newest request of a window is the only one of it that
/// still runs, so holding an arrow key leaves one coloring going, not a pile.
pub struct Pool {
    slot: Mutex<Option<Worker>>,
    /// The newest ticket of each window.
    newest: Mutex<HashMap<String, u64>>,
    counter: AtomicU64,
    killed: Mutex<VecDeque<FileKey>>,
    command: fn() -> Command,
    /// How many workers were ever started (the tests and the measurement look at it).
    started: AtomicU64,
}

impl Pool {
    pub fn new(command: fn() -> Command) -> Pool {
        Pool {
            slot: Mutex::new(None),
            newest: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
            killed: Mutex::new(VecDeque::new()),
            command,
            started: AtomicU64::new(0),
        }
    }

    /// A new number for `window`'s next preview. It makes older ones of the window stale: the shell gives the numbers out,
    /// so that a window opened later (its page counting from 0) can't cancel another's.
    pub fn ticket(&self, window: &str) -> u64 {
        let ticket = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.newest.lock().unwrap_or_else(PoisonError::into_inner).insert(window.to_string(), ticket);
        ticket
    }

    fn is_stale(&self, window: &str, ticket: u64) -> bool {
        self.newest.lock().unwrap_or_else(PoisonError::into_inner).get(window) != Some(&ticket)
    }

    fn was_killed(&self, key: &FileKey) -> bool {
        self.killed.lock().unwrap_or_else(PoisonError::into_inner).contains(key)
    }

    fn remember_killed(&self, key: FileKey) {
        let mut killed = self.killed.lock().unwrap_or_else(PoisonError::into_inner);
        if killed.len() >= KILLED_KEPT {
            killed.pop_front();
        }
        killed.push_back(key);
    }

    /// Whether a worker is running now (it ends itself when idle, so this can be true for up to `IDLE_EXIT` after use).
    #[cfg(test)]
    pub fn has_worker(&self) -> bool {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner).as_mut().is_some_and(Worker::alive)
    }

    /// Asks the worker for the colors of `file`, for `window`'s preview number `ticket`, within `budget` (its own deadline)
    /// plus the margin before it is taken to be stuck.
    pub fn run(&self, window: &str, ticket: u64, file: &FileText, options: &Options, budget: Duration, full: bool) -> Outcome {
        let key = FileKey::of(file);
        if self.was_killed(&key) {
            return Outcome::Plain;
        }
        // In turn. A request that waited and was overtaken is not run.
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_stale(window, ticket) {
            return Outcome::Cancelled;
        }
        let request = Request {
            id: ticket,
            name: file.real.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            text: file.text.clone(),
            encoding: file.encoding.clone(),
            truncated: file.truncated,
            around: options.around,
            format: options.format,
            budget_ms: budget.as_millis() as u64,
        };
        let Ok(line) = serde_json::to_string(&request) else { return Outcome::Plain };
        let limit = budget + if full { FULL_MARGIN } else { QUICK_MARGIN };
        // Twice at most: a worker that ended itself a moment ago is found out by the send failing.
        for _ in 0..2 {
            if !slot.as_mut().is_some_and(Worker::alive) {
                *slot = Worker::start((self.command)());
                if slot.is_some() {
                    self.started.fetch_add(1, Ordering::SeqCst);
                }
            }
            let Some(worker) = slot.as_mut() else { return Outcome::Plain };
            if writeln!(worker.stdin, "{line}").and_then(|()| worker.stdin.flush()).is_err() {
                *slot = None;
                continue;
            }
            let sent = Instant::now();
            loop {
                match worker.replies.recv_timeout(POLL) {
                    Ok(reply) => {
                        let Ok(value) = serde_json::from_str::<Value>(&reply) else { continue };
                        if value.get("id").and_then(Value::as_u64) != Some(ticket) {
                            continue;
                        }
                        worker.served += 1;
                        if self.is_stale(window, ticket) {
                            return Outcome::Cancelled;
                        }
                        return match value.get("preview") {
                            Some(preview) => Outcome::Reply(preview.clone()),
                            None => Outcome::Plain,
                        };
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if self.is_stale(window, ticket) && sent.elapsed() > if worker.served > 0 { STALE_KILL_AFTER } else { STALE_KILL_COLD } {
                            *slot = None; // dropped: killed
                            return Outcome::Cancelled;
                        }
                        if sent.elapsed() > limit {
                            // Remembered as a file that stops workers when it is certain: the long wait was for nothing, or a
                            // worker that had already answered was stuck. A first request that ran out of time may only
                            // have met a busy machine.
                            let certain = full || worker.served > 0;
                            *slot = None;
                            if certain {
                                self.remember_killed(key);
                            }
                            return Outcome::Plain;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        // It went before answering: crashed, or ended itself just then. Not the file's fault by itself.
                        *slot = None;
                        break;
                    }
                }
            }
        }
        Outcome::Plain
    }
}

fn worker_command() -> Command {
    #[cfg(test)]
    let exe = test_exe();
    #[cfg(not(test))]
    let exe = std::env::current_exe().unwrap_or_default();
    let mut command = Command::new(exe);
    command.arg(ARG);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

/// In the tests the running program is the test harness, which isn't a worker: the program built beside it is.
#[cfg(test)]
fn test_exe() -> PathBuf {
    let here = std::env::current_exe().unwrap_or_default();
    let beside = here.parent().and_then(Path::parent).map(|dir| dir.join(format!("digup-shell{}", std::env::consts::EXE_SUFFIX)));
    beside.unwrap_or_default()
}

pub fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(worker_command))
}

/// What `preview_text` does, off the main thread: the file read here with every rule, its colors from the worker.
pub fn preview(window: &str, path: &str, roots: &[PathBuf], skipped: &[PathBuf], options: &Options, full: bool, ticket: Option<u64>)
    -> Result<Value, String> {
    let file = preview::read_for_preview(path, roots, skipped).map_err(|error| error.to_string())?;
    preview_file_text(pool(), window, &file, options, full, ticket)
}

fn preview_file_text(pool: &Pool, window: &str, file: &FileText, options: &Options, full: bool, ticket: Option<u64>) -> Result<Value, String> {
    // The first reply takes a new ticket (and so ends what an older one of the window was doing); the follow-up uses the
    // first reply's, and is cancelled if another was made since.
    let ticket = match (full, ticket) {
        (true, Some(ticket)) => ticket,
        _ => pool.ticket(window),
    };
    let budget = if full { preview::FULL_BUDGET } else { preview::HIGHLIGHT_BUDGET };
    let mut value = match pool.run(window, ticket, file, options, budget, full) {
        Outcome::Reply(value) => value,
        Outcome::Cancelled => return Err(PreviewError::Cancelled.to_string()),
        Outcome::Plain => {
            serde_json::to_value(preview::plain_preview(&file.real, &file.text, &file.encoding, file.truncated, options))
                .map_err(|error| error.to_string())?
        }
    };
    if let Value::Object(map) = &mut value {
        map.insert("ticket".into(), ticket.into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, text: &str) -> FileText {
        FileText {
            real: PathBuf::from(format!("/nowhere/{name}")),
            text: text.to_string(),
            encoding: "utf-8".into(),
            truncated: false,
            length: text.len() as u64,
            modified: None,
        }
    }

    /// A worker that says ready and never answers.
    fn silent() -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo '{\"ready\":true}'; while read line; do sleep 30; done"]);
        command
    }

    /// A worker that doesn't start.
    fn missing() -> Command {
        Command::new("/nonexistent/worker")
    }

    /// A worker that never says ready.
    fn mute() -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        command
    }

    fn real() -> Command {
        worker_command()
    }

    /// Tests with the real worker take turns: timed against each other on two test threads they would measure each other's
    /// processor use (a debug build's worker is slow) and not the pool.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn language(value: &Value) -> &str {
        value.get("language").and_then(Value::as_str).unwrap_or("")
    }

    const HANG_HTML: &str = "<script>\nfunction f(x) {\n  return x /* why\n  */ + 1;\n}\n</script>\n";

    #[test]
    fn a_worker_that_never_answers_is_killed_and_the_answer_is_plain_text_within_the_margin() {
        let pool = Pool::new(silent);
        let started = Instant::now();
        let value = preview_file_text(&pool, "main", &file("a.js", "let a = 1;\n"), &Options::default(), false, None).unwrap();
        assert!(started.elapsed() < Duration::from_millis(600), "{:?}", started.elapsed());
        assert_eq!(value["highlighted"], false);
        assert_eq!(value["lines"][0], "let a = 1;");
        assert!(!pool.has_worker(), "the stuck worker was left running");
    }

    #[test]
    fn a_file_that_certainly_stopped_a_worker_is_not_tried_again() {
        let pool = Pool::new(silent);
        let stuck = file("b.js", "x\n");
        // The second request's wait is certain evidence (the first request's of a fresh worker may only be a busy machine).
        let ticket = pool.ticket("main");
        assert!(matches!(pool.run("main", ticket, &stuck, &Options::default(), Duration::from_millis(50), true), Outcome::Plain));
        let started = Instant::now();
        preview_file_text(&pool, "main", &stuck, &Options::default(), false, None).unwrap();
        assert!(started.elapsed() < Duration::from_millis(50), "{:?}", started.elapsed());
        assert_eq!(pool.started.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_first_quick_request_that_runs_out_is_not_held_against_the_file() {
        let pool = Pool::new(silent);
        let slow = file("c.js", "x\n");
        preview_file_text(&pool, "main", &slow, &Options::default(), false, None).unwrap();
        assert!(!pool.was_killed(&FileKey::of(&slow)));
    }

    #[test]
    fn the_list_of_stopped_files_stays_bounded() {
        let pool = Pool::new(silent);
        for at in 0..KILLED_KEPT + 5 {
            pool.remember_killed(FileKey::of(&file(&format!("f{at}"), "x")));
        }
        assert_eq!(pool.killed.lock().unwrap().len(), KILLED_KEPT);
        assert!(!pool.was_killed(&FileKey::of(&file("f0", "x"))));
    }

    #[test]
    fn a_worker_that_cannot_start_or_never_says_ready_gives_plain_text() {
        for command in [missing as fn() -> Command, mute] {
            let pool = Pool::new(command);
            let value = preview_file_text(&pool, "main", &file("a.rs", "fn a() {}\n"), &Options::default(), false, None).unwrap();
            assert_eq!(value["highlighted"], false);
            assert_eq!(value["total_lines"], 1);
        }
    }

    #[test]
    fn a_newer_request_of_the_window_kills_the_one_running() {
        let pool = std::sync::Arc::new(Pool::new(silent));
        let older = {
            let pool = pool.clone();
            std::thread::spawn(move || {
                let ticket = pool.ticket("main");
                pool.run("main", ticket, &file("c.js", "y\n"), &Options::default(), Duration::from_secs(2), true)
            })
        };
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        pool.ticket("main");
        assert!(matches!(older.join().unwrap(), Outcome::Cancelled));
        assert!(started.elapsed() < Duration::from_millis(700), "{:?}", started.elapsed());
        assert!(!pool.has_worker());
    }

    #[test]
    fn another_windows_tickets_do_not_cancel_this_ones() {
        let pool = Pool::new(silent);
        let mine = pool.ticket("main");
        pool.ticket("panel");
        pool.ticket("panel");
        assert!(!pool.is_stale("main", mine));
        pool.ticket("main");
        assert!(pool.is_stale("main", mine));
    }

    #[test]
    fn a_request_that_waited_for_its_turn_and_was_overtaken_is_not_run() {
        let pool = std::sync::Arc::new(Pool::new(silent));
        let first = {
            let pool = pool.clone();
            std::thread::spawn(move || {
                let ticket = pool.ticket("main");
                pool.run("main", ticket, &file("d.js", "1\n"), &Options::default(), Duration::from_millis(100), false)
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        let waiting = {
            let pool = pool.clone();
            std::thread::spawn(move || {
                let ticket = pool.ticket("main");
                pool.ticket("main"); // overtaken at once
                pool.run("main", ticket, &file("e.js", "2\n"), &Options::default(), Duration::from_millis(100), false)
            })
        };
        assert!(matches!(waiting.join().unwrap(), Outcome::Cancelled));
        first.join().unwrap();
        assert!(pool.started.load(Ordering::SeqCst) <= 1, "a second worker was started");
    }

    #[test]
    fn the_real_worker_colors_a_file() {
        let _turn = alone();
        let pool = Pool::new(real);
        let value = preview_file_text(&pool, "main", &file("a.cs", "public class A { }\n"), &Options::default(), false, None).unwrap();
        assert_eq!(language(&value), "C#");
        assert_eq!(value["highlighted"], true);
        assert!(value["lines"][0].is_array(), "{value}");
        assert!(value["ticket"].is_u64());
    }

    #[test]
    fn the_sample_that_hung_the_highlighter_answers_with_text_in_every_kind_of_file() {
        let _turn = alone();
        let pool = Pool::new(real);
        // The worker is started and has colored something first: a stuck file is what is timed, not the start.
        preview_file_text(&pool, "main", &file("warm.rs", "fn a() {}\n"), &Options::default(), false, None).unwrap();
        let js = "function f(x) {\n  return x /* why\n  */ + 1;\n}\n";
        let cases = [("a.js", js), ("a.html", HANG_HTML), ("a.md", "# t\n\n```js\nfunction f(x) {\n  return x /* why\n  */ + 1;\n}\n```\n"),
                     ("a.cshtml", "<script>\nreturn x /* why\n  */ + 1;\n</script>\n@{ var a = 1; }\n")];
        for (name, text) in cases {
            let started = Instant::now();
            let value = preview_file_text(&pool, "main", &file(name, text), &Options::default(), false, None).unwrap();
            let took = started.elapsed();
            // Plain text or colors, but the text is all there and it came back in time (a start of a new worker included).
            let shown: Vec<String> = value["lines"].as_array().unwrap().iter()
                .map(|line| match line { Value::String(text) => text.clone(), tokens => tokens.as_array().unwrap().iter().map(|t| t[1].as_str().unwrap()).collect() })
                .collect();
            assert_eq!(shown, text.lines().collect::<Vec<_>>(), "{name}");
            assert!(took < Duration::from_millis(300), "{name}: {took:?}");
        }
    }

    #[test]
    fn the_real_worker_ends_when_its_stdin_closes() {
        let mut child = real().stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("worker started");
        let child_id = child.id();
        drop(child.stdin.take());
        let started = Instant::now();
        loop {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(3), "worker {child_id} still running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn out(command: &str, args: &[&str]) -> String {
        let output = Command::new(command).args(args).output().expect("command ran");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn footprint(pid: u32) -> String {
        out("/usr/bin/footprint", &["-p", &pid.to_string()]).lines().find(|line| line.contains("Footprint:")).unwrap_or("none").trim().to_string()
    }

    fn threads(pid: u32) -> usize {
        out("/bin/ps", &["-M", "-p", &pid.to_string()]).lines().count().saturating_sub(2)
    }

    fn children(pid: u32) -> Vec<u32> {
        out("/usr/bin/pgrep", &["-P", &pid.to_string()]).lines().filter_map(|line| line.trim().parse().ok()).collect()
    }

    fn cpu(pid: u32) -> String {
        out("/bin/ps", &["-o", "pcpu=", "-p", &pid.to_string()]).trim().to_string()
    }

    /// `cargo test --release preview_worker::tests::measure_worker -- --ignored --nocapture --test-threads=1`: 200 quick
    /// selections made as fast as an arrow key repeats (every 8 ms, each overtaking the last), then what is left: children,
    /// threads, processor, and the footprint of this process and of the worker before, while in use and after. Ends with a
    /// wait for the worker's own end (it leaves after `IDLE_EXIT`); every wait has a limit.
    #[test]
    #[ignore = "a measurement of about 80 s; run by hand in release, under taskpolicy"]
    fn measure_worker() {
        let me = std::process::id();
        let pool = std::sync::Arc::new(Pool::new(real));
        let big = "public class A { string s = \"x\"; /* c */ int B(int x) { return x + 1; } }\n".repeat(400);
        println!("before: me {} | threads {} | children {:?}", footprint(me), threads(me), children(me));
        let began = Instant::now();
        let mut handles = Vec::new();
        for at in 0..200 {
            let pool = pool.clone();
            let text = big.clone();
            handles.push(std::thread::spawn(move || {
                let value = preview_file_text(&pool, "main", &file(&format!("f{at}.cs"), &text), &Options::default(), false, None);
                value.is_ok()
            }));
            std::thread::sleep(Duration::from_millis(8));
            if at == 100 {
                let child = children(me);
                println!("in use: me {} | threads {} | children {:?} | worker {}", footprint(me), threads(me), child,
                         child.first().map_or("none".into(), |pid| footprint(*pid)));
            }
        }
        let answered = handles.into_iter().filter_map(|handle| handle.join().ok()).filter(|ok| *ok).count();
        let child = children(me);
        println!("after 200 selections ({:?}, {answered} answered): me {} | threads {} | cpu {}% | children {:?} | worker {} | started {}",
                 began.elapsed(), footprint(me), threads(me), cpu(me), child, child.first().map_or("none".into(), |pid| footprint(*pid)),
                 pool.started.load(Ordering::SeqCst));
        let waited = Instant::now();
        while !children(me).is_empty() && waited.elapsed() < Duration::from_secs(75) {
            std::thread::sleep(Duration::from_secs(1));
        }
        // The pool still holds the dead worker's handle; asking it clears that.
        println!("after the worker's own end ({:?}): me {} | threads {} | cpu {}% | children {:?} | worker alive in pool {}", waited.elapsed(),
                 footprint(me), threads(me), cpu(me), children(me), pool.has_worker());
    }

    /// Run by hand in release (`cargo test --release holding_the_arrow -- --ignored`): a debug build's worker is slower than the
    /// first reply's time limit once another test uses the second processor, and then every selection is a kill.
    #[test]
    #[ignore = "timing of a release build; run by hand"]
    fn holding_the_arrow_key_does_not_start_a_worker_for_every_selection() {
        let _turn = alone();
        let pool = std::sync::Arc::new(Pool::new(real));
        let text = "public class A { string s = \"x\"; int B(int x) { return x + 1; } }\n".repeat(20);
        // Warm: the worker has loaded what the selections need, so they are as quick as they are in use.
        preview_file_text(&pool, "main", &file("warm.cs", &text), &Options::default(), false, None).unwrap();
        let mut handles = Vec::new();
        for at in 0..60 {
            let (pool, text) = (pool.clone(), text.clone());
            handles.push(std::thread::spawn(move || preview_file_text(&pool, "main", &file(&format!("k{at}.cs"), &text), &Options::default(), false, None)));
            std::thread::sleep(Duration::from_millis(8));
        }
        for handle in handles {
            let _ = handle.join().unwrap();
        }
        let started = pool.started.load(Ordering::SeqCst);
        assert!(started <= 4, "{started} workers were started for 60 selections");
    }
}
