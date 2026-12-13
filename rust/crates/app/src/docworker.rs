//! Reading a document in a process of its own. The `docs` crate reads files that other people made (zip archives that
//! inflate to gigabytes, XML nested without end, RTF with a million groups), and a reader that loops or swells must not be
//! able to take the indexing process with it, so every document goes to a short-lived worker: this same program started
//! as `search-anything-engine extract <extension> <milliseconds>` (a hidden command, [`COMMAND`]).
//!
//! ```text
//!  indexer ── the open file, as the worker's stdin (opened by `read.rs`'s checks, read-only) ──► worker:
//!     ▲                                                     docs::text_from_reader(ext, file)
//!     └── one frame: 'T' + the text, or 'E' + the reader's error, exit 0 ◄── stdout ◄────────────┘
//! ```
//!
//! The worker never opens a file of the person's by name: it is given the file already open (the parent opened it without
//! following a link and found it as it had hashed it), and nothing of it is held whole by the parent: a deck of 300 MB is
//! read by the worker through `Read + Seek`, only the parts the reader needs. The parent watches it every [`POLL`] and
//! kills it when it has used more than [`CPU_LIMIT`] of processor time, when it has lived [`WALL_LIMIT`], when its
//! footprint passes the memory cap, or when the indexer is told to stop. A frame counts only from a worker that exited 0:
//! what a killed worker managed to write is never read as text.
//!
//! What a kill means is the point of [`Outcome`]. A verdict about the file (`Failed`, stored for good) is only given for
//! what the file itself makes a reader do, on any machine: more than [`CPU_LIMIT`] of processor time (the same work takes
//! the same CPU time busy or idle), more than the whole [`MEMORY_CAP`], a crash (SIGSEGV, SIGBUS, SIGILL, SIGABRT,
//! SIGFPE, SIGTRAP, a panic), or the reader's own error. What the machine does (a busy, swapping or sleeping computer
//! past [`WALL_LIMIT`], less memory left than the cap, a SIGKILL that was not ours, no program to start) is `Later`: the
//! file stays pending and is read at a later sync.
//!
//! Every queue and buffer here has a size written beside it: the file (never held by the parent; the worker's buffer is
//! 64 KiB, and the zip reader's own limits hold what it takes), the frame (a header of 5 bytes, then a body of at most
//! [`MAX_TEXT_BYTES`], or [`MAX_ERROR_BYTES`] for an error, in one `Vec` of exactly that length, read by one thread),
//! the error's words ([`MAX_ERROR_BYTES`]).

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The hidden command of the engine that is the worker.
pub const COMMAND: &str = "extract";

/// How much processor time (user and system) a worker may use. Measured on 2026-12-13 (release build, Apple silicon):
/// the slowest file the readers can be given within their own limits, a docx whose one part inflates to 63 MiB (the entry
/// cap is 64 MiB), took 1.0 s; an xlsx of a 60 MiB sheet took 0.16 s; a small file takes about 12 ms beyond the cost of
/// starting any process. 30 s is thirty times the slowest. CPU time and not the clock, because the clock includes what
/// the machine does to the worker (it is busy, it swaps, it sleeps) and that says nothing about the file. Swift's
/// watchdog is 15 minutes on the whole file, which is too long for a reader that has no model and no disk to wait for.
pub const CPU_LIMIT: Duration = Duration::from_secs(30);

/// How long a worker may live by the clock, whatever it has used: only a safety for a worker that is stuck without using
/// the processor (waiting for a disk that is away, say). 5 minutes is ten times the processor limit, so that a worker
/// that is given a tenth of a busy machine still finishes before it, and a kill here is `Later`, not a verdict: the
/// machine was slow, not necessarily the file.
pub const WALL_LIMIT: Duration = Duration::from_secs(300);

/// The most memory (phys_footprint) a worker may use. Measured on 2026-12-13 with `/usr/bin/time -l` (release build, with
/// the readers' limits as they stand): a small file peaks at 3.8 MB; an xlsx with a 60 MiB sheet at 93 MB (its text stops
/// at 10 MB); a docx with a 63 MiB `document.xml`, the worst case the readers allow, at 236 MB (the bytes of the part, the
/// text made of it, and the copies between); the `docs` crate's own worst cases (a shared-strings bomb about 206 MB before
/// it is refused, html at its 48 MiB cap about 171 MB, which this program gives it: html and rtf files stop at 48 MiB; 15 MB of html measured 50 MB) are under
/// it too. 256 MiB is above them all with 20 MB to spare, and a process held to 400 MB can give it (see [`memory_cap`]).
/// A worker past all of it fails with "needed more than 256 MB to read", which only a file near the readers' limits does.
/// A worker that is given less (the process has less room left, see [`memory_cap`]) and is killed at that is `Later`, not
/// a verdict: the file might fit in a quieter moment.
pub const MEMORY_CAP: u64 = 256 << 20;

/// What a worker needs besides the file's own parts: its code, the readers' tables and buffers (a small file peaks at
/// 3.8 MB; 8 MiB is twice that).
const BASE_NEED: u64 = 8 << 20;

/// The most text taken back from a worker, in bytes. The first `MAX_STRETCHES + 1` chunks must not change by the cut:
/// a chunk is at most 1,800 characters (`docchunk::SIZE`), and a character is at most 4 bytes of UTF-8 when it is one
/// scalar, so 4,097 chunks end within `4097 x 1800 x 4 = 29,498,400` bytes of the cleaned text, even if the chunks did
/// not overlap and no white space were collapsed. 32 MiB (33,554,432) is above that. The readers' own caps are lower
/// (Office text stops at 10,000,000 bytes), and a web page or RTF cannot be longer than its file (48 MiB at most, and it shrinks as it is cleaned), so the cut is a
/// backstop that real files do not reach. The worker cuts at a character boundary; the parent reads one byte more than
/// that and treats more as a worker that is not speaking our protocol.
pub const MAX_TEXT_BYTES: usize = 32 << 20;

/// The most of a reader's error that is kept (its words are a sentence).
pub const MAX_ERROR_BYTES: usize = 4096;

/// The largest zip file (xlsx, pptx, ods, odp, docx, odt) that is read: a sanity bound only, since a zip is read through
/// `Read + Seek` and its size costs nothing but the central directory and the parts that are needed. 2 GiB is above any
/// deck or document with pictures people keep (a few hundred MB at most), and the same as `docs`' own ceiling
/// (`Limits::max_file_bytes`), which says no in the reader's words if this is ever raised alone. Swift has no limit.
pub const MAX_ZIP_FILE_BYTES: u64 = 2 << 30;

/// The largest html or rtf file that is read: `docs`' `max_text_input` (48 MiB). Both are read whole, with copies of the
/// text while it is cleaned (measured 171 MB at the cap, inside the worker's memory cap).
pub const MAX_WHOLE_FILE_BYTES: u64 = 48 << 20;

/// The most of a file the worker puts through one buffer when it reads a zip.
const READ_BUFFER: usize = 64 << 10;

/// The size limit for a file of this type.
pub fn file_limit(extension: &str) -> u64 {
    match extension {
        "html" | "htm" | "rtf" => MAX_WHOLE_FILE_BYTES,
        _ => MAX_ZIP_FILE_BYTES,
    }
}

/// How often the parent looks at a running worker. A worker that finishes is heard at once (the channel wakes the
/// loop); this is only how late a runaway is noticed.
pub const POLL: Duration = Duration::from_millis(50);

/// How much longer than its own limit a worker lives when its parent is gone and cannot kill it.
const SELF_DEADLINE_SLACK: Duration = Duration::from_secs(5);

/// How long a worker that has said what it has to say is given to end.
const END_GRACE: Duration = Duration::from_secs(2);

/// How often a worker looks to see that its parent is still there.
const PARENT_LOOK: Duration = Duration::from_millis(250);

/// Exit code of a worker that was left without a parent or ran past its own deadline.
pub const EXIT_ORPHAN: i32 = 3;

/// The variable that switches on the test hooks (see [`serve`]). Passed to the worker with `Command::env` only.
pub const TEST_HOOKS_VARIABLE: &str = "SEARCH_ANYTHING_DOCS_TEST_HOOKS";
/// A document that starts with this makes a worker with the hooks on hang.
pub const HANG_MARK: &[u8] = b"RAYDEX-TEST-HANG";
/// ... with this, swell without end.
pub const SWELL_MARK: &[u8] = b"RAYDEX-TEST-SWELL";
/// ... with this, say which QoS class it runs at instead of reading.
pub const QOS_MARK: &[u8] = b"RAYDEX-TEST-QOS";
/// ... with this, use the processor without end (a reader that loops).
pub const SPIN_MARK: &[u8] = b"RAYDEX-TEST-SPIN";
/// ... with this, panic (a reader's bug).
pub const PANIC_MARK: &[u8] = b"RAYDEX-TEST-PANIC";
/// ... with this and a signal's name (`KILL`, `ILL`, `ABRT`; not `SEGV` or `BUS`, which Rust's own handler ignores when they are sent and not a fault), be ended by that signal, sent by another process (the
/// way the system or a fault ends one), and then wait.
pub const SIGNAL_MARK: &[u8] = b"RAYDEX-TEST-SIGNAL";
/// ... with this and a path on the next line, append a byte to that file (the one it is reading, as another program
/// would), and then read as usual.
pub const MUTATE_MARK: &[u8] = b"RAYDEX-TEST-MUTATE";

/// How the worker is started and held.
#[derive(Clone, Debug)]
pub struct Config {
    /// The engine's own program. In a test binary `current_exe` is the test harness, so a test names the engine.
    pub program: PathBuf,
    /// How much processor time a worker may use ([`CPU_LIMIT`]): past it is a verdict.
    pub cpu: Duration,
    /// How long a worker may live by the clock ([`WALL_LIMIT`]): past it the file waits.
    pub wall: Duration,
    /// Variables for the worker (never the parent's own environment: a test hook for one worker must not reach another).
    pub env: Vec<(String, String)>,
}

impl Config {
    /// This program, with the limits above. An unknown program name is left empty: the first worker then fails to
    /// start, and the file waits (`Outcome::Later`) instead of being called unreadable.
    pub fn this_program() -> Config {
        Config {
            program: std::env::current_exe().unwrap_or_default(),
            cpu: CPU_LIMIT,
            wall: WALL_LIMIT,
            env: Vec::new(),
        }
    }
}

/// What came of reading one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Its text.
    Text(String),
    /// A verdict about the file, stored as its detail for good: the reader's own error as Swift words it (`unreadable:
    /// ...`, `password-protected`), or what the file made the worker do (see the head of this file).
    Failed(String),
    /// Nothing is known about the file: the machine kept the worker from reading it (no program to start, no room, too
    /// slow a machine, a SIGKILL that was not ours). The words say why; the file stays pending and is read at a later
    /// sync, not again in this run.
    Later(String),
    /// The indexer was told to stop: nothing is said about the file, it stays as it was.
    Stopped,
}

/// How much memory a worker may use, for a process held to `limit_bytes` that is using `own_bytes` now (None: the
/// footprint can't be read here): what is left of the limit, at most [`MEMORY_CAP`]. The process and the worker are never
/// counted twice: while the worker runs the process waits for it, and what the process makes of the worker's text (about
/// three times its size) it makes after the worker has ended, so the sum that matters is `own + cap <= limit`. There is no
/// least: a caller that has less room than the file needs ([`is_short_of_room`]) defers the file and does not start a
/// worker that would take the process past its limit.
pub fn memory_cap(limit_bytes: u64, own_bytes: Option<u64>) -> u64 {
    match own_bytes {
        Some(own) => limit_bytes.saturating_sub(own).min(MEMORY_CAP),
        None => MEMORY_CAP,
    }
}

/// Whether a process held to `limit_bytes` that uses `own_bytes` has less room than a worker needs (`need`, from
/// [`need_of`]). The caller then lets go of what it can (the encoder, if it is loaded) and looks again, and defers the
/// file if there is still too little.
pub fn is_short_of_room(limit_bytes: u64, own_bytes: Option<u64>, need: u64) -> bool {
    own_bytes.is_some_and(|own| limit_bytes.saturating_sub(own) < need)
}

/// What reading this file is expected to take of memory, at most [`MEMORY_CAP`]. html and rtf are read whole and cleaned
/// in copies: measured 3.3 times the file (15 MB: 50 MB) to 3.5 times (48 MiB: 171 MB), so 4 times. A zip is read part by
/// part, and the most it holds is its largest part (63 MiB inflated measured 236 MB, 3.7 times), so 4 times the largest
/// part its central directory declares; the file's own size does not matter (a 300 MB deck of pictures took 2.8 MB).
/// [`BASE_NEED`] is added to both. A zip that can't be looked at (not a zip, zip64, a truncated or odd directory, a panic
/// in the look) is assumed to need the whole [`MEMORY_CAP`]: too little is the dangerous guess, and the worker, capped,
/// says what is wrong with it. The look (`docs::largest_part`) keeps nothing per entry, so a hostile directory costs this
/// process a few KB. The file is left at its start.
pub fn need_of(extension: &str, file: &std::fs::File) -> u64 {
    use std::io::{Seek, SeekFrom};
    let need = match extension {
        "html" | "htm" | "rtf" => file
            .metadata()
            .map_or(0, |meta| meta.len().saturating_mul(4)),
        _ => {
            // The release profile unwinds, so a panic in the look is caught and counted as the most.
            let looked = std::panic::catch_unwind(|| {
                let mut reader = file;
                docs::largest_part(&mut reader)
            });
            looked
                .ok()
                .flatten()
                .map_or(MEMORY_CAP, |part| part.saturating_mul(4))
        }
    };
    let mut at = file;
    let _ = at.seek(SeekFrom::Start(0));
    need.saturating_add(BASE_NEED).min(MEMORY_CAP)
}

/// The words stored for a file whose worker used more processor time than allowed.
pub fn took_too_long(time: Duration) -> String {
    format!("took more than {} seconds to read", time.as_secs().max(1))
}

/// The words stored for a file whose worker grew past the whole cap.
pub fn needed_too_much(memory: u64) -> String {
    format!("needed more than {} MB to read", memory >> 20)
}

/// The words stored for a worker that ended without saying anything it could be believed on (a crash, a frame that makes
/// no sense).
pub const STOPPED_WORDS: &str = "the reader stopped";

/// The exit code of a Rust program that panicked in its main thread.
const PANIC_EXIT: i32 = 101;

/// The signals that a program gets from its own faults: a worker that ends by one of them was made to by the file.
const CRASH_SIGNALS: [i32; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGABRT,
    libc::SIGFPE,
    libc::SIGTRAP,
];

/// Why a worker was killed.
enum Why {
    Cpu,
    Wall,
    Memory,
    Stop,
}

/// What the parent heard from the worker's pipe.
enum Heard {
    Frame(u8, Vec<u8>),
    /// A header or a length that is not the protocol's, or bytes after the frame.
    Nonsense,
}

/// The bytes before a frame's body: a tag and the body's length (4 bytes, little endian).
const HEAD: usize = 5;

/// Reads `input`, the open file of a document of type `extension`, in a worker that gets it as its stdin, held to
/// `config.cpu`, `config.wall` and `memory` bytes (what [`memory_cap`] says). `cancel` is asked at every [`POLL`]: a
/// worker is killed when it says yes.
pub fn run(
    config: &Config,
    extension: &str,
    input: std::fs::File,
    memory: u64,
    cancel: &dyn Fn() -> bool,
) -> Outcome {
    let deadline = config.wall + SELF_DEADLINE_SLACK;
    let mut command = Command::new(&config.program);
    command
        .arg(COMMAND)
        .arg(extension)
        .arg(deadline.as_millis().to_string())
        .envs(config.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Outcome::Later(format!(
                "couldn't start the reader ({}): {e}",
                config.program.display()
            ));
        }
    };
    let Some(stdout) = child.stdout.take() else {
        end(&mut child);
        return Outcome::Later("couldn't start the reader: no pipe".into());
    };
    let pid = child.id();
    let started = Instant::now();
    let (heard, why, status) = std::thread::scope(|scope| {
        // One thread reads the frame, so that a worker that talks a lot can't fill its pipe while the parent waits.
        let (tx, rx) = mpsc::sync_channel::<Option<Heard>>(1);
        scope.spawn(move || {
            let _ = tx.send(hear(stdout));
        });
        let mut why: Option<Why> = None;
        let heard = loop {
            match rx.recv_timeout(POLL) {
                Ok(heard) => break heard,
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => {
                    // None from the system (the worker just ended, or it can't be read here) is not "over": the
                    // clock's limit and the frame's size still hold.
                    let found = if cancel() {
                        Some(Why::Stop)
                    } else if governor::cpu_time_of(pid).is_some_and(|used| used > config.cpu) {
                        Some(Why::Cpu)
                    } else if started.elapsed() >= config.wall {
                        Some(Why::Wall)
                    } else if governor::footprint_of(pid).is_some_and(|bytes| bytes > memory) {
                        Some(Why::Memory)
                    } else {
                        None
                    };
                    if found.is_some() {
                        why = found;
                        end(&mut child);
                        break None;
                    }
                }
            }
        };
        let status = finish(&mut child, why.is_some());
        (heard, why, status)
    });
    match why {
        Some(Why::Cpu) => return Outcome::Failed(took_too_long(config.cpu)),
        Some(Why::Memory) if memory >= MEMORY_CAP => {
            return Outcome::Failed(needed_too_much(memory));
        }
        Some(Why::Memory) => {
            return Outcome::Later(format!(
                "needed more than the {} MB that were free to read",
                memory >> 20
            ));
        }
        Some(Why::Wall) => {
            return Outcome::Later(format!(
                "the reader was still going after {} seconds",
                config.wall.as_secs()
            ));
        }
        Some(Why::Stop) => return Outcome::Stopped,
        None => {}
    }
    match (heard, status) {
        (Some(Heard::Frame(tag, body)), Some(status)) if status.success() => {
            decode(tag, body).unwrap_or_else(|| Outcome::Failed(STOPPED_WORDS.into()))
        }
        (Some(Heard::Nonsense), Some(status)) if status.success() => {
            Outcome::Failed(STOPPED_WORDS.into())
        }
        (_, Some(status)) => ended_badly(status),
        (_, None) => Outcome::Later("the reader could not be waited for".into()),
    }
}

/// What a worker that was not killed by us, and did not end with a frame and 0, says about the file.
fn ended_badly(status: ExitStatus) -> Outcome {
    if let Some(signal) = status.signal() {
        if CRASH_SIGNALS.contains(&signal) {
            return Outcome::Failed(STOPPED_WORDS.into());
        }
        // SIGKILL that was not ours is the system's (it ends processes when memory runs short), and so is any other.
        return Outcome::Later(format!(
            "the reader was ended by the system (signal {signal})"
        ));
    }
    match status.code() {
        Some(PANIC_EXIT) => Outcome::Failed(STOPPED_WORDS.into()),
        Some(EXIT_ORPHAN) => Outcome::Later("the reader ran past its own deadline".into()),
        Some(code) => Outcome::Later(format!("the reader ended without an answer (exit {code})")),
        None => Outcome::Later("the reader ended without an answer".into()),
    }
}

/// Reads one frame from the worker: a header, then a body of exactly the length the header gives, into a buffer of that
/// size (at most [`MAX_TEXT_BYTES`]; [`MAX_ERROR_BYTES`] for an error), then looks for one byte more: there must be none.
/// None: the pipe ended before a whole frame came (a worker killed, or one that said nothing).
fn hear(mut from: impl Read) -> Option<Heard> {
    let mut head = [0u8; HEAD];
    from.read_exact(&mut head).ok()?;
    let len = usize::try_from(u32::from_le_bytes([head[1], head[2], head[3], head[4]])).ok()?;
    let most = if head[0] == b'E' {
        MAX_ERROR_BYTES
    } else {
        MAX_TEXT_BYTES
    };
    if len > most {
        return Some(Heard::Nonsense);
    }
    let mut body = vec![0u8; len];
    from.read_exact(&mut body).ok()?;
    let mut more = [0u8; 1];
    match from.read(&mut more) {
        Ok(0) => Some(Heard::Frame(head[0], body)),
        Ok(_) => Some(Heard::Nonsense),
        Err(_) => None,
    }
}

/// Kills the worker and takes its remains away (a process that is not waited for stays in the table).
fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// How the worker ended. One that has said its piece is given [`END_GRACE`] to end by itself; a killed one is already
/// ended. None: it could not be waited for.
fn finish(child: &mut Child, killed: bool) -> Option<ExitStatus> {
    if killed {
        return child.wait().ok();
    }
    let until = Instant::now() + END_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(2)),
            Ok(None) => {
                end(child);
                return None;
            }
            Err(_) => {
                end(child);
                return None;
            }
        }
    }
}

/// A frame's tag and body: `T` and the text, or `E` and the reader's error. The body is not copied.
fn decode(tag: u8, body: Vec<u8>) -> Option<Outcome> {
    let text = String::from_utf8(body).ok()?;
    match tag {
        b'T' => Some(Outcome::Text(text)),
        b'E' => Some(Outcome::Failed(text)),
        _ => None,
    }
}

/// A frame for `docs::text`'s answer, cut to the limits above.
fn encode(answer: &Result<String, docs::DocError>) -> Vec<u8> {
    match answer {
        Ok(text) => frame(b'T', text, MAX_TEXT_BYTES),
        Err(e) => error_frame(&e.to_string()),
    }
}

fn error_frame(words: &str) -> Vec<u8> {
    frame(b'E', words, MAX_ERROR_BYTES)
}

/// The tag, the length of the body, and the body cut at a character boundary at or before `most` bytes.
fn frame(tag: u8, text: &str, most: usize) -> Vec<u8> {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = Vec::with_capacity(HEAD + end);
    out.push(tag);
    // `end` is at most 32 MiB, which a `u32` holds.
    out.extend_from_slice(&u32::try_from(end).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&text.as_bytes()[..end]);
    out
}

// ----- the worker --------------------------------------------------------------------------------------------------

/// The worker: `extract <extension> <milliseconds>`. Takes the document as its stdin (a regular file, open; anything else
/// is an error frame), reads it through `docs::text_from_reader`, writes one frame to stdout (a tag, the body's length
/// as 4 bytes, the body), and returns the exit code: 0 for a frame (even an error frame: the reader said what is wrong
/// with the file), 1 for no frame (the system refused it a thread, a descriptor or a write: not the file's doing), 2 for bad arguments, [`EXIT_ORPHAN`] (from the
/// watchdog thread) for a worker left without its parent or past its own deadline.
///
/// It lives only as long as its parent does: a thread looks at the parent's pid every 250 ms and ends the process when it
/// changes (the parent was killed and the worker was handed to launchd), and also when `milliseconds` have passed, which is
/// the parent's clock limit plus 5 s, so that a worker whose parent can't kill it is gone soon all the same. It runs at the
/// QoS class utility, as the indexer's own thread that starts it.
///
/// Test hooks, only in a build with debug assertions and only when [`TEST_HOOKS_VARIABLE`] is `1` in the worker's
/// environment: a document that starts with [`HANG_MARK`] hangs, [`SPIN_MARK`] uses the processor without end,
/// [`SWELL_MARK`] allocates until it is killed (at most 1 GiB), [`QOS_MARK`] answers with its QoS class, [`PANIC_MARK`]
/// panics, [`SIGNAL_MARK`] is ended by a signal, [`MUTATE_MARK`] changes the file it is reading. They are not in a
/// release build.
pub fn serve(args: &[String]) -> i32 {
    let (Some(extension), Some(milliseconds)) = (
        args.first(),
        args.get(1).and_then(|ms| ms.parse::<u64>().ok()),
    ) else {
        eprintln!("usage: extract <extension> <milliseconds>");
        return 2;
    };
    let parent = std::os::unix::process::parent_id();
    let deadline = Duration::from_millis(milliseconds);
    let watching = std::thread::Builder::new()
        .name("watch-parent".into())
        .spawn(move || {
            let began = Instant::now();
            loop {
                std::thread::sleep(PARENT_LOOK);
                if std::os::unix::process::parent_id() != parent || began.elapsed() >= deadline {
                    std::process::exit(EXIT_ORPHAN);
                }
            }
        });
    if watching.is_err() {
        return 1;
    }
    // The system may refuse; the worker then reads at the QoS it was started with, which is also the parent's clamp.
    let _ = governor::lower_priority(governor::Scope::ThreadUtility);
    // The file is the worker's stdin, already open: a copy of the descriptor, not a file opened by name.
    let Ok(owned) = std::io::stdin().as_fd().try_clone_to_owned() else {
        return 1;
    };
    let file = std::fs::File::from(owned);
    let frame = match file.metadata() {
        Ok(meta) if meta.is_file() => {
            #[cfg(debug_assertions)]
            let file = match test_hooks(file) {
                Hooked::Answer(frame) => return write_frame(&frame),
                Hooked::Read(file) => file,
            };
            encode(&docs::text_from_reader(
                extension,
                std::io::BufReader::with_capacity(READ_BUFFER, file),
                meta.len(),
            ))
        }
        Ok(_) => error_frame("unreadable: not a regular file"),
        Err(_) => return 1,
    };
    write_frame(&frame)
}

fn write_frame(frame: &[u8]) -> i32 {
    let mut out = std::io::stdout().lock();
    if out.write_all(frame).and_then(|()| out.flush()).is_err() {
        return 1;
    }
    0
}

/// What a test hook decided.
#[cfg(debug_assertions)]
enum Hooked {
    /// Answer with this frame instead of reading.
    Answer(Vec<u8>),
    /// Read the document as usual (the file is at its start).
    Read(std::fs::File),
}

/// The test hooks of [`serve`]. Hanging, spinning, swelling and signalling do not return.
#[cfg(debug_assertions)]
fn test_hooks(mut file: std::fs::File) -> Hooked {
    use std::io::{Seek, SeekFrom};
    if std::env::var(TEST_HOOKS_VARIABLE).as_deref() != Ok("1") {
        return Hooked::Read(file);
    }
    let mut head = Vec::new();
    // What the file starts with says which hook, if any (at most 512 bytes of it); the file is read from its start again
    // afterwards.
    let _ = Read::by_ref(&mut file).take(512).read_to_end(&mut head);
    let _ = file.seek(SeekFrom::Start(0));
    let data = head.as_slice();
    if data.starts_with(HANG_MARK) {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if data.starts_with(SPIN_MARK) {
        let mut n = 0u64;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }
    if data.starts_with(PANIC_MARK) {
        panic!("test hook: a reader's bug");
    }
    if data.starts_with(SIGNAL_MARK) {
        let name: String = String::from_utf8_lossy(&data[SIGNAL_MARK.len()..])
            .trim()
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect();
        let _ = Command::new("/bin/kill")
            .arg(format!("-{name}"))
            .arg(std::process::id().to_string())
            .status();
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if data.starts_with(MUTATE_MARK) {
        let text = String::from_utf8_lossy(&data[MUTATE_MARK.len()..]).into_owned();
        if let Some(path) = text.lines().map(str::trim).find(|line| !line.is_empty())
            && let Ok(mut other) = std::fs::OpenOptions::new().append(true).open(path)
        {
            let _ = other.write_all(b" ");
        }
        return Hooked::Read(file);
    }
    if data.starts_with(SWELL_MARK) {
        // Written to, so that the pages are really used. At most 1 GiB: a parent that doesn't kill this ends the
        // test with a worker that sleeps.
        let mut held: Vec<Vec<u8>> = Vec::new();
        for _ in 0..128 {
            held.push(vec![0xA5; 8 << 20]);
            std::thread::sleep(Duration::from_millis(10));
        }
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if data.starts_with(QOS_MARK) {
        let class = governor::current_qos_class().unwrap_or(0);
        let text = format!("qos=0x{class:02x}");
        return Hooked::Answer(frame(b'T', &text, MAX_TEXT_BYTES));
    }
    Hooked::Read(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(bytes: &[u8]) -> Option<Outcome> {
        match hear(bytes)? {
            Heard::Frame(tag, body) => decode(tag, body),
            Heard::Nonsense => None,
        }
    }

    #[test]
    fn a_text_frame_and_an_error_frame_come_back_as_what_they_were() {
        assert_eq!(
            heard(&frame(b'T', "hello", MAX_TEXT_BYTES)),
            Some(Outcome::Text("hello".into()))
        );
        assert_eq!(
            heard(&error_frame("password-protected")),
            Some(Outcome::Failed("password-protected".into()))
        );
    }

    #[test]
    fn nothing_and_what_is_not_a_frame_are_not_believed() {
        assert!(hear(&b""[..]).is_none());
        // A header cut short, a body cut short.
        assert!(hear(&b"T\x05\0"[..]).is_none());
        assert!(hear(&b"T\x05\0\0\0hel"[..]).is_none());
        // A tag that is not ours, text that is not text, bytes after the frame, a length past the limit.
        assert_eq!(heard(b"X\x02\0\0\0hi"), None);
        assert_eq!(heard(&[b'T', 2, 0, 0, 0, 0xFF, 0xFE]), None);
        assert!(matches!(
            hear(&b"T\x02\0\0\0hi!"[..]),
            Some(Heard::Nonsense)
        ));
        let huge = u32::try_from(MAX_TEXT_BYTES + 1).unwrap_or(u32::MAX);
        let mut head = vec![b'T'];
        head.extend_from_slice(&huge.to_le_bytes());
        assert!(matches!(hear(&head[..]), Some(Heard::Nonsense)));
        // An error is a sentence: its limit is its own.
        let mut head = vec![b'E'];
        head.extend_from_slice(&(MAX_ERROR_BYTES as u32 + 1).to_le_bytes());
        assert!(matches!(hear(&head[..]), Some(Heard::Nonsense)));
    }

    #[test]
    fn text_past_the_cap_is_cut_at_a_character_not_in_one() {
        let text = "é".repeat(MAX_TEXT_BYTES / 2 + 10);
        let frame = encode(&Ok(text));
        assert_eq!(frame[0], b'T');
        assert!(frame.len() <= HEAD + MAX_TEXT_BYTES);
        assert!(std::str::from_utf8(&frame[HEAD..]).is_ok());
        let len = u32::from_le_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
        assert_eq!(len, frame.len() - HEAD);
    }

    #[test]
    fn the_cap_covers_the_first_chunks_of_the_stretch_limit() {
        // 4,097 chunks of 1,800 characters of 4 bytes each, as the cap's comment works it out.
        let worst = (crate::stretch::MAX_STRETCHES + 1) * crate::docchunk::SIZE * 4;
        assert!(worst <= MAX_TEXT_BYTES, "{worst}");
    }

    #[test]
    fn an_error_is_kept_whole_when_it_is_a_sentence_and_cut_when_it_is_not() {
        let frame = error_frame(&"x".repeat(MAX_ERROR_BYTES * 2));
        assert_eq!(frame.len(), HEAD + MAX_ERROR_BYTES);
        assert_eq!(
            heard(&error_frame("unreadable: not a zip file")),
            Some(Outcome::Failed("unreadable: not a zip file".into()))
        );
    }

    #[test]
    fn the_cap_is_what_is_left_of_the_limit_up_to_the_most_with_no_least() {
        let limit = 400 << 20;
        assert_eq!(memory_cap(limit, Some(50 << 20)), MEMORY_CAP);
        assert_eq!(memory_cap(limit, Some(250 << 20)), 150 << 20);
        assert_eq!(memory_cap(limit, Some(390 << 20)), 10 << 20);
        assert_eq!(memory_cap(limit, Some(900 << 20)), 0);
        assert_eq!(memory_cap(limit, None), MEMORY_CAP);
    }

    #[test]
    fn there_is_short_room_only_when_what_is_left_is_less_than_the_file_needs() {
        let limit = 400 << 20;
        assert!(!is_short_of_room(limit, Some(100 << 20), 200 << 20));
        assert!(is_short_of_room(limit, Some(300 << 20), 200 << 20));
        assert!(!is_short_of_room(limit, Some(300 << 20), 100 << 20));
        assert!(is_short_of_room(limit, Some(900 << 20), BASE_NEED));
        assert!(!is_short_of_room(limit, None, MEMORY_CAP));
    }

    #[test]
    fn the_words_for_a_stopped_worker_name_the_limit() {
        assert_eq!(
            took_too_long(Duration::from_secs(30)),
            "took more than 30 seconds to read"
        );
        assert_eq!(
            needed_too_much(256 << 20),
            "needed more than 256 MB to read"
        );
    }

    #[test]
    fn a_program_that_isnt_there_leaves_the_file_waiting() {
        let config = Config {
            program: "/nonexistent/engine".into(),
            ..Config::this_program()
        };
        assert!(matches!(
            run(
                &config,
                "docx",
                std::fs::File::open("/dev/null").unwrap_or_else(|e| panic!("{e}")),
                MEMORY_CAP,
                &|| false
            ),
            Outcome::Later(_)
        ));
    }

    fn exit(raw: i32) -> ExitStatus {
        ExitStatus::from_raw(raw)
    }

    #[test]
    fn only_what_a_file_makes_a_reader_do_is_a_verdict_and_what_a_machine_does_is_not() {
        // A wait status: the signal in the low bits, or the exit code in the second byte.
        for signal in CRASH_SIGNALS {
            assert_eq!(
                ended_badly(exit(signal)),
                Outcome::Failed(STOPPED_WORDS.into()),
                "signal {signal}"
            );
        }
        assert_eq!(
            ended_badly(exit(PANIC_EXIT << 8)),
            Outcome::Failed(STOPPED_WORDS.into())
        );
        // SIGKILL (the system's, when memory runs short), SIGTERM, the worker's own deadline, a worker that could not
        // speak (exit 1), a bad command line (exit 2).
        for status in [
            exit(libc::SIGKILL),
            exit(libc::SIGTERM),
            exit(EXIT_ORPHAN << 8),
            exit(1 << 8),
            exit(2 << 8),
        ] {
            assert!(
                matches!(ended_badly(status), Outcome::Later(_)),
                "{status:?}"
            );
        }
    }

    #[test]
    fn a_small_office_file_needs_little_and_a_big_part_or_a_big_web_page_needs_more() {
        use std::io::Write;
        let mut small = tempfile::tempfile().unwrap_or_else(|e| panic!("{e}"));
        small
            .write_all(&[b'x'; 1000])
            .unwrap_or_else(|e| panic!("{e}"));
        // A file that is no zip can't be looked at: it is assumed to need the most.
        assert_eq!(need_of("docx", &small), MEMORY_CAP);
        assert_eq!(need_of("html", &small), BASE_NEED + 4000);
        let big = tempfile::tempfile().unwrap_or_else(|e| panic!("{e}"));
        big.set_len(100 << 20).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(need_of("html", &big), MEMORY_CAP);
        assert_eq!(need_of("rtf", &big), MEMORY_CAP);
    }
}
