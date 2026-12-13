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
//! **PDFs** go through a worker of the same kind that is a program of its own, [`PDF_READER`] (`search-anything-pdf`, next
//! to the engine): `search-anything-pdf <milliseconds> <pdfium> <from> <to>`, the pages `from..to` (0-based) of the file
//! given as stdin, answered as one frame tagged `P` ([`PdfPages`]). It is the only program that loads PDFium, so that it
//! alone is signed with the entitlement that allows it (`scripts/pdf.entitlements`) and the engine, which does not link the
//! `pdf` crate, is signed with none. A PDF is read in steps of
//! [`PDF_STEP`] pages, one worker for each, so that the processor limit holds a step and not the whole file (a page
//! read by Apple Vision takes up to 0.8 s: 30 of them are 24 s, so a step may use 30 s and 2 s a page, at most 90 s: see
//! [`pdf_cpu_limit`]); it is looked at every [`PDF_POLL`] (10 ms) and held to [`PDF_MEMORY_CAP`] (256 MiB), which with the
//! frame the parent holds ([`PDF_PARENT_HOLD`]) and the overshoot ([`PDF_OVERSHOOT`]) keeps the whole process under 400 MB. The indexer keeps the steps in memory and stores them
//! together, in one commit, so a file is never half stored; what a later step that fails costs is in `Indexer::read_pdf`.
//! Without the reader program a PDF waits ([`Config::pdf_reader`]).
//!
//! The same reader draws a page for a preview: `search-anything-pdf render <milliseconds> <pdfium> <page> <pixels>`, answered
//! as one frame tagged `J` that holds a JPEG ([`run_render`]), held to [`RENDER_MEMORY_CAP`], [`RENDER_CPU`] and
//! [`RENDER_WALL`], one at a time, at most [`MAX_RENDER_BYTES`] of picture.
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

/// The PDF reader's file name, in the folder of the engine. It is a program of its own, and the only one that loads
/// PDFium: macOS's library validation refuses a library whose Team ID differs from the program's, a local signing identity
/// has none, and so the program that loads PDFium has to be exempt (`scripts/pdf.entitlements`) and the engine, which
/// runs the index and the model and reads the person's files, must not be.
pub const PDF_READER: &str = "search-anything-pdf";

/// Where the PDF reader is for an engine at `engine`: next to it. A path that is not there makes a PDF wait.
pub fn pdf_reader_beside(engine: &std::path::Path) -> PathBuf {
    engine
        .parent()
        .map(|folder| folder.join(PDF_READER))
        .unwrap_or_default()
}

// The reader's numbers that the engine needs, written here because this program does not link the `pdf` crate (that is
// the point of the reader being a program of its own). `tests/pdfs.rs` checks that they are the crate's.
/// Pages of a step of a PDF (`pdf::PDF_STEP`).
pub const PDF_STEP: usize = 30;
/// A PDF's pages past this are left out (`pdf::MAX_PAGES`).
pub const PDF_MAX_PAGES: usize = 5_000;
/// The most text the reader hands over in one step before it stops (`pdf::MAX_CALL_TEXT_BYTES`).
pub const PDF_CALL_TEXT_BYTES: usize = 16 << 20;
/// The most text of one page (`pdf::MAX_PAGE_TEXT_BYTES`).
pub const PDF_PAGE_TEXT_BYTES: usize = 1 << 20;
/// The file name of the PDFium library on this system (`pdf::library_file_name`).
pub const PDFIUM_FILE: &str = if cfg!(target_os = "windows") {
    "pdfium.dll"
} else if cfg!(target_os = "macos") {
    "libpdfium.dylib"
} else {
    "libpdfium.so"
};
/// Whether pages that are pictures are read by Apple Vision (`pdf::ocr_available`): on every Mac the app runs on.
pub const fn vision_available() -> bool {
    cfg!(target_os = "macos")
}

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

/// The most memory a PDF's worker may use. A scan read by Apple Vision peaked at 85 MB (`/usr/bin/time -l`, 2026-12-13,
/// the one-page Scan of the testbed, release build; Vision is most of it) and a worker that renders a page at the
/// 2048-pixel limit holds up to 46 MB of bitmaps besides (`pdf::MAX_BITMAP_BYTES`): 256 MiB is well above both.
///
/// It is also what fits the whole process under its 400 MB limit, which an earlier 320 MiB did not: while the worker
/// lives the process holds its own use (66 MB at most with the encoder let go, measured on the text bomb 2026-12-13),
/// the frame it hears and the strings made of it ([`PDF_PARENT_HOLD`], 36 MiB at most), and the worker can pass its cap
/// by what it allocates between two looks ([`PDF_OVERSHOOT`], measured on the bomb). 66 + 36 + 256 + the overshoot stays
/// under 400 MiB (see `pdf_memory_cap`, which takes the rest from a limit that is lower or an own use that is higher).
/// The audit's text bomb (21 KB, 20 million letters on one page) took PDFium 6.6 GB.
pub const PDF_MEMORY_CAP: u64 = 256 << 20;

/// How often a PDF's worker is looked at: five times as often as a document's ([`POLL`]), since the bomb allocates about
/// 1.5 GB a second and every 50 ms it is not looked at is about 75 MB past the cap. A look costs one system call.
pub const PDF_POLL: Duration = Duration::from_millis(10);

/// The most a PDF's worker was seen to be over [`PDF_MEMORY_CAP`] (peak footprint, looked at every 2 ms, killed by a
/// look every [`PDF_POLL`]) on the text bomb: see the test `the_bomb_is_killed_before_it_passes_its_cap_by_more_than_the_overshoot`
/// for the measurement. Seven runs on 2026-12-13 (Apple silicon, release engine, the test run at utility priority) passed the
/// cap by 2, 2, 6, 9, 10, 12 and 16 MiB; 32 MiB is twice the worst, which is as far as 66 + 36 + 256 + 32 = 390 MiB leaves
/// room under 400.
pub const PDF_OVERSHOOT: u64 = 32 << 20;

/// What the process holds while a PDF's worker lives, beyond its own use before it: the frame it hears (at most
/// [`MAX_PDF_FRAME_BYTES`]) and the strings that are made of it, which the parent has one of each of at the same time.
pub const PDF_PARENT_HOLD: u64 = 2 * (MAX_PDF_FRAME_BYTES as u64);

/// How much memory a PDF's worker may use for a process held to `limit_bytes` that uses `own_bytes` now: what is left of
/// the limit after the frame it will hold ([`PDF_PARENT_HOLD`]) and the overshoot ([`PDF_OVERSHOOT`]), at most
/// [`PDF_MEMORY_CAP`]. As for [`memory_cap`], a kill at less than the whole cap is not a verdict.
pub fn pdf_memory_cap(limit_bytes: u64, own_bytes: Option<u64>) -> u64 {
    match own_bytes {
        Some(own) => limit_bytes
            .saturating_sub(own)
            .saturating_sub(PDF_PARENT_HOLD + PDF_OVERSHOOT)
            .min(PDF_MEMORY_CAP),
        None => PDF_MEMORY_CAP,
    }
}

/// What a PDF worker needs beside the file: rendered pages (the largest, 2048 pixels, takes 46 MB at its peak). Vision
/// is added where it exists ([`VISION_NEED`]).
const PDF_RENDER_NEED: u64 = 48 << 20;

/// What Apple Vision adds to a worker that reads one page with it: measured about 120 MB beyond the same worker without
/// it (2026-12-13). It is counted for every PDF where Vision exists, since nothing says before the first page is read
/// whether one of its pages is a picture.
const VISION_NEED: u64 = 128 << 20;

/// The most text a PDF may leave behind in this process, over all its steps: the same 32 MiB the text of any document is
/// cut at ([`MAX_TEXT_BYTES`]). Real books are a tenth of it (5,000 dense pages of 3 KB are 15 MB). A PDF that passes it
/// keeps the pages before and says where it stopped.
pub const MAX_PDF_TEXT_BYTES: usize = 32 << 20;

/// The largest PDF that is read: PDFium asks for the blocks of the file it needs, and the parent hashes it through a
/// buffer, so the size costs nothing; 2 GiB is a sanity bound as for a zip. Swift has none.
pub const MAX_PDF_FILE_BYTES: u64 = 2 << 30;

/// The most bytes of one PDF frame: the crate stops a call after the page that passed `pdf::MAX_CALL_TEXT_BYTES`
/// (16 MiB), so at most that and two more pages of `pdf::MAX_PAGE_TEXT_BYTES` (a page's text and its glyph-order text),
/// the title (1 KiB) and 13 bytes for each of at most 200 pages, in a buffer of exactly the length the header gives.
pub const MAX_PDF_FRAME_BYTES: usize = PDF_CALL_TEXT_BYTES + 2 * PDF_PAGE_TEXT_BYTES + (8 << 10);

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

/// The largest Word 97-2003 file that is read: `docs`' `max_doc_file_bytes` (128 MiB). Its allocation table (1/128 of the
/// file) is held whole and its text is read in 64 KiB pieces, so what it costs is mostly the text it makes (at most
/// 10 MB, `Limits::max_output_bytes`) and not the file's size.
pub const MAX_DOC_FILE_BYTES: u64 = 128 << 20;

/// The most a Word 97-2003 file is expected to need, besides [`BASE_NEED`]: its text at the output cap (10 MB, in a string
/// that grows by doubling, 16 MB) and the piece table (at most 8 MiB, `Limits::max_doc_clx_bytes`), and the allocation table
/// of a file at the size limit (1 MB). Measured 2026-12-13 (release build, peak resident set of the reader alone): a file of
/// 60 MB of text 14.7 MB; 500,000 pieces 8.9 MB; 100 MB of marks that are dropped 2.6 MB; a directory bomb of 120 MB 2.4 MB.
const DOC_MOST_NEED: u64 = 28 << 20;
const _: () = assert!(
    BASE_NEED + DOC_MOST_NEED < MEMORY_CAP,
    "a Word file is never assumed to need the most"
);

/// The most of a file the worker puts through one buffer when it reads a zip.
const READ_BUFFER: usize = 64 << 10;

/// The size limit for a file of this type.
pub fn file_limit(extension: &str) -> u64 {
    match extension {
        "pdf" => MAX_PDF_FILE_BYTES,
        "html" | "htm" | "rtf" => MAX_WHOLE_FILE_BYTES,
        "doc" => MAX_DOC_FILE_BYTES,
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
    /// The PDF reader, `search-anything-pdf`: a program of its own that is the only one that loads PDFium, so that the
    /// engine can be signed without the right to load any library ([`PDF_READER`]). A test names the one cargo built.
    pub pdf_reader: PathBuf,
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
            pdf_reader: pdf_reader_beside(&std::env::current_exe().unwrap_or_default()),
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
    memory_cap_of(limit_bytes, own_bytes, MEMORY_CAP)
}

/// [`memory_cap`] for a worker whose whole cap is `whole` (a PDF's is [`PDF_MEMORY_CAP`]).
pub fn memory_cap_of(limit_bytes: u64, own_bytes: Option<u64>, whole: u64) -> u64 {
    match own_bytes {
        Some(own) => limit_bytes.saturating_sub(own).min(whole),
        None => whole,
    }
}

/// Whether a process held to `limit_bytes` that uses `own_bytes` has less room than a worker needs (`need`, from
/// [`need_of`]). The caller then lets go of what it can (the encoder, if it is loaded) and looks again, and defers the
/// file if there is still too little.
pub fn is_short_of_room(limit_bytes: u64, own_bytes: Option<u64>, need: u64) -> bool {
    own_bytes.is_some_and(|own| limit_bytes.saturating_sub(own) < need)
}

/// What reading this file is expected to take of memory, at most [`MEMORY_CAP`]. A Word 97-2003 file is 4 times its size up to
/// [`DOC_MOST_NEED`]. html and rtf are read whole and cleaned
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
        // The text a file makes is at most about its size (a byte a character, or two), so 4 times its size until
        // [`DOC_MOST_NEED`]: a 1 MB file is expected to need 4 MB, and none more than 28 MB.
        "doc" => file.metadata().map_or(DOC_MOST_NEED, |meta| {
            meta.len().saturating_mul(4).min(DOC_MOST_NEED)
        }),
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

/// The room a PDF's step needs in a process held to its limit: what the worker is expected to take, at most
/// [`PDF_MEMORY_CAP`] (the worker, a rendered page and, on the Mac, Apple Vision; the file's size is not in it: PDFium reads
/// the blocks it needs), and what the process holds while it lives ([`PDF_PARENT_HOLD`]) and may be passed by
/// ([`PDF_OVERSHOOT`]).
pub fn pdf_need() -> u64 {
    let vision = if vision_available() { VISION_NEED } else { 0 };
    (BASE_NEED + PDF_RENDER_NEED + vision).min(PDF_MEMORY_CAP) + PDF_PARENT_HOLD + PDF_OVERSHOOT
}

/// The processor time a worker may use to read `pages` pages of a PDF, which a document's [`CPU_LIMIT`] (30 s for the
/// file) does not suit: `base` (a document's) and two seconds a page, at most [`PDF_CPU_MAX`] (or `base` if that is
/// more). A page read by Apple Vision takes 0.68 s (the Scan of the testbed, 2026-12-13, release build, Apple silicon) to
/// 0.8 s (the audit's figure for a slower page) of processor time with its render: two seconds is 2.5
/// times the larger, and with the 30 s of `base` a full step of 30 scanned pages may use 90 s, 3.75 times the 24 s it
/// takes, so a slower Mac does not fail a sound scanned book for good. What loops without end is still cut: at the
/// most in 90 s of processor time, which the wall clock ([`WALL_LIMIT`], 300 s) leaves room for.
pub fn pdf_cpu_limit(base: Duration, pages: usize) -> Duration {
    let per_page = Duration::from_secs(2);
    (base + per_page * u32::try_from(pages).unwrap_or(u32::MAX)).min(PDF_CPU_MAX.max(base))
}

/// The most processor time a step of a PDF may use ([`pdf_cpu_limit`]).
pub const PDF_CPU_MAX: Duration = Duration::from_secs(90);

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
    let before = [COMMAND.to_owned(), extension.to_owned()];
    match supervise(
        config,
        &Launch {
            program: &config.program,
            before: &before,
            after: &[],
        },
        input,
        memory,
        MEMORY_CAP,
        POLL,
        cancel,
    ) {
        Supervised::Frame(tag, body) => {
            decode(tag, body).unwrap_or_else(|| Outcome::Failed(STOPPED_WORDS.into()))
        }
        Supervised::Verdict(outcome) => outcome,
    }
}

/// What came of a worker: the frame it answered with, or what is to be said of the file instead.
enum Supervised {
    Frame(u8, Vec<u8>),
    Verdict(Outcome),
}

/// What is started: a program, and the arguments it is given before and after its own deadline.
struct Launch<'a> {
    program: &'a std::path::Path,
    before: &'a [String],
    after: &'a [String],
}

/// Starts the program with the arguments `before`, the worker's own deadline in milliseconds and the arguments `after`
/// (the document's worker is `search-anything-engine extract <extension> <ms>`, the PDF reader is
/// `search-anything-pdf <ms> <pdfium> <from> <to>`), gives it `input` as its stdin and holds it to the limits. `whole`
/// is the memory cap at which a kill is a verdict about the file.
fn supervise(
    config: &Config,
    launch: &Launch,
    input: std::fs::File,
    memory: u64,
    whole: u64,
    poll: Duration,
    cancel: &dyn Fn() -> bool,
) -> Supervised {
    let deadline = config.wall + SELF_DEADLINE_SLACK;
    let mut command = Command::new(launch.program);
    command
        .args(launch.before)
        .arg(deadline.as_millis().to_string())
        .args(launch.after)
        .envs(config.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let later = |why: String| Supervised::Verdict(Outcome::Later(why));
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return later(format!(
                "couldn't start the reader ({}): {e}",
                launch.program.display()
            ));
        }
    };
    let Some(stdout) = child.stdout.take() else {
        end(&mut child);
        return later("couldn't start the reader: no pipe".into());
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
            match rx.recv_timeout(poll) {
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
    let verdict = |outcome: Outcome| Supervised::Verdict(outcome);
    match why {
        Some(Why::Cpu) => return verdict(Outcome::Failed(took_too_long(config.cpu))),
        Some(Why::Memory) if memory >= whole => {
            return verdict(Outcome::Failed(needed_too_much(memory)));
        }
        Some(Why::Memory) => {
            return later(format!(
                "needed more than the {} MB that were free to read",
                memory >> 20
            ));
        }
        Some(Why::Wall) => {
            return later(format!(
                "the reader was still going after {} seconds",
                config.wall.as_secs()
            ));
        }
        Some(Why::Stop) => return verdict(Outcome::Stopped),
        None => {}
    }
    match (heard, status) {
        (Some(Heard::Frame(tag, body)), Some(status)) if status.success() => {
            Supervised::Frame(tag, body)
        }
        (Some(Heard::Nonsense), Some(status)) if status.success() => {
            verdict(Outcome::Failed(STOPPED_WORDS.into()))
        }
        (_, Some(status)) => verdict(ended_badly(status)),
        (_, None) => later("the reader could not be waited for".into()),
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
    let most = match head[0] {
        b'E' => MAX_ERROR_BYTES,
        b'P' => MAX_PDF_FRAME_BYTES,
        b'J' => MAX_RENDER_BYTES,
        _ => MAX_TEXT_BYTES,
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

/// An error frame: `E` and the reader's words about the file.
pub fn error_frame(words: &str) -> Vec<u8> {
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

// ----- PDFs ----------------------------------------------------------------------------------------------------------

/// Where PDFium is, as the engine was told (`--pdfium`, see [`set_pdfium_dir`]).
static PDFIUM_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The folder (or file) the PDFium library is loaded from, given on the command line. Set once, when the program starts;
/// a second call is ignored.
pub fn set_pdfium_dir(dir: PathBuf) {
    let _ = PDFIUM_DIR.set(dir);
}

/// Where PDFium is: what [`set_pdfium_dir`] was given, else (a program built and run in this repository) `Vendor/pdfium/lib`
/// found by walking up from the program, as the shell finds its engine. None when there is none: a PDF then waits.
pub fn pdfium_dir() -> Option<PathBuf> {
    if let Some(dir) = PDFIUM_DIR.get() {
        return Some(dir.clone());
    }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .skip(1)
        .take(6)
        .map(|up| up.join("Vendor/pdfium/lib"))
        .find(|lib| lib.join(PDFIUM_FILE).is_file())
}

/// One page as the worker read it. `text` is what is stored for the page, for keywords and for the meaning: the text
/// layer, or Vision's reading of the page when that was longer, or (a text layer in glyph order, Bengali) the layer as it
/// is, which is the one case the words stored are not words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfPage {
    /// From 1.
    pub number: u32,
    /// The page's words.
    pub text: String,
    /// The page was read as a picture: a scan, or a page that is mostly one.
    pub image: bool,
    /// `text` is Vision's reading.
    pub ocr: bool,
    /// `text` is a layer in glyph order.
    pub garbled: bool,
}

/// What a worker read of one step of a PDF.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PdfPages {
    /// Pages in the file.
    pub total: u32,
    /// The /Title, if the file has one that is not empty.
    pub title: Option<String>,
    /// The pages, in order; a page that would not load or render is not among them.
    pub pages: Vec<PdfPage>,
    /// 0-based page the worker stopped before because it had handed over enough text; the step goes on from there.
    pub next: Option<u32>,
}

/// What came of one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfOutcome {
    /// What the step read.
    Pages(PdfPages),
    /// A verdict about the file, as for [`Outcome::Failed`].
    Failed(String),
    /// Nothing is known about the file, as for [`Outcome::Later`].
    Later(String),
    /// The indexer was told to stop.
    Stopped,
}

/// Reads pages `from..to` (0-based, at most [`PDF_STEP`] of them: the processor limit is made for a step) of `input`,
/// the open PDF, in a worker, held as [`run`] holds one but with [`PDF_MEMORY_CAP`] as the whole cap. `pdfium` is where
/// the library is.
pub fn run_pdf(
    config: &Config,
    input: std::fs::File,
    pdfium: &std::path::Path,
    pages: std::ops::Range<usize>,
    memory: u64,
    cancel: &dyn Fn() -> bool,
) -> PdfOutcome {
    let after = [
        pdfium.display().to_string(),
        pages.start.to_string(),
        pages.end.to_string(),
    ];
    // The processor limit is for the step: more pages, more time (see `pdf_cpu_limit`).
    let config = Config {
        cpu: pdf_cpu_limit(config.cpu, pages.len()),
        ..config.clone()
    };
    // The reader is its own program, not the engine: it is the only one that loads PDFium (see `pdf_reader_beside`).
    if !config.pdf_reader.is_file() {
        return PdfOutcome::Later(format!(
            "the PDF reader is not installed ({}); left for the next sync",
            config.pdf_reader.display()
        ));
    }
    match supervise(
        &config,
        &Launch {
            program: &config.pdf_reader,
            before: &[],
            after: &after,
        },
        input,
        memory,
        PDF_MEMORY_CAP,
        PDF_POLL,
        cancel,
    ) {
        Supervised::Frame(b'P', body) => decode_pdf(&body)
            .map(PdfOutcome::Pages)
            .unwrap_or_else(|| PdfOutcome::Failed(STOPPED_WORDS.into())),
        Supervised::Frame(tag, body) => match decode(tag, body) {
            Some(Outcome::Failed(words)) => PdfOutcome::Failed(words),
            _ => PdfOutcome::Failed(STOPPED_WORDS.into()),
        },
        Supervised::Verdict(Outcome::Failed(words)) => PdfOutcome::Failed(words),
        Supervised::Verdict(Outcome::Later(words)) => PdfOutcome::Later(words),
        Supervised::Verdict(Outcome::Stopped) => PdfOutcome::Stopped,
        Supervised::Verdict(Outcome::Text(_)) => PdfOutcome::Failed(STOPPED_WORDS.into()),
    }
}

// ----- A page's picture ------------------------------------------------------------------------------------------

/// The most bytes of the JPEG of a page the reader hands over (`pdf::MAX_JPEG_BYTES`; a test holds the two together). The
/// reader refuses to make a larger one, and this side refuses to hear one.
pub const MAX_RENDER_BYTES: usize = 4 << 20;

/// The sides a picture may be asked at: Swift's render op clamps to 32 and 2048 (`SearchService.render`).
pub const RENDER_PIXELS_MIN: u32 = 32;
/// See [`RENDER_PIXELS_MIN`]; `pdf::MAX_RENDER_PIXELS`.
pub const RENDER_PIXELS_MAX: u32 = 2048;

/// The most memory the reader may use to render one page. A page at 2048 pixels holds up to 46 MB of bitmaps (PDFium's
/// 4-byte bitmap, the copy `pdfium-render` makes of it and the 3-byte RGB) plus the library and the JPEG encoder; a Letter
/// page measured 11 MB of peak footprint at 1024 pixels and 31 MB at 2048 (2026-12-13, release build; `rust/DECISIONS.md`),
/// so a square page at 2048 is some 55 MB. 160 MiB is about three times that. A page that takes PDFium gigabytes to parse
/// (the audit's text bomb) is killed by this cap, 0.25 s after it is started (measured, test).
pub const RENDER_MEMORY_CAP: u64 = 160 << 20;

/// The most processor time one render may use. A page renders in milliseconds to a second (measured, DECISIONS.md); a page
/// that PDFium takes longer for is not one a preview waits for.
pub const RENDER_CPU: Duration = Duration::from_secs(10);

/// The most time one render may take by the clock, the reader's own deadline being this and 5 s more. The search service
/// answers one question at a time, so this is also the longest a search can wait behind a preview.
pub const RENDER_WALL: Duration = Duration::from_secs(15);

/// The renders running at once, in this process: one. A preview is asked for as a person scrolls, and a second PDFium
/// would be a second 46 MB bitmap and a second processor; the next waits its turn.
static RENDERING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The picture of page `page` (from 1) of `input`, the open PDF, as a JPEG of the long side `pixels` (at most
/// [`RENDER_PIXELS_MAX`]), made by the PDF reader in a worker held to [`RENDER_MEMORY_CAP`], [`RENDER_CPU`] and
/// [`RENDER_WALL`] (`memory` lowers the first, as for [`run_pdf`]). The words of the error are the reader's, or say which limit it passed.
pub fn run_render(
    config: &Config,
    input: std::fs::File,
    pdfium: &std::path::Path,
    page: u32,
    pixels: u32,
    memory: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
    if !(RENDER_PIXELS_MIN..=RENDER_PIXELS_MAX).contains(&pixels) {
        return Err(format!(
            "a picture of {pixels} pixels is not between {RENDER_PIXELS_MIN} and {RENDER_PIXELS_MAX}"
        ));
    }
    if !config.pdf_reader.is_file() {
        return Err(format!(
            "the PDF reader is not installed ({})",
            config.pdf_reader.display()
        ));
    }
    // The limits of the worker's own configuration count when they are stricter (a test's), never when they are looser.
    let config = Config {
        cpu: config.cpu.min(RENDER_CPU),
        wall: config.wall.min(RENDER_WALL),
        ..config.clone()
    };
    let before = ["render".to_owned()];
    let after = [
        pdfium.display().to_string(),
        page.to_string(),
        pixels.to_string(),
    ];
    // A poisoned lock held nothing that matters: it only keeps two renders apart.
    let _one_at_a_time = RENDERING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match supervise(
        &config,
        &Launch {
            program: &config.pdf_reader,
            before: &before,
            after: &after,
        },
        input,
        memory.min(RENDER_MEMORY_CAP),
        RENDER_MEMORY_CAP,
        PDF_POLL,
        cancel,
    ) {
        Supervised::Frame(b'J', body) if !body.is_empty() => Ok(body),
        Supervised::Frame(tag, body) => match decode(tag, body) {
            Some(Outcome::Failed(words)) => Err(words),
            _ => Err(STOPPED_WORDS.into()),
        },
        Supervised::Verdict(Outcome::Failed(words) | Outcome::Later(words)) => Err(words),
        Supervised::Verdict(Outcome::Stopped | Outcome::Text(_)) => Err(STOPPED_WORDS.into()),
    }
}

/// The reader's answer for a rendered page: one frame tagged `J` whose body is the JPEG, or an error frame when it is
/// larger than [`MAX_RENDER_BYTES`]. The PDF reader (`search-anything-pdf render`) writes it.
pub fn render_frame(jpeg: &[u8]) -> Vec<u8> {
    if jpeg.is_empty() || jpeg.len() > MAX_RENDER_BYTES {
        return error_frame("unreadable: the page's picture is too large");
    }
    let mut out = Vec::with_capacity(HEAD + jpeg.len());
    out.push(b'J');
    out.extend_from_slice(&u32::try_from(jpeg.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(jpeg);
    out
}

const NO_NEXT: u32 = u32::MAX;

/// The frame body of a step: `total`, `next` (or [`NO_NEXT`]), the title (length, bytes), the pages (count, then for each
/// its number, a byte of flags, the text's length and bytes), all numbers 4 bytes little endian.
fn encode_pdf(read: &PdfPages) -> Vec<u8> {
    let mut out = Vec::new();
    let put = |out: &mut Vec<u8>, n: usize| {
        out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes())
    };
    out.extend_from_slice(&read.total.to_le_bytes());
    out.extend_from_slice(&read.next.unwrap_or(NO_NEXT).to_le_bytes());
    let title = read.title.as_deref().unwrap_or("");
    put(&mut out, title.len());
    out.extend_from_slice(title.as_bytes());
    put(&mut out, read.pages.len());
    for page in &read.pages {
        out.extend_from_slice(&page.number.to_le_bytes());
        out.push(u8::from(page.image) | u8::from(page.ocr) << 1 | u8::from(page.garbled) << 2);
        put(&mut out, page.text.len());
        out.extend_from_slice(page.text.as_bytes());
    }
    out
}

/// A cursor over a frame body that says `None` instead of reading past its end.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn number(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_le_bytes)
    }
    fn text(&mut self) -> Option<String> {
        let len = usize::try_from(self.number()?).ok()?;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

/// What [`encode_pdf`] wrote, or `None` for anything else: a worker that does not speak our protocol is not believed.
fn decode_pdf(body: &[u8]) -> Option<PdfPages> {
    let mut at = Cursor(body);
    let total = at.number()?;
    let next = at.number()?;
    let title = at.text()?;
    let count = usize::try_from(at.number()?).ok()?;
    // A page takes at least 9 bytes: a count that the body could not hold is nonsense, and must not size a `Vec`.
    if count > body.len() / 9 {
        return None;
    }
    let mut pages = Vec::with_capacity(count);
    for _ in 0..count {
        let number = at.number()?;
        let flags = *at.take(1)?.first()?;
        pages.push(PdfPage {
            number,
            image: flags & 1 != 0,
            ocr: flags & 2 != 0,
            garbled: flags & 4 != 0,
            text: at.text()?,
        });
    }
    at.0.is_empty().then_some(PdfPages {
        total,
        title: (!title.is_empty()).then_some(title),
        pages,
        next: (next != NO_NEXT).then_some(next),
    })
}

/// The PDF reader's answer for what it read: one frame tagged `P`, or an error frame when the text is more than a frame
/// holds. The PDF reader (`search-anything-pdf`) writes it.
pub fn pdf_frame(read: &PdfPages) -> Vec<u8> {
    let body = encode_pdf(read);
    if body.len() > MAX_PDF_FRAME_BYTES {
        return error_frame("unreadable: more text than is read");
    }
    let mut out = Vec::with_capacity(HEAD + body.len());
    out.push(b'P');
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&body);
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
    let Some(file) = take_stdin_as_worker(Duration::from_millis(milliseconds)) else {
        return 1;
    };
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

/// What every worker does first, whatever it reads (the engine's `extract` and the PDF reader): lives only as long as its
/// parent does and `deadline` (a thread looks at the parent's pid every 250 ms, and ends the process with [`EXIT_ORPHAN`]
/// when it changes or the deadline has passed), runs at the QoS class utility, and takes its stdin, the document already
/// open, as a file (a copy of the descriptor, not a file opened by name). None: the system refused a thread or the
/// descriptor, which is not the file's doing.
pub fn take_stdin_as_worker(deadline: Duration) -> Option<std::fs::File> {
    let parent = std::os::unix::process::parent_id();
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
        return None;
    }
    // The system may refuse; the worker then reads at the QoS it was started with, which is also the parent's clamp.
    let _ = governor::lower_priority(governor::Scope::ThreadUtility);
    let owned = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
    Some(std::fs::File::from(owned))
}

/// Writes a frame to stdout and returns the exit code of a worker that did: 0, or 1 when the write failed.
pub fn write_frame(frame: &[u8]) -> i32 {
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

    fn page(number: u32, text: &str) -> PdfPage {
        PdfPage {
            number,
            text: text.into(),
            image: false,
            ocr: false,
            garbled: false,
        }
    }

    /// The engine does not link the `pdf` crate, so it writes down the numbers it needs of it. The crate is still built for
    /// the PDF reader, so this is where they are held to it.
    #[test]
    fn the_numbers_the_engine_keeps_of_the_pdf_crate_are_the_crates() {
        assert_eq!(PDF_STEP, pdf::PDF_STEP);
        assert_eq!(PDF_MAX_PAGES, pdf::MAX_PAGES);
        assert_eq!(PDF_CALL_TEXT_BYTES, pdf::MAX_CALL_TEXT_BYTES);
        assert_eq!(PDF_PAGE_TEXT_BYTES, pdf::MAX_PAGE_TEXT_BYTES);
        assert_eq!(MAX_RENDER_BYTES, pdf::MAX_JPEG_BYTES);
        assert_eq!(RENDER_PIXELS_MAX, pdf::MAX_RENDER_PIXELS);
        assert_eq!(vision_available(), pdf::ocr_available());
        assert_eq!(
            std::ffi::OsString::from(PDFIUM_FILE),
            pdf::library_file_name()
        );
    }

    #[test]
    fn the_pdf_reader_is_looked_for_next_to_the_engine() {
        assert_eq!(
            pdf_reader_beside(std::path::Path::new("/app/helper/search-anything-engine")),
            PathBuf::from("/app/helper/search-anything-pdf")
        );
    }

    #[test]
    fn a_pdf_step_survives_the_frame() {
        let read = PdfPages {
            total: 120,
            title: Some("Harbour log".into()),
            pages: vec![
                page(1, "one"),
                PdfPage {
                    image: true,
                    ocr: true,
                    ..page(3, "three \u{e9}")
                },
                PdfPage {
                    garbled: true,
                    ..page(4, "")
                },
            ],
            next: Some(4),
        };
        assert_eq!(decode_pdf(&encode_pdf(&read)), Some(read));
        let bare = PdfPages::default();
        assert_eq!(decode_pdf(&encode_pdf(&bare)), Some(bare));
    }

    #[test]
    fn a_pdf_frame_that_is_cut_padded_or_lies_about_its_pages_is_not_believed() {
        let body = encode_pdf(&PdfPages {
            total: 2,
            pages: vec![page(1, "one"), page(2, "two")],
            ..PdfPages::default()
        });
        assert!(decode_pdf(&body[..body.len() - 1]).is_none());
        assert!(decode_pdf(&[body.clone(), vec![0]].concat()).is_none());
        // A count of four billion pages in a body of 20 bytes must not size anything.
        let mut lying = body.clone();
        lying[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_pdf(&lying).is_none());
        // Text that is not text.
        let mut bad = encode_pdf(&PdfPages {
            pages: vec![page(1, "x")],
            ..PdfPages::default()
        });
        let last = bad.len() - 1;
        bad[last] = 0xFF;
        assert!(decode_pdf(&bad).is_none());
    }

    #[test]
    fn a_pdf_frame_may_be_as_big_as_the_crates_call_and_no_bigger() {
        const { assert!(PDF_CALL_TEXT_BYTES + 2 * PDF_PAGE_TEXT_BYTES < MAX_PDF_FRAME_BYTES) };
        const { assert!(MAX_PDF_FRAME_BYTES < 2 * PDF_CALL_TEXT_BYTES) };
        let mut head = vec![b'P'];
        head.extend_from_slice(&(MAX_PDF_FRAME_BYTES as u32 + 1).to_le_bytes());
        assert!(matches!(hear(&head[..]), Some(Heard::Nonsense)));
    }

    #[test]
    fn a_pdfs_processor_time_grows_with_its_step_up_to_a_most_and_is_at_least_two_and_a_half_times_the_measured_cost()
     {
        let base = CPU_LIMIT;
        assert_eq!(pdf_cpu_limit(base, 1), Duration::from_secs(32));
        assert_eq!(pdf_cpu_limit(base, 30), PDF_CPU_MAX);
        assert_eq!(pdf_cpu_limit(base, 500), PDF_CPU_MAX);
        // A limit already higher than the most is not lowered.
        assert_eq!(
            pdf_cpu_limit(Duration::from_secs(120), 30),
            Duration::from_secs(120)
        );
        // 0.8 s a page (Vision and the render, measured) with a margin of at least 2.5, for the steps there are.
        for pages in 1..=PDF_STEP {
            let need = Duration::from_millis(800) * pages as u32;
            assert!(
                pdf_cpu_limit(base, pages) >= need.mul_f64(2.5),
                "{pages} pages"
            );
        }
    }

    #[test]
    fn a_pdf_needs_the_worker_a_rendered_page_and_vision_where_it_is_and_stays_under_its_cap() {
        let need = pdf_need();
        let held = PDF_PARENT_HOLD + PDF_OVERSHOOT;
        assert!(need >= BASE_NEED + PDF_RENDER_NEED + held);
        let vision_need = BASE_NEED + PDF_RENDER_NEED + VISION_NEED + held;
        assert_eq!(need >= vision_need, vision_available());
        assert!(need <= PDF_MEMORY_CAP + held);
        // A process held to 400 MiB with the 66 MB it was seen to use (the encoder let go) has room for the whole cap, the
        // frame it holds and the overshoot, and it is not past the limit with them: the worker's cap plus those fits.
        let own = 66 << 20;
        assert_eq!(pdf_memory_cap(400 << 20, Some(own)), PDF_MEMORY_CAP);
        assert!(own + PDF_PARENT_HOLD + PDF_MEMORY_CAP + PDF_OVERSHOOT <= 400 << 20);
        // With less room the cap is what is left after the frame and the overshoot, never more than the cap.
        assert_eq!(
            pdf_memory_cap(400 << 20, Some(200 << 20)),
            (200 << 20) - held
        );
        assert_eq!(pdf_memory_cap(100 << 20, Some(200 << 20)), 0);
        assert_eq!(pdf_memory_cap(400 << 20, None), PDF_MEMORY_CAP);
        // A step's polls are the cheap ones, and the bomb allocates what it does in fewer than one of the documents'.
        assert!(PDF_POLL < POLL);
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
        // A Word 97-2003 file: 4 times its size, and never more than the text and tables it can make (it is not read whole).
        assert_eq!(need_of("doc", &small), BASE_NEED + 4000);
        assert_eq!(need_of("doc", &big), BASE_NEED + DOC_MOST_NEED);
    }

    #[test]
    fn a_word_file_has_its_own_size_limit() {
        assert_eq!(file_limit("doc"), MAX_DOC_FILE_BYTES);
        assert_eq!(MAX_DOC_FILE_BYTES, 128 << 20);
        assert!(file_limit("doc") < file_limit("docx") && file_limit("doc") > file_limit("rtf"));
    }
}
