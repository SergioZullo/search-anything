//! `index-service --supervise`: a small parent that starts the indexing process and starts it again when it asks to be
//! (exit codes in `exit`). The parent never loads a model, so what stays in memory between two children is a few
//! megabytes. It hands its stdin to the child and lets the child write to the same stdout.
//!
//! On macOS the child starts through `/usr/sbin/taskpolicy -c utility`, which lowers its scheduling class for the whole
//! process. The child ends when the parent does: the pipe that carries stdin closes (a stop), and the child also looks
//! at who its parent is.

use crate::emit::{Sink, event};
use crate::error::{Error, Result};
use crate::exit;
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The variable that tells a child whose child it is: the parent's process id. The child ends when that changes.
pub const PARENT_VARIABLE: &str = "SEARCH_ANYTHING_PARENT";
/// A child that ends with a code of failure this many times within `CRASH_WINDOW` is not started again.
pub const MAX_CRASHES: usize = 3;
/// The window of `MAX_CRASHES`.
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// Lines of stdin waiting for a child that is starting or isn't reading: at most this many ...
const STDIN_QUEUE: usize = 256;
/// ... and at most this many bytes in all (256 lines of up to 1 MB would be 256 MB in a process meant to hold a few).
/// When either is used up nothing is lost: a `stop` and the backfill state are in the `Carry`, and any other line becomes
/// one `sync` for the child.
const STDIN_QUEUE_BYTES: usize = 4 << 20;

/// The variable that gives a child the file it writes how many files it finished into when it ends. The supervisor
/// reads it to tell a restart that went on from one that made no progress.
pub const PROGRESS_VARIABLE: &str = "SEARCH_ANYTHING_PROGRESS";
/// The wait before the third start in a row that made no progress; it doubles from there.
pub const BACKOFF_FIRST: Duration = Duration::from_secs(5);
/// The longest wait between two starts.
pub const BACKOFF_MAX: Duration = Duration::from_secs(300);

/// How long to wait before starting again, so that a child that asks to be restarted at once, over and over, doesn't
/// load the computer: nothing for the first restart without progress, then 5, 10, 20 ... up to 300 seconds.
#[derive(Debug, Default)]
pub struct Backoff {
    streak: u32,
}

impl Backoff {
    /// A child ended with `code`; `progressed` says it finished at least one file.
    pub fn after(&mut self, code: Option<i32>, progressed: bool) -> Duration {
        if matches!(code, Some(c) if c == exit::RESTART || c == exit::WAITED) && !progressed {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 0;
        }
        match self.streak {
            0 | 1 => Duration::ZERO,
            n => BACKOFF_FIRST
                .saturating_mul(1u32.checked_shl(n - 2).unwrap_or(u32::MAX))
                .min(BACKOFF_MAX),
        }
    }
}

/// What the supervisor does with an exit code.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Next {
    /// Done: exit with this code.
    End(i32),
    /// Start again; `restarted` says the child goes on after a restart over the memory limit.
    Again {
        /// Pass `--restarted`.
        restarted: bool,
    },
}

/// What to do after a child ended with `code` (`None`: killed by a signal).
pub fn next(code: Option<i32>, crashes: &mut Vec<Instant>, now: Instant) -> Next {
    match code {
        Some(c) if c == exit::RESTART => Next::Again { restarted: true },
        Some(c) if c == exit::WAITED => Next::Again { restarted: false },
        Some(c) if c == exit::DONE || c == exit::STOPPED => Next::End(c),
        other => {
            crashes.retain(|t| now.duration_since(*t) < CRASH_WINDOW);
            crashes.push(now);
            if crashes.len() >= MAX_CRASHES {
                Next::End(exit::FAILED)
            } else {
                // A crash in the middle of a file: what was committed stays, and the next child goes on from it.
                let _ = other;
                Next::Again { restarted: false }
            }
        }
    }
}

/// What the parent keeps of what stdin said, to give to every child that starts after the first. A child that ends
/// takes with it what it was told; this is what makes the next one start where the person left things.
///
/// - `backfill`: the last `backfill on` or `backfill off`. It decides the `--backfill` flag of the next child, so that a
///   restart neither turns off what the person turned on nor turns on again what they turned off.
/// - `stop` is kept for good: it reaches the child even when the queue is full, and after it no child is started.
/// - `sync` and `changed` need nothing kept for a new child: it begins with a sync of all the folders, which sees
///   whatever changed. For a child that is running, a line that could not be queued is one remembered `sync`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Carry {
    /// The last backfill state said on stdin; none while nothing was said.
    pub backfill: Option<bool>,
    /// A `stop` was said. It is kept for good: it ends the supervisor, and no child is started after it.
    pub stop: bool,
    /// A `sync` or `changed` could not be queued (the child isn't reading): one `sync` is said to the child instead.
    pub sync: bool,
    /// A `backfill` line could not be queued: the child is told the state in `backfill` instead.
    pub backfill_unsent: bool,
    /// A `sync`, a `changed` or `backfill on` was said since the flag was last cleared: work that should not wait for
    /// a backoff to end.
    pub wake: bool,
}

impl Carry {
    /// Takes note of one line of stdin.
    pub fn see(&mut self, line: &str) {
        match line.trim() {
            "backfill on" => self.backfill = Some(true),
            "backfill off" => self.backfill = Some(false),
            "stop" => self.stop = true,
            _ => {}
        }
        // Not parsed: a `changed` line can be a megabyte, and a badly formed one only wakes the supervisor for nothing.
        let line = line.trim();
        if matches!(line, "sync" | "sync code" | "backfill on") || line.starts_with("changed") {
            self.wake = true;
        }
    }

    /// The arguments for a child: those the parent was given, without the flags that are the parent's, and with
    /// `--backfill` as the person last left it.
    pub fn child_args(&self, args: &[String]) -> Vec<String> {
        let mut out: Vec<String> = args
            .iter()
            .filter(|a| *a != "--supervise" && *a != "--restarted")
            .filter(|a| self.backfill.is_none() || *a != "--backfill")
            .cloned()
            .collect();
        if self.backfill == Some(true) {
            out.push("--backfill".into());
        }
        out
    }
}

/// The command that starts a child: the same program with the same arguments but `--supervise`.
pub fn child_command(
    exe: &std::path::Path,
    args: &[String],
    restarted: bool,
    parent: u32,
    carry: &Carry,
) -> Command {
    let mut rest = carry.child_args(args);
    if restarted {
        rest.push("--restarted".into());
    }
    let mut command;
    if cfg!(target_os = "macos") && std::path::Path::new("/usr/sbin/taskpolicy").exists() {
        command = Command::new("/usr/sbin/taskpolicy");
        command.args(["-c", "utility"]).arg(exe);
    } else {
        command = Command::new(exe);
    }
    command.arg("index-service").args(rest);
    command.env(PARENT_VARIABLE, parent.to_string());
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
}

/// Where the progress files go: a folder only this user can write. On macOS `$TMPDIR` is one per user; elsewhere the
/// runtime folder (`XDG_RUNTIME_DIR`, mode 0700) and, without it, the index folder.
pub fn progress_dir(index: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        return std::env::temp_dir();
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => index.to_path_buf(),
    }
}

/// The longest a progress file is read: a number of files.
const PROGRESS_BYTES: u64 = 32;

/// The file one child writes how many files it finished into. Made by the supervisor, empty, and taken away when this
/// is dropped, so that none outlives the supervisor or the child it was made for.
struct ProgressFile {
    path: PathBuf,
}

impl ProgressFile {
    /// A new file in `dir`, readable and writable by this user only. It is made with `create_new`, so that a file or a
    /// link already there is never opened (a link is taken away and the file made again), and the folder is checked to
    /// be this user's and not writable by anybody else.
    fn create(dir: &Path, number: u64) -> std::io::Result<ProgressFile> {
        let path = dir.join(format!(
            "search-anything-{}-{number}.progress",
            std::process::id()
        ));
        let open = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
        };
        let file = match open() {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Left by a process that had this number before, or planted. Unlinking never follows a link.
                std::fs::remove_file(&path)?;
                open()?
            }
            other => other?,
        };
        let folder = std::fs::metadata(dir)?;
        let made = file.metadata()?;
        if folder.uid() != made.uid() || folder.permissions().mode() & 0o022 != 0 {
            let _ = std::fs::remove_file(&path);
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{} is not a folder only this user can write", dir.display()),
            ));
        }
        Ok(ProgressFile { path })
    }

    /// How many files the child said it finished; none if it said nothing that can be read.
    fn finished(&self) -> Option<u64> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
            .ok()?;
        let mut text = String::new();
        file.take(PROGRESS_BYTES).read_to_string(&mut text).ok()?;
        text.trim().parse().ok()
    }
}

impl Drop for ProgressFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// In the child: says how many files it finished, in the file the supervisor made for it. Never makes the file and
/// never follows a link to another.
pub fn write_progress(path: &Path, finished: usize) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    write!(file, "{finished}")
}

/// What the supervisor ends with when it stops starting children (a `stop`, or the end of its input) after a child that
/// ended with `code`: 0 when the child was asked to restart, or died by the signal that ended it, and its own code
/// when it failed.
fn code_after_stop(code: Option<i32>) -> i32 {
    match code {
        Some(c) if c == exit::RESTART || c == exit::WAITED => exit::DONE,
        Some(c) => c,
        None => exit::DONE,
    }
}

/// The parent. Returns its exit code.
pub fn run(args: &[String], sink: Arc<dyn Sink>) -> Result<i32> {
    let exe = std::env::current_exe().map_err(|e| Error::io("finding this program", e))?;
    let index = crate::args::Args::parse(args)?.index()?;
    let dir = progress_dir(&index);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err(Error::io("making the folder for the progress files", e));
    }
    let args = args.to_vec();
    run_with(
        std::io::BufReader::new(std::io::stdin()),
        sink,
        &dir,
        move |carry, restarted, parent| child_command(&exe, &args, restarted, parent, carry),
    )
}

/// `run` over any input and any way of starting a child (a test starts a stand-in).
pub fn run_with<R, F>(
    input: R,
    sink: Arc<dyn Sink>,
    progress_dir: &std::path::Path,
    mut start: F,
) -> Result<i32>
where
    R: std::io::BufRead + Send + 'static,
    F: FnMut(&Carry, bool, u32) -> Command,
{
    let mut input = input;
    let (lines_tx, lines_rx) = std::sync::mpsc::sync_channel::<String>(STDIN_QUEUE);
    let ended = Arc::new(AtomicBool::new(false));
    let carry = Arc::new(std::sync::Mutex::new(Carry::default()));
    // Bytes in the queue: added before a line is sent, taken off when it is received.
    let queued = Arc::new(AtomicUsize::new(0));
    {
        let ended = ended.clone();
        let carry = carry.clone();
        let queued = queued.clone();
        std::thread::spawn(move || {
            loop {
                let line = match crate::lines::read_line(&mut input, crate::lines::MAX_LINE) {
                    Ok(crate::lines::Line::Text(line)) => line,
                    // Over 1 MB: nothing a child understands; skipped without being kept.
                    Ok(crate::lines::Line::TooLong { .. }) => continue,
                    Ok(crate::lines::Line::End) | Err(_) => break,
                };
                // Noted before it is handed on, so a child that starts a moment later is started with it.
                let mut noted = carry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                noted.see(&line);
                // A full queue (in lines or in bytes) means a child that isn't reading. Nothing is dropped without a
                // trace: what the line said is already in the carry (`stop`, `backfill`), or becomes one `sync`.
                let size = line.len();
                let full = if queued.load(Ordering::SeqCst).saturating_add(size) > STDIN_QUEUE_BYTES
                {
                    Some(line)
                } else {
                    queued.fetch_add(size, Ordering::SeqCst);
                    match lines_tx.try_send(line) {
                        Err(std::sync::mpsc::TrySendError::Full(line)) => {
                            queued.fetch_sub(size, Ordering::SeqCst);
                            Some(line)
                        }
                        _ => None,
                    }
                };
                if let Some(line) = full {
                    match line.trim() {
                        "backfill on" | "backfill off" => noted.backfill_unsent = true,
                        "stop" => {}
                        _ => noted.sync = true,
                    }
                }
            }
            ended.store(true, Ordering::SeqCst);
        });
    }
    let mut crashes = Vec::new();
    let mut backoff = Backoff::default();
    let mut restarted = false;
    let me = std::process::id();
    let mut numbers = 0u64;
    let mut progress_said = false;
    loop {
        let now_carried = {
            let mut c = carry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // A child begins with a sync of everything and takes the backfill state from its arguments.
            c.sync = false;
            c.backfill_unsent = false;
            *c
        };
        if now_carried.stop {
            return Ok(exit::DONE);
        }
        // One file for each child, made here and taken away when the child's number has been read.
        numbers += 1;
        let progress = match ProgressFile::create(progress_dir, numbers) {
            Ok(file) => Some(file),
            Err(e) => {
                if !std::mem::replace(&mut progress_said, true) {
                    sink.emit(&event(
                        "error",
                        json!({"message": format!("couldn't make the file that says how far a restart got: {e}; every restart will count as one that got nowhere"), "fatal": false}),
                    ));
                }
                None
            }
        };
        let mut command = start(&now_carried, restarted, me);
        match &progress {
            Some(file) => command.env(PROGRESS_VARIABLE, &file.path),
            None => command.env_remove(PROGRESS_VARIABLE),
        };
        let mut child = command
            .spawn()
            .map_err(|e| Error::io("starting the indexing process", e))?;
        let mut stdin = child.stdin.take();
        let mut told_stop = false;
        let code = loop {
            // Whether the input had ended is read BEFORE the queue is emptied: the reader sets it after its last line
            // is sent, so a line that came with the end is in the queue by now and is handed on below, not lost.
            let was_ended = ended.load(Ordering::SeqCst);
            // Hand on what stdin said; the end of stdin closes the child's, which is a stop.
            while let Ok(line) = lines_rx.try_recv() {
                queued.fetch_sub(line.len(), Ordering::SeqCst);
                if let Some(pipe) = stdin.as_mut()
                    && (writeln!(pipe, "{line}").and_then(|()| pipe.flush())).is_err()
                {
                    stdin = None;
                }
            }
            // What could not be queued is said here: a `stop` always, one `sync`, the backfill state.
            let (stop, sync, backfill) = {
                let mut c = carry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let backfill = std::mem::take(&mut c.backfill_unsent)
                    .then_some(c.backfill)
                    .flatten();
                (c.stop, std::mem::take(&mut c.sync), backfill)
            };
            if let Some(pipe) = stdin.as_mut() {
                let mut say = |text: &str| writeln!(pipe, "{text}").and_then(|()| pipe.flush());
                let mut failed = false;
                if let Some(on) = backfill {
                    failed |= say(if on { "backfill on" } else { "backfill off" }).is_err();
                }
                if sync {
                    failed |= say("sync").is_err();
                }
                if stop && !told_stop {
                    told_stop = true;
                    failed |= say("stop").is_err();
                }
                if failed {
                    stdin = None;
                }
            }
            if was_ended {
                stdin = None;
            }
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(Error::io("waiting for the indexing process", e)),
            }
        };
        let stopping = |carry: &std::sync::Mutex<Carry>| {
            ended.load(Ordering::SeqCst)
                || carry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stop
        };
        match next(code, &mut crashes, Instant::now()) {
            Next::End(code) => {
                if code == exit::FAILED && !matches!(code, 0) && crashes.len() >= MAX_CRASHES {
                    sink.emit(&event(
                        "error",
                        json!({"message": "the indexing process failed three times in a minute; not starting it again", "fatal": true}),
                    ));
                }
                return Ok(code);
            }
            Next::Again { restarted: r } => {
                restarted = r;
                if stopping(&carry) {
                    // Stopped (or the input is gone): no child is started. A child that failed gives its own code.
                    return Ok(code_after_stop(code));
                }
                let progressed = progress
                    .as_ref()
                    .and_then(ProgressFile::finished)
                    .is_some_and(|n| n > 0);
                // Read; the file goes now, not at the end of the wait.
                drop(progress);
                let wait = backoff.after(code, progressed);
                sink.emit(&event(
                    "restarting",
                    json!({"after": code, "restarted": r, "wait_seconds": wait.as_secs()}),
                ));
                // Interrupted by a stop, by the end of the input, and by what asks for work: a file the person just
                // saved must not wait five minutes for a child that can't get anywhere.
                let until = Instant::now() + wait;
                carry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .wake = false;
                while Instant::now() < until
                    && !stopping(&carry)
                    && !carry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .wake
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                // Stopped or ended while waiting: no child at all.
                if stopping(&carry) {
                    return Ok(code_after_stop(code));
                }
            }
        }
    }
}

/// In the child: ends the run when the parent is gone (its process id changes to 1 or whatever adopted it).
pub fn watch_parent(shared: Arc<crate::indexer::Shared>) {
    let Some(expected) = std::env::var(PARENT_VARIABLE)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    else {
        return;
    };
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if std::os::unix::process::parent_id() != expected {
                shared.stop.stop();
                return;
            }
        }
    });
}

#[allow(dead_code)]
fn _keep(_: &mut dyn Read, _: &mut Child) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_backfill_said_decides_the_flag_of_the_next_child() {
        let given: Vec<String> = ["--index", "i", "--backfill", "--supervise"]
            .map(String::from)
            .to_vec();
        let mut carry = Carry::default();
        assert_eq!(carry.child_args(&given), ["--index", "i", "--backfill"]);
        carry.see("backfill off");
        assert_eq!(carry.child_args(&given), ["--index", "i"]);
        carry.see("sync");
        carry.see("backfill on");
        assert_eq!(carry.child_args(&given), ["--index", "i", "--backfill"]);
    }

    #[test]
    fn restarts_without_progress_wait_longer_each_time_up_to_five_minutes_and_progress_resets() {
        let mut b = Backoff::default();
        let waits: Vec<u64> = (0..10)
            .map(|_| b.after(Some(75), false).as_secs())
            .collect();
        assert_eq!(waits, [0, 5, 10, 20, 40, 80, 160, 300, 300, 300]);
        assert_eq!(b.after(Some(76), true), Duration::ZERO);
        assert_eq!(b.after(Some(75), false), Duration::ZERO);
        assert_eq!(b.after(Some(75), false), BACKOFF_FIRST);
        assert_eq!(b.after(Some(1), false), Duration::ZERO);
    }

    #[test]
    fn exit_codes_decide() {
        let now = Instant::now();
        let mut crashes = Vec::new();
        assert_eq!(next(Some(0), &mut crashes, now), Next::End(0));
        assert_eq!(next(Some(77), &mut crashes, now), Next::End(77));
        assert_eq!(
            next(Some(75), &mut crashes, now),
            Next::Again { restarted: true }
        );
        assert_eq!(
            next(Some(76), &mut crashes, now),
            Next::Again { restarted: false }
        );
        assert!(crashes.is_empty());
    }

    #[test]
    fn three_crashes_in_a_minute_end_it_and_old_ones_do_not_count() {
        let t = Instant::now();
        let mut crashes = Vec::new();
        assert_eq!(
            next(None, &mut crashes, t),
            Next::Again { restarted: false }
        );
        assert_eq!(
            next(Some(1), &mut crashes, t + Duration::from_secs(1)),
            Next::Again { restarted: false }
        );
        assert_eq!(
            next(Some(1), &mut crashes, t + Duration::from_secs(2)),
            Next::End(1)
        );
        let mut crashes = Vec::new();
        next(None, &mut crashes, t);
        next(None, &mut crashes, t + Duration::from_secs(1));
        assert_eq!(
            next(None, &mut crashes, t + Duration::from_secs(100)),
            Next::Again { restarted: false }
        );
    }

    #[test]
    fn the_child_runs_through_taskpolicy_on_a_mac_and_loses_the_supervise_flag() {
        let command = child_command(
            std::path::Path::new("/x/engine"),
            &["--supervise".into(), "--index".into(), "i".into()],
            true,
            7,
            &Carry::default(),
        );
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.contains(&"--supervise".to_string()));
        assert!(args.contains(&"--restarted".to_string()));
        if cfg!(target_os = "macos") {
            assert_eq!(command.get_program(), "/usr/sbin/taskpolicy");
            assert_eq!(&args[..3], ["-c", "utility", "/x/engine"]);
        }
    }
}
