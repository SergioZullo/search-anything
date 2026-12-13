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
//! read by the worker through `Read + Seek`, only the parts the reader needs. The parent watches it every [`POLL`] and kills it when
//! it runs past [`TIME_LIMIT`], when its footprint passes the memory cap, or when the indexer is told to stop. A frame
//! counts only from a worker that exited 0: what a killed worker managed to write is never read as text.
//!
//! Every queue and buffer here has a size written beside it: the file (never held by the parent; the worker's buffer is
//! 64 KiB, and the zip reader's own limits hold what it takes), the frame (at most [`MAX_TEXT_BYTES`] + 1, read by one thread, in one `Vec`), the error's words
//! ([`MAX_ERROR_BYTES`]).

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The hidden command of the engine that is the worker.
pub const COMMAND: &str = "extract";

/// How long a worker may take. Measured on 2026-12-13 (release build, Apple silicon): the slowest file the readers can
/// be given within their own limits, a docx whose one part inflates to 63 MiB (the entry cap is 64 MiB), took 1.0 s; an
/// xlsx of a 60 MiB sheet took 0.16 s; a small file takes about 12 ms beyond the cost of starting any process. 30 s is
/// thirty times the slowest, and 30 times shorter than Swift's whole-file watchdog (15 minutes), which is too long for a
/// reader that has no model and no disk to wait for.
pub const TIME_LIMIT: Duration = Duration::from_secs(30);

/// The most memory (phys_footprint) a worker may use. Measured on 2026-12-13 with `/usr/bin/time -l` (release build, with
/// the readers' limits as they stand): a small file peaks at 3.8 MB; an xlsx with a 60 MiB sheet at 93 MB (its text stops
/// at 10 MB); a docx with a 63 MiB `document.xml`, the worst case the readers allow, at 236 MB (the bytes of the part, the
/// text made of it, and the copies between); the `docs` crate's own worst cases (a shared-strings bomb about 206 MB before
/// it is refused, html at its 48 MiB cap about 171 MB, which this program gives it: html and rtf files stop at 48 MiB; 15 MB of html measured 50 MB) are under
/// it too. 256 MiB is above them all with 20 MB to spare, and a process held to 400 MB can give it (see [`memory_cap`]).
/// A worker past it fails with "needed more than 256 MB to read", which only a file near the readers' limits does.
pub const MEMORY_CAP: u64 = 256 << 20;

/// The least cap a worker is given, whatever room the process has left (see [`memory_cap`]).
pub const MIN_MEMORY_CAP: u64 = 96 << 20;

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

/// How the worker is started and held.
#[derive(Clone, Debug)]
pub struct Config {
    /// The engine's own program. In a test binary `current_exe` is the test harness, so a test names the engine.
    pub program: PathBuf,
    /// How long a worker may take.
    pub time: Duration,
    /// Variables for the worker (never the parent's own environment: a test hook for one worker must not reach another).
    pub env: Vec<(String, String)>,
}

impl Config {
    /// This program, with the limits above. An unknown program name is left empty: the first worker then fails to
    /// start, and the file waits (`Outcome::Unavailable`) instead of being called unreadable.
    pub fn this_program() -> Config {
        Config {
            program: std::env::current_exe().unwrap_or_default(),
            time: TIME_LIMIT,
            env: Vec::new(),
        }
    }
}

/// What came of reading one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Its text.
    Text(String),
    /// The file could not be read, in the words stored as its detail: the reader's own error as Swift words it
    /// (`unreadable: ...`, `password-protected`), or why the worker was stopped.
    Failed(String),
    /// The indexer was told to stop: nothing is said about the file, it stays as it was.
    Stopped,
    /// No worker could be started: not the file's fault, so it waits.
    Unavailable(String),
}

/// How much memory a worker may use, for a process held to `limit_bytes` that is using `own_bytes` now (None: the
/// footprint can't be read here). The worker and the process are never counted twice: while the worker runs the process
/// is waiting for it, and what the process makes of the worker's text (about three times its size) it makes after the
/// worker has ended. So the sum that matters is `own + cap <= limit`; the cap is what is left, between [`MIN_MEMORY_CAP`]
/// and [`MEMORY_CAP`]. Under the least, the least is given: the process is then within 96 MB of its own limit and the
/// governor ends it for a fresh one at the next batch.
pub fn memory_cap(limit_bytes: u64, own_bytes: Option<u64>) -> u64 {
    match own_bytes {
        Some(own) => limit_bytes
            .saturating_sub(own)
            .clamp(MIN_MEMORY_CAP, MEMORY_CAP),
        None => MEMORY_CAP,
    }
}

/// Whether a process held to `limit_bytes` that uses `own_bytes` has less room than a worker may take: the encoder, if
/// it is loaded, is let go first (it is loaded again by the next batch of the meaning stage).
pub fn is_short_of_room(limit_bytes: u64, own_bytes: Option<u64>) -> bool {
    own_bytes.is_some_and(|own| limit_bytes.saturating_sub(own) < MEMORY_CAP)
}

/// The words stored for a file whose worker ran past the time.
pub fn took_too_long(time: Duration) -> String {
    format!("took more than {} seconds to read", time.as_secs().max(1))
}

/// The words stored for a file whose worker grew past the cap.
pub fn needed_too_much(memory: u64) -> String {
    format!("needed more than {} MB to read", memory >> 20)
}

/// The words stored for a worker that ended without saying anything it could be believed on (a crash, a signal, a frame
/// that makes no sense).
pub const STOPPED_WORDS: &str = "the reader stopped";

/// Why a worker was killed.
enum Why {
    Time,
    Memory,
    Stop,
    Talk,
}

/// Reads `input`, the open file of a document of type `extension`, in a worker that gets it as its stdin, held to
/// `config.time` and to `memory` bytes. `cancel` is asked at every [`POLL`]: a worker is killed when it says yes.
pub fn run(
    config: &Config,
    extension: &str,
    input: std::fs::File,
    memory: u64,
    cancel: &dyn Fn() -> bool,
) -> Outcome {
    let deadline = config.time + SELF_DEADLINE_SLACK;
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
            return Outcome::Unavailable(format!(
                "couldn't start the reader ({}): {e}",
                config.program.display()
            ));
        }
    };
    let Some(stdout) = child.stdout.take() else {
        end(&mut child);
        return Outcome::Unavailable("couldn't start the reader: no pipe".into());
    };
    let pid = child.id();
    let started = Instant::now();
    std::thread::scope(|scope| {
        // One thread reads the frame, so that a worker that talks a lot can't fill its pipe while the parent waits.
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        scope.spawn(move || {
            let mut frame = Vec::new();
            let mut stdout = stdout.take(MAX_TEXT_BYTES as u64 + 2);
            let _ = stdout.read_to_end(&mut frame);
            let _ = tx.send(frame);
        });
        let mut why: Option<Why> = None;
        let frame = loop {
            match rx.recv_timeout(POLL) {
                Ok(frame) => break Some(frame),
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => {
                    let found = if cancel() {
                        Some(Why::Stop)
                    } else if started.elapsed() >= config.time {
                        Some(Why::Time)
                    } else if governor::footprint_of(pid).is_some_and(|bytes| bytes > memory) {
                        // None (the worker just ended, or this system can't read it) is not "over": the time limit
                        // and the frame's size still hold.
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
        let frame = frame.filter(|frame| {
            if frame.len() > MAX_TEXT_BYTES + 1 {
                why = Some(Why::Talk);
                false
            } else {
                true
            }
        });
        let status = finish(&mut child, why.is_some());
        match (why, frame, status) {
            (Some(Why::Time), _, _) => Outcome::Failed(took_too_long(config.time)),
            (Some(Why::Memory), _, _) => Outcome::Failed(needed_too_much(memory)),
            (Some(Why::Stop), _, _) => Outcome::Stopped,
            (Some(Why::Talk), _, _) | (None, None, _) | (None, _, None) => {
                Outcome::Failed(STOPPED_WORDS.into())
            }
            (None, Some(frame), Some(status)) => {
                if status.success() {
                    decode(&frame).unwrap_or_else(|| Outcome::Failed(STOPPED_WORDS.into()))
                } else {
                    Outcome::Failed(STOPPED_WORDS.into())
                }
            }
        }
    })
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

/// A frame: `T` and the text, or `E` and the reader's error.
fn decode(frame: &[u8]) -> Option<Outcome> {
    let (tag, rest) = frame.split_first()?;
    let text = std::str::from_utf8(rest).ok()?;
    match tag {
        b'T' => Some(Outcome::Text(text.to_owned())),
        b'E' => Some(Outcome::Failed(text.to_owned())),
        _ => None,
    }
}

/// A frame for `docs::text`'s answer, cut to the limits above.
fn encode(answer: &Result<String, docs::DocError>) -> Vec<u8> {
    match answer {
        Ok(text) => {
            let mut end = text.len().min(MAX_TEXT_BYTES);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let mut frame = Vec::with_capacity(end + 1);
            frame.push(b'T');
            frame.extend_from_slice(&text.as_bytes()[..end]);
            frame
        }
        Err(e) => error_frame(&e.to_string()),
    }
}

fn error_frame(words: &str) -> Vec<u8> {
    let mut end = words.len().min(MAX_ERROR_BYTES);
    while !words.is_char_boundary(end) {
        end -= 1;
    }
    let mut frame = Vec::with_capacity(end + 1);
    frame.push(b'E');
    frame.extend_from_slice(&words.as_bytes()[..end]);
    frame
}

// ----- the worker --------------------------------------------------------------------------------------------------

/// The worker: `extract <extension> <milliseconds>`. Takes the document as its stdin (a regular file, open; anything else
/// is an error frame), reads it through `docs::text_from_reader`, writes one frame to stdout, and returns the exit code: 0 for a frame (even an error
/// frame: the reader said what is wrong with the file), 1 for no frame, 2 for bad arguments, [`EXIT_ORPHAN`] (from the
/// watchdog thread) for a worker left without its parent or past its own deadline.
///
/// It lives only as long as its parent does: a thread looks at the parent's pid every 250 ms and ends the process when it
/// changes (the parent was killed and the worker was handed to launchd), and also when `milliseconds` have passed, which is
/// the parent's time limit plus 5 s, so that a worker whose parent can't kill it is gone soon all the same. It runs at the
/// QoS class utility, as the indexer's own thread that starts it.
///
/// Test hooks, only in a build with debug assertions and only when [`TEST_HOOKS_VARIABLE`] is `1` in the worker's
/// environment: a document that starts with [`HANG_MARK`] hangs, one with [`SWELL_MARK`] allocates until it is killed (at
/// most 1 GiB), one with [`QOS_MARK`] answers with its QoS class. They are not in a release build.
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
    let mut file = std::fs::File::from(owned);
    let frame = match file.metadata() {
        Ok(meta) if meta.is_file() => {
            #[cfg(debug_assertions)]
            if let Some(frame) = test_hooks(&mut file) {
                return write_frame(&frame);
            }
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

/// The test hooks of [`serve`]. A frame to answer with, or none (read the document as usual); hanging and swelling do
/// not return.
#[cfg(debug_assertions)]
fn test_hooks(file: &mut std::fs::File) -> Option<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    if std::env::var(TEST_HOOKS_VARIABLE).as_deref() != Ok("1") {
        return None;
    }
    let mut head = Vec::new();
    // What the file starts with says which hook, if any; the file is read from its start again afterwards.
    let _ = Read::by_ref(file).take(32).read_to_end(&mut head);
    let _ = file.seek(SeekFrom::Start(0));
    let data = head.as_slice();
    if data.starts_with(HANG_MARK) {
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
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
        let mut frame = vec![b'T'];
        frame.extend_from_slice(format!("qos=0x{class:02x}").as_bytes());
        return Some(frame);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_frame_and_an_error_frame_come_back_as_what_they_were() {
        assert_eq!(decode(b"Thello"), Some(Outcome::Text("hello".into())));
        assert_eq!(
            decode(b"Epassword-protected"),
            Some(Outcome::Failed("password-protected".into()))
        );
    }

    #[test]
    fn nothing_and_what_is_not_a_frame_are_not_believed() {
        assert_eq!(decode(b""), None);
        assert_eq!(decode(b"Xhello"), None);
        assert_eq!(decode(&[b'T', 0xFF, 0xFE]), None);
    }

    #[test]
    fn text_past_the_cap_is_cut_at_a_character_not_in_one() {
        let text = "é".repeat(MAX_TEXT_BYTES / 2 + 10);
        let frame = encode(&Ok(text));
        assert_eq!(frame[0], b'T');
        assert!(frame.len() <= MAX_TEXT_BYTES + 1);
        assert!(std::str::from_utf8(&frame[1..]).is_ok());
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
        assert_eq!(frame.len(), MAX_ERROR_BYTES + 1);
        assert_eq!(
            decode(&error_frame("unreadable: not a zip file")),
            Some(Outcome::Failed("unreadable: not a zip file".into()))
        );
    }

    #[test]
    fn the_cap_is_what_is_left_of_the_limit_between_the_least_and_the_most() {
        let limit = 400 << 20;
        assert_eq!(memory_cap(limit, Some(50 << 20)), MEMORY_CAP);
        assert_eq!(memory_cap(limit, Some(250 << 20)), 150 << 20);
        assert_eq!(memory_cap(limit, Some(390 << 20)), MIN_MEMORY_CAP);
        assert_eq!(memory_cap(limit, Some(900 << 20)), MIN_MEMORY_CAP);
        assert_eq!(memory_cap(limit, None), MEMORY_CAP);
    }

    #[test]
    fn the_encoder_is_let_go_only_when_the_room_is_short_of_a_whole_cap() {
        let limit = 400 << 20;
        assert!(!is_short_of_room(limit, Some(100 << 20)));
        assert!(is_short_of_room(limit, Some(300 << 20)));
        assert!(!is_short_of_room(limit, None));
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
            Outcome::Unavailable(_)
        ));
    }
}
