//! The models the app can download, all of them optional (DECISIONS 17): one table of pins, and the one downloader that
//! fetches them. A person chooses each in Settings → Models; with none, the app still finds files by their words.
//!
//! Every address is pinned to one revision of its repository, and a file is the one with its size and SHA-256, whatever the
//! server sends. It is written under a name of its own (`….part`, so a stop or a crash leaves something to resume) and gets
//! its final name only after both checks, so a file with the final name is always a whole, checked one (the same rule as
//! the Swift helper's `download-model` follows, which the Mac app still uses). The transfer itself is `curl`, which every
//! system this app runs on has; the checks are ours.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

// MARK: The table

/// Which download. A fourth would go here: Qwen's picture part (668 MB), which lets descriptions read pictures. It would
/// have its own row below and `requires` the descriptions' model; nothing else in the shell names a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Id {
    /// EmbeddingGemma 2's text half: finds text by meaning.
    Text,
    /// EmbeddingGemma 2's picture and sound half: finds photos, scanned pages, audio and video by meaning.
    Media,
    /// Qwen3.5-2B: writes summaries of methods and descriptions of documents.
    Purpose,
}

impl Id {
    /// The name the pages use for it (`models_info`'s `id`).
    pub const fn key(self) -> &'static str {
        match self {
            Id::Text => "text",
            Id::Media => "media",
            Id::Purpose => "purpose",
        }
    }

    pub fn from_key(key: &str) -> Option<Id> {
        TABLE.iter().map(|pin| pin.id).find(|id| id.key() == key)
    }
}

/// One file the app may download.
#[derive(Debug)]
pub struct Pin {
    pub id: Id,
    /// The file's name in the models folder.
    pub file: &'static str,
    repository: &'static str,
    revision: &'static str,
    /// Its size in bytes.
    pub bytes: u64,
    /// Its SHA-256, lowercase hex.
    pub sha256: &'static str,
    /// What it adds, in the words the page shows.
    pub title: &'static str,
    pub enables: &'static str,
    /// The size as the page shows it before anything is downloaded.
    pub size_shown: &'static str,
    /// What has to be chosen with it: it can't work alone.
    pub requires: Option<Id>,
}

impl Pin {
    /// The pinned address.
    pub fn url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/{}/{}", self.repository, self.revision, self.file)
    }
}

/// The pins. The first two are `ModelFiles.text` and `.media` in Sources/DigUpKit/ModelFiles.swift (a test reads that file and
/// compares); the third is the descriptions' model.
pub const TABLE: [Pin; 3] = [
    Pin {
        id: Id::Text,
        file: "embeddinggemma-2-Q8_0.gguf",
        repository: "ggml-org/embeddinggemma-2-GGUF",
        revision: "bfcd298762cc34d0357ece5ebdd31791a3a374d8",
        bytes: 309_855_456,
        sha256: "2188ac1deca4b77dffefd603c2776a9d76d9d74ec01841392982ebb840b09135",
        title: "Find text by meaning",
        enables: "Finds notes, documents and code by what they mean, not only by the words they use.",
        size_shown: "310 MB",
        requires: None,
    },
    Pin {
        id: Id::Media,
        file: "mmproj-embeddinggemma-2-Q8_0.gguf",
        repository: "ggml-org/embeddinggemma-2-GGUF",
        revision: "bfcd298762cc34d0357ece5ebdd31791a3a374d8",
        bytes: 554_821_024,
        sha256: "c4a8a52691ecef40618438928bdf9e68379b854e24166f292592353db0aab64f",
        title: "Find photos and scanned pages",
        enables: "Reads pictures, scanned pages, sound and video, and PDF and .doc files too.",
        size_shown: "555 MB",
        requires: Some(Id::Text),
    },
    Pin {
        id: Id::Purpose,
        file: "Qwen3.5-2B-Q4_K_M.gguf",
        repository: "unsloth/Qwen3.5-2B-GGUF",
        revision: "f6d5376be1edb4d416d56da11e5397a961aca8ae",
        bytes: 1_280_835_840,
        sha256: "aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223",
        title: "Summaries and document descriptions",
        enables: "Writes a sentence about each method of your code, and about each document, so they can be found by what they do.",
        size_shown: "1.3 GB",
        requires: Some(Id::Text),
    },
];

/// The pin for `id`.
pub fn pin(id: Id) -> &'static Pin {
    match id {
        Id::Text => &TABLE[0],
        Id::Media => &TABLE[1],
        Id::Purpose => &TABLE[2],
    }
}

/// The descriptions' model.
pub fn purpose() -> &'static Pin {
    pin(Id::Purpose)
}

/// The two halves of the search model, in the order they are fetched.
pub const SEARCH_HALVES: [Id; 2] = [Id::Text, Id::Media];

/// The file, when it is in `folder` at the right size. Whole and checked by the way it got its name.
pub fn present(folder: &Path, pin: &Pin) -> Option<PathBuf> {
    let file = folder.join(pin.file);
    std::fs::metadata(&file).ok().filter(|m| m.is_file() && m.len() == pin.bytes).map(|_| file)
}

/// How often a running download looks at its stop flag and its size.
const POLL: Duration = Duration::from_millis(250);
/// The most redirects the address may go through (Hugging Face sends the file from its CDN).
const MAX_REDIRECTS: &str = "5";
/// Size of the pieces the checksum reads.
const READ_PIECE: usize = 8 << 20;

/// The SHA-256 of a file as lowercase hex, read in pieces of 8 MB. With `stop`, a look at it between pieces: a stop gives an
/// `Interrupted` error.
pub fn sha256_of(path: &Path, stop: Option<&AtomicBool>) -> std::io::Result<String> {
    #[cfg(test)]
    HASHED.with(|n| n.set(n.get() + 1));
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut piece = vec![0u8; READ_PIECE];
    loop {
        if stop.is_some_and(|stop| stop.load(Ordering::SeqCst)) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut piece)?;
        if n == 0 {
            break;
        }
        hasher.update(&piece[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
thread_local! {
    /// How many times this thread has worked out a file's sum: a test that a file is read once looks at it.
    static HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a file's size and modification time were when its SHA-256 was last checked in this process, and whether it was the
/// pinned one. One entry per file, at most `MOST_CHECKED` (the table has three; a file a person points `--models` at that
/// is not in it would only evict).
type Checked = Vec<(PathBuf, u64, std::time::SystemTime, bool)>;
const MOST_CHECKED: usize = 8;
static CHECKED: std::sync::Mutex<Checked> = std::sync::Mutex::new(Vec::new());

fn remembered(known: &Checked, file: &Path, size: u64, modified: std::time::SystemTime) -> Option<bool> {
    known.iter().find(|(path, s, m, _)| path == file && *s == size && *m == modified).map(|entry| entry.3)
}

fn remember(known: &mut Checked, file: &Path, size: u64, modified: std::time::SystemTime, good: bool) {
    known.retain(|(path, ..)| path != file);
    if known.len() >= MOST_CHECKED {
        known.remove(0);
    }
    known.push((file.to_path_buf(), size, modified, good));
}

/// `verified`, giving up (None) when `stop` is set: looked at between the 8 MB pieces, so a stop is heard within a few
/// hundredths of a second whatever the disk (the program quitting or a person switching descriptions off must not wait for
/// 1.3 GB to be read). A file given up on is not remembered as bad.
pub fn verified_unless_stopped(folder: &Path, pin: &Pin, stop: &AtomicBool) -> Option<PathBuf> {
    verified_as(&present(folder, pin)?, pin.sha256, Some(stop))
}

fn verified_as(file: &Path, sha256: &str, stop: Option<&AtomicBool>) -> Option<PathBuf> {
    verified_in(&CHECKED, file, sha256, stop)
}

/// How long a check with a `stop` waits for another check of the same process to end before giving up (a check of 1.3 GB on a
/// slow disk takes minutes; this is only so that the wait can never be for ever).
const LONGEST_LOCK_WAIT: Duration = Duration::from_secs(30 * 60);
/// How often that wait looks at the stop flag.
const LOCK_POLL: Duration = Duration::from_millis(20);

/// The lock on what is known, waited for in a way that hears `stop`: `None` when it was set, or the wait ran out.
fn lock_unless_stopped<'a>(known: &'a std::sync::Mutex<Checked>, stop: Option<&AtomicBool>) -> Option<std::sync::MutexGuard<'a, Checked>> {
    let Some(stop) = stop else {
        return Some(known.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    };
    let began = std::time::Instant::now();
    loop {
        match known.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if stop.load(Ordering::SeqCst) || began.elapsed() >= LONGEST_LOCK_WAIT {
            return None;
        }
        std::thread::sleep(LOCK_POLL);
    }
}

fn verified_in(known: &std::sync::Mutex<Checked>, file: &Path, sha256: &str, stop: Option<&AtomicBool>) -> Option<PathBuf> {
    match check_in(known, file, sha256, stop) {
        Check::Good(file) => Some(file),
        Check::NotTheModel | Check::Unreadable(_) | Check::Stopped => None,
    }
}

/// How a check of a file ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    /// The file is whole and is the pinned model.
    Good(PathBuf),
    /// Its sum was worked out to the end and is not the pinned one (or its size is not).
    NotTheModel,
    /// It could not be read to the end (a disk error, a permission): nothing is known about it, and nothing is remembered.
    Unreadable(String),
    /// A stop (or the wait for the lock running out) ended the check: nothing is known, nothing is remembered.
    Stopped,
}

/// [`verified_unless_stopped`] saying why it failed, so that the page can tell a file that isn't the model from one that
/// couldn't be read.
pub fn verify(folder: &Path, pin: &Pin, stop: &AtomicBool) -> Check {
    match present(folder, pin) {
        Some(file) => check_in(&CHECKED, &file, pin.sha256, Some(stop)),
        None => Check::NotTheModel,
    }
}

fn check_in(known: &std::sync::Mutex<Checked>, file: &Path, sha256: &str, stop: Option<&AtomicBool>) -> Check {
    let Some((size, modified)) = std::fs::metadata(file).ok().and_then(|meta| Some((meta.len(), meta.modified().ok()?))) else {
        return Check::Unreadable("its size and date can't be read".into());
    };
    let Some(mut known) = lock_unless_stopped(known, stop) else {
        return Check::Stopped;
    };
    if let Some(good) = remembered(&known, file, size, modified) {
        return if good { Check::Good(file.to_path_buf()) } else { Check::NotTheModel };
    }
    // Held while the file is read: a second asker waits for the answer instead of reading it as well.
    let good = match sha256_of(file, stop) {
        Ok(sum) => sum == sha256,
        // Stopped part-way: nothing is known about the file, and nothing is remembered.
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Check::Stopped,
        // Any other error says nothing about the bytes: not remembered as bad.
        Err(error) => return Check::Unreadable(error.to_string()),
    };
    remember(&mut known, file, size, modified, good);
    if good { Check::Good(file.to_path_buf()) } else { Check::NotTheModel }
}

/// What became of a copy of a model that is in another program's folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Adopted {
    /// A second name for the same file (same volume); nothing was copied.
    Linked,
    /// Copied, then checked again.
    Copied,
    /// There is nothing to take, or we already have it.
    Nothing,
    /// The file there is not the pinned model (its sum worked out to the end): nothing was made.
    NotTheModel,
    /// It could not be done, in words for a person (or a stop ended it).
    Failed(String),
}

/// Takes a copy of the model out of `theirs` (another program's folder, which is only ever READ: nothing is written, renamed
/// or deleted there) into `own`, when `own` has none and the one in `theirs` is a regular file (not a link) that passes the
/// pinned SHA-256. A hard link when `link` can make one (same volume, no space used); else it is copied, in pieces that look at
/// `stop`, to `<file>.adopt` and given its name after its sum is checked again. Afterwards the model is always used from `own`,
/// and its sum is remembered, so it is not read again to be checked. `still` is asked before the check and again just before
/// the link or copy is made (the check takes seconds, and the person may have switched the model off or deleted it since):
/// when it says no, nothing is made.
pub fn adopt_from(
    theirs: &Path, own: &Path, pin: &Pin, stop: &AtomicBool, still: &dyn Fn() -> bool,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Adopted {
    if present(own, pin).is_some() || !still() {
        return Adopted::Nothing;
    }
    // A link in their folder may point anywhere, and may be changed under us: only a regular file is taken.
    if theirs.join(pin.file).symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Adopted::Failed("it is a link, not a file".into());
    }
    let Some(source) = present(theirs, pin) else {
        return Adopted::Nothing;
    };
    match verify(theirs, pin, stop) {
        Check::Good(_) => {}
        Check::NotTheModel => return Adopted::NotTheModel,
        Check::Unreadable(why) => return Adopted::Failed(why),
        Check::Stopped => return Adopted::Failed("stopped".into()),
    }
    if !still() {
        return Adopted::Nothing;
    }
    if let Err(error) = std::fs::create_dir_all(own) {
        return Adopted::Failed(format!("can't make {}: {error}", own.display()));
    }
    let target = own.join(pin.file);
    // Anything in the way (a file of the wrong size left by hand or an older version) is ours to replace; only `own` is touched.
    if target.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(&target);
    }
    if link(&source, &target).is_ok() {
        remember_verified(&target, stop);
        return Adopted::Linked;
    }
    let copy = own.join(format!("{}.adopt", pin.file));
    let result = copy_stoppable(&source, &copy, stop).and_then(|()| std::fs::rename(&copy, &target));
    if let Err(error) = result {
        let _ = std::fs::remove_file(&copy);
        return Adopted::Failed(if error.kind() == std::io::ErrorKind::Interrupted {
            "stopped".into()
        } else {
            format!("can't copy the model: {error}")
        });
    }
    match verify(own, pin, stop) {
        Check::Good(_) => Adopted::Copied,
        other => {
            let _ = std::fs::remove_file(&target);
            Adopted::Failed(match other {
                Check::NotTheModel => "the copy isn't the model".into(),
                Check::Unreadable(why) => why,
                _ => "stopped".into(),
            })
        }
    }
}

/// `std::fs::copy` in pieces of 8 MB with a look at `stop` between them (an `Interrupted` error when it is set): quitting must
/// not wait for 1.3 GB to be written. `to` is made new.
fn copy_stoppable(from: &Path, to: &Path, stop: &AtomicBool) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut reader = std::fs::File::open(from)?;
    let mut writer = std::fs::File::create(to)?;
    let mut piece = vec![0u8; READ_PIECE];
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped"));
        }
        let n = reader.read(&mut piece)?;
        if n == 0 {
            return writer.flush();
        }
        writer.write_all(&piece[..n])?;
    }
}

/// Removes what an adoption that was cut short (a crash, a power cut) left in OUR folder: `<file>.adopt` for each pin. Nothing
/// else there is touched, and nothing anywhere else.
pub fn remove_adopt_leftovers(own: &Path, pins: &[&Pin]) {
    for pin in pins {
        let _ = std::fs::remove_file(own.join(format!("{}.adopt", pin.file)));
    }
}

/// The start-up sequence: the leftovers of an earlier adoption are removed from `own`, then each of `pins` is taken from
/// `theirs` with `adopt_from`, one after the other (the check of a file is one read of all of it), in the order given. What each
/// became is given with its id; one that failed does not hold the next back. `wanted` says whether a pin is still wanted
/// (asked before each file's check and again before its link or copy).
pub fn take_from(
    theirs: &Path, own: &Path, pins: &[&Pin], stop: &AtomicBool, wanted: impl Fn(&Pin) -> bool,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Vec<(Id, Adopted)> {
    remove_adopt_leftovers(own, pins);
    pins.iter().map(|pin| (pin.id, adopt_from(theirs, own, pin, stop, &|| wanted(pin), &link))).collect()
}

/// Whether any of `done` made a model of ours.
pub fn any_taken(done: &[(Id, Adopted)]) -> bool {
    done.iter().any(|(_, result)| matches!(result, Adopted::Linked | Adopted::Copied))
}

/// Notes that `file`, as it is now (size and modification time), has the sum that was asked for: a download works the sum out
/// as its own check, so `verified` need not read 1.3 GB again to say the same.
fn remember_verified(file: &Path, stop: &AtomicBool) {
    let Some((size, modified)) = std::fs::metadata(file).ok().and_then(|meta| Some((meta.len(), meta.modified().ok()?))) else {
        return;
    };
    // Only a note to save a later read: when the lock can't be had at once (another check holds it) it is left unwritten.
    let Some(mut known) = lock_unless_stopped(&CHECKED, Some(stop)) else {
        return;
    };
    remember(&mut known, file, size, modified, true);
}

/// How a download ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file is in the folder, checked.
    Done,
    /// It was stopped; what was fetched is kept to resume.
    Stopped,
    /// It failed, in words a person reads, and trying again is pointless: a file that is not the expected one is deleted.
    Failed(String),
    /// The transfer broke off (a dropped link, a server that answered nothing): what was fetched is kept to resume, and
    /// trying again after a wait may well work.
    Dropped(String),
    /// A server that said "not now" (HTTP 429, or 503 with a `Retry-After`): like `Dropped`, and the wait is at least what it
    /// asked, up to `MOST_RETRY_AFTER`.
    Throttled(String, Duration),
    /// There is no network (curl 6: name not resolved, 7: can't connect, 28: timed out): tried again with no count limit, as
    /// long as the app runs, since a laptop that is closed on a train comes back.
    Offline(String),
}

/// The longest wait a server's `Retry-After` is honoured for: five minutes. A server that asks for more is waited for no longer
/// than this (the transfer is tried again then, and the server may say so again).
pub const MOST_RETRY_AFTER: Duration = Duration::from_secs(300);

/// What a finished curl means. `code` is its exit code, `http` the status it printed (`%{http_code}`, 0 when none was got),
/// `retry_after` the server's `Retry-After` in seconds when it gave one as a number, `why` the words for a person.
///
/// * Permanent: an address curl won't speak or understand (1, 3), and an HTTP answer that retrying doesn't change (every 4xx
///   but 408 and 429: 401, 403 and 404 are a file that is gone or not ours to read).
/// * Throttled: 429, and 503 with a `Retry-After`.
/// * No network: 6, 7, and 28 when the attempt received no bytes (`grew`: the part is longer than when it began). (35, a failed TLS handshake, is not here: a network that is up with a certificate that is wrong
///   is not one that comes back, so it counts against `MOST_DROPS` like the other breaks.)
/// * Anything else (a reset, a timeout of the speed limit, 408, other 5xx): a break to try again after a wait, `MOST_DROPS` times.
pub fn classify(code: Option<i32>, http: u16, retry_after: Option<u64>, grew: bool, why: String) -> Outcome {
    match code {
        Some(0) => Outcome::Done,
        Some(1 | 3) => Outcome::Failed(why),
        Some(22) => match http {
            429 => Outcome::Throttled(why, throttle_wait(retry_after)),
            503 if retry_after.is_some() => Outcome::Throttled(why, throttle_wait(retry_after)),
            408 | 500..=599 => Outcome::Dropped(why),
            _ => Outcome::Failed(why),
        },
        Some(6 | 7) => Outcome::Offline(why),
        // 28 is a timeout of any kind: with nothing received it is no network (a connection that never came); after bytes
        // arrived it is a stall (`--speed-limit`) or the longest time (`--max-time`), a break like the others.
        Some(28) if !grew => Outcome::Offline(why),
        _ => Outcome::Dropped(why),
    }
}

/// What a server asked to wait, at most `MOST_RETRY_AFTER`; with no ask, nothing (the usual wait applies).
fn throttle_wait(retry_after: Option<u64>) -> Duration {
    Duration::from_secs(retry_after.unwrap_or(0)).min(MOST_RETRY_AFTER)
}

/// What a fetch is asked for. `file` is the final name in the folder. `proto` is what curl may speak (`=https`); only a test
/// passes another.
pub struct Fetch<'a> {
    pub file: &'a str,
    pub url: &'a str,
    pub proto: &'a str,
    pub bytes: u64,
    pub sha256: &'a str,
}

/// Fetches the file into `folder` (made if it isn't there), resuming a part that is there, and gives it its name only
/// when its size and SHA-256 are the expected ones. `progress` is told the bytes fetched, about four times a second.
/// `stop` ends it at the next look.
pub fn download(folder: &Path, fetch: &Fetch<'_>, stop: &AtomicBool, progress: impl Fn(u64)) -> Outcome {
    if let Err(error) = std::fs::create_dir_all(folder) {
        return Outcome::Failed(format!("can't make {}: {error}", folder.display()));
    }
    let (file, part) = (folder.join(fetch.file), folder.join(format!("{}.part", fetch.file)));
    adopt_partial(folder, fetch.file);
    if file.is_file() {
        // A file with the final name that isn't the right one (left by hand, or by a different version) is replaced.
        if std::fs::metadata(&file).is_ok_and(|m| m.len() == fetch.bytes) {
            match sha256_of(&file, Some(stop)) {
                Ok(sum) if sum == fetch.sha256 => {
                    remember_verified(&file, stop);
                    return Outcome::Done;
                }
                // Told to stop part-way: nothing is known against the file, so it is not touched. Only a sum that was worked
                // out to the end and was not the pinned one makes a whole-size file something to replace.
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Outcome::Stopped,
                // Not read to the end for another reason: the file may be fine, so it is not replaced.
                Err(error) => return Outcome::Failed(format!("can't read {} to check it: {error}", file.display())),
                // Read to the end and not the model: replaced.
                Ok(_) => {}
            }
        }
        if let Err(error) = std::fs::remove_file(&file) {
            return Outcome::Failed(format!("can't replace {}: {error}", file.display()));
        }
    }
    let have = std::fs::metadata(&part).map_or(0, |m| m.len());
    if have > fetch.bytes {
        // Longer than the file can be: not a part of it.
        let _ = std::fs::remove_file(&part);
    }
    if std::fs::metadata(&part).map_or(0, |m| m.len()) < fetch.bytes {
        match fetch_part(&part, fetch, stop, &progress) {
            Outcome::Done => {}
            other => return other,
        }
    }
    progress(fetch.bytes);
    let size = std::fs::metadata(&part).map_or(0, |m| m.len());
    let sum = if size == fetch.bytes { sha256_of(&part, Some(stop)).ok() } else { None };
    if sum.is_none() && stop.load(Ordering::SeqCst) {
        // Stopped while its sum was being worked out: the part is kept, and checked the next time.
        return Outcome::Stopped;
    }
    // Told to stop after the sum was worked out: the part is left as it is (a newer download may be writing to it).
    if stop.load(Ordering::SeqCst) {
        return Outcome::Stopped;
    }
    if sum.as_deref() != Some(fetch.sha256) {
        let _ = std::fs::remove_file(&part);
        return Outcome::Failed("what was downloaded isn't the model this version uses, so it was thrown away".into());
    }
    match std::fs::rename(&part, &file) {
        Ok(()) => {
            remember_verified(&file, stop);
            Outcome::Done
        }
        Err(error) => Outcome::Failed(format!("can't finish the download: {error}")),
    }
}

/// How many times a transfer that broke off is tried again before the download is given up (a flaky link resumes where it
/// stopped), as the Swift helper's own `download-model` did.
pub const MOST_DROPS: u32 = 20;

/// The wait after the `drops`-th break: 2, 4, 8 … seconds, a minute at most.
pub fn wait_after(drops: u32) -> Duration {
    Duration::from_secs((1u64 << drops.min(6)).min(60))
}

/// Waits `wait`, looking at `stop` every tenth of a second; false when it was set.
pub fn wait_unless_stopped(wait: Duration, stop: &AtomicBool) -> bool {
    let began = std::time::Instant::now();
    while began.elapsed() < wait {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(wait));
    }
    !stop.load(Ordering::SeqCst)
}

/// [`download`], and again after each break of the transfer, resuming what was fetched. A break counts against `MOST_DROPS`,
/// except no network (`Outcome::Offline`), which is waited out for as long as the app runs, and a server's `Retry-After`,
/// which sets a longer wait. `on_drop` is told why, for how long it waits and whether the cause is no network; `pause` does
/// the waiting and says false when a stop ended it.
pub fn download_retrying(
    folder: &Path, fetch: &Fetch<'_>, stop: &AtomicBool, progress: impl Fn(u64), on_drop: impl Fn(&str, Duration, bool),
    pause: impl Fn(Duration) -> bool,
) -> Outcome {
    retrying(|| download(folder, fetch, stop, &progress), on_drop, pause)
}

/// The loop of [`download_retrying`] over any step that gives an outcome (a test gives scripted ones).
fn retrying(
    mut step: impl FnMut() -> Outcome, on_drop: impl Fn(&str, Duration, bool), pause: impl Fn(Duration) -> bool,
) -> Outcome {
    let (mut drops, mut offline) = (0, 0);
    loop {
        let (why, wait, is_offline) = match step() {
            Outcome::Dropped(why) => {
                drops += 1;
                if drops > MOST_DROPS {
                    return Outcome::Failed(why);
                }
                (why, wait_after(drops), false)
            }
            Outcome::Throttled(why, asked) => {
                drops += 1;
                if drops > MOST_DROPS {
                    return Outcome::Failed(why);
                }
                (why, wait_after(drops).max(asked), false)
            }
            Outcome::Offline(why) => {
                // No limit: only the wait grows, to a minute. Its own count, so a break after the network is back starts short.
                offline += 1;
                (why, wait_after(offline), true)
            }
            other => return other,
        };
        on_drop(&why, wait, is_offline);
        if !pause(wait) {
            return Outcome::Stopped;
        }
    }
}

/// The turn to download. One transfer at a time, whichever model: two would share the person's connection and disk for hours
/// and each take twice as long to be of any use. Held until it is dropped.
pub struct Turn<'a>(&'a AtomicBool);

impl<'a> Turn<'a> {
    /// Waits for the turn (looking at `stop` every quarter second) and takes it. `waiting` is called once if it has to wait.
    /// None when `stop` was set first.
    pub fn take(busy: &'a AtomicBool, stop: &AtomicBool, waiting: impl FnOnce()) -> Option<Turn<'a>> {
        let mut waiting = Some(waiting);
        loop {
            if stop.load(Ordering::SeqCst) {
                return None;
            }
            if busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return Some(Turn(busy));
            }
            if let Some(waiting) = waiting.take() {
                waiting();
            }
            std::thread::sleep(POLL);
        }
    }
}

impl<'a> Turn<'a> {
    /// The turn if it comes free within `wait`, else None (for what must not wait for hours behind a download).
    pub fn take_within(busy: &'a AtomicBool, wait: Duration) -> Option<Turn<'a>> {
        let began = std::time::Instant::now();
        loop {
            if busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return Some(Turn(busy));
            }
            if began.elapsed() >= wait {
                return None;
            }
            std::thread::sleep(POLL.min(Duration::from_millis(50)));
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// A transfer the Swift helper left (`<name>.partial`, the same bytes from the start of the same file) becomes the part to
/// resume, when there is none: the checksum at the end says whether it was right.
fn adopt_partial(folder: &Path, file: &str) {
    let (partial, part) = (folder.join(format!("{file}.partial")), folder.join(format!("{file}.part")));
    if partial.is_file() && !part.exists() {
        let _ = std::fs::rename(&partial, &part);
    }
}

/// How long a connection may take to be made, how slow a transfer may be for how long before it is given up (1 kB a second
/// for 60 s: a dropped Wi-Fi, a portal that answers nothing), and the longest one download may take (6 hours: 1.3 GB at 60 kB
/// a second). Each ends curl, which says why, and the page shows it with a way to try again.
const CONNECT_SECONDS: &str = "20";
const SLOWEST_BYTES: &str = "1000";
const SLOWEST_SECONDS: &str = "60";
const LONGEST_SECONDS: &str = "21600";

/// curl's arguments for fetching `fetch` into `part`: no `.curlrc` of the person's (`--disable`, which must come first), https
/// only, the limits above, and resuming what is there.
fn curl_arguments(part: &Path, fetch: &Fetch<'_>) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    for arg in [
        "--disable", "--fail", "--location", "--silent", "--show-error", "--continue-at", "-",
        "--connect-timeout", CONNECT_SECONDS, "--speed-limit", SLOWEST_BYTES, "--speed-time", SLOWEST_SECONDS,
        "--max-time", LONGEST_SECONDS, "--write-out", "%{http_code}\n%header{retry-after}", "--proto", fetch.proto, "--proto-redir", fetch.proto, "--max-redirs", MAX_REDIRECTS,
    ] {
        args.push(arg.into());
    }
    // Longer than the file can be is not the file: a server that sends more is stopped (a little over the pinned size).
    args.push("--max-filesize".into());
    args.push((fetch.bytes + MAX_FILESIZE_MARGIN).to_string().into());
    args.push("--output".into());
    args.push(part.into());
    args.push(fetch.url.into());
    args
}

/// What curl may be sent over the pinned size before it stops (the size announced for a resumed range is never more than
/// the file's).
const MAX_FILESIZE_MARGIN: u64 = 1 << 20;

/// The status and `Retry-After` curl printed (`--write-out`): `"429\n120"`. Anything unreadable is 0 and none (an older curl
/// prints the unknown `%header` as it is).
fn written_out(text: &str) -> (u16, Option<u64>) {
    let mut lines = text.lines();
    let http = lines.next().and_then(|line| line.trim().parse().ok()).unwrap_or(0);
    let retry_after = lines.next().and_then(|line| line.trim().parse().ok());
    (http, retry_after)
}

/// Where the process id of the curl fetching `part` is kept, so that a curl left behind by a program that was killed can be
/// found and ended before another starts on the same part (two writers would interleave it).
fn pid_file(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_owned();
    name.push(".pid");
    PathBuf::from(name)
}

/// Ends the curl a dead program left writing `part`, if it is still there: the process of the recorded id, and only when it
/// is a curl with this part's name in its command line (a number that was given to another process since is left alone).
#[cfg(unix)]
pub fn end_orphan(part: &Path) {
    let file = pid_file(part);
    let Some(pid) = std::fs::read_to_string(&file).ok().and_then(|text| text.trim().parse::<u32>().ok()) else {
        let _ = std::fs::remove_file(&file);
        return;
    };
    let command = |pid: u32| -> String {
        Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    let name = part.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ours = |text: &str| text.contains("curl") && text.contains(&name);
    if ours(&command(pid)) {
        let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
        for _ in 0..20 {
            if !ours(&command(pid)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = std::fs::remove_file(&file);
}

#[cfg(not(unix))]
pub fn end_orphan(part: &Path) {
    let _ = std::fs::remove_file(pid_file(part));
}

/// Runs curl until it ends or `stop` is set (curl is then killed and waited for, so none is left behind). `Done` means it
/// ended well, not that the file is checked.
fn fetch_part(part: &Path, fetch: &Fetch<'_>, stop: &AtomicBool, progress: &impl Fn(u64)) -> Outcome {
    end_orphan(part);
    let before = std::fs::metadata(part).map_or(0, |m| m.len());
    let mut command = Command::new("curl");
    command.args(curl_arguments(part, fetch)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Outcome::Failed(format!("can't start curl to download the model: {error}")),
    };
    let pids = pid_file(part);
    let _ = std::fs::write(&pids, child.id().to_string());
    let outcome = loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            break Outcome::Stopped;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut message = String::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr.take(2000).read_to_string(&mut message);
                }
                if status.success() {
                    break Outcome::Done;
                }
                let mut written = String::new();
                if let Some(stdout) = child.stdout.take() {
                    let _ = stdout.take(200).read_to_string(&mut written);
                }
                let (http, retry_after) = written_out(&written);
                let first = message.lines().next().unwrap_or("").trim();
                let why = if first.is_empty() { "the download stopped".to_string() } else { format!("the download stopped: {first}") };
                let grew = std::fs::metadata(part).map_or(0, |m| m.len()) > before;
                break classify(status.code(), http, retry_after, grew, why);
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Outcome::Failed(format!("can't follow the download: {error}"));
            }
        }
        progress(std::fs::metadata(part).map_or(0, |m| m.len()));
        std::thread::sleep(POLL);
    };
    let _ = std::fs::remove_file(&pids);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_id_finds_its_own_pin() {
        for pin in &TABLE {
            assert_eq!(super::pin(pin.id).file, pin.file);
        }
        assert_eq!(TABLE.len(), 3);
    }

    /// A scratch folder under the system's temporary folder, removed when the test ends.
    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Scratch {
        let folder = std::env::temp_dir().join(format!("search-anything-purpose-model-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Scratch(folder)
    }

    /// The tests that use the process-wide record of checked files take turns, or one's answer is written over by another's.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn take_turn() -> std::sync::MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The SHA-256 of "abc": a known answer.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// The name a test's model has in its folder.
    const FILE: &str = "model.gguf";

    fn fetch<'a>(url: &'a str, bytes: u64, sha256: &'a str) -> Fetch<'a> {
        Fetch { file: FILE, url, proto: "=file", bytes, sha256 }
    }

    /// A string literal after `label:` in Swift source, and a number after it.
    fn swift_text(source: &str, after: &str, label: &str) -> String {
        let from = source.find(after).unwrap_or_else(|| panic!("{after} not in ModelFiles.swift"));
        let tail = &source[from..];
        let at = tail.find(label).unwrap_or_else(|| panic!("{label} not after {after}")) + label.len();
        let tail = tail[at..].trim_start();
        let tail = tail.strip_prefix('"').unwrap_or_else(|| panic!("no text after {label}"));
        tail[..tail.find('"').unwrap()].to_string()
    }

    fn swift_number(source: &str, after: &str, label: &str) -> u64 {
        let from = source.find(after).unwrap();
        let tail = &source[from..];
        let at = tail.find(label).unwrap() + label.len();
        tail[at..].trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '_').filter(|c| *c != '_').collect::<String>().parse().unwrap()
    }

    /// The two search halves are the Swift helper's own pins: the same name, size, SHA-256 and address, read from its source,
    /// so the two can't drift (the Mac app still downloads with Swift's).
    #[test]
    fn the_search_halves_are_pinned_exactly_as_the_swift_source_pins_them() {
        let swift = include_str!("../../../Sources/DigUpKit/ModelFiles.swift");
        let repository = swift_text(swift, "public static let repository", "=");
        let revision = swift_text(swift, "public static let revision", "=");
        for (id, swift_name) in [(Id::Text, "public static let text"), (Id::Media, "public static let media")] {
            let pin = pin(id);
            assert_eq!(pin.file, swift_text(swift, swift_name, "name:"), "{id:?} name");
            assert_eq!(pin.bytes, swift_number(swift, swift_name, "bytes:"), "{id:?} bytes");
            assert_eq!(pin.sha256, swift_text(swift, swift_name, "sha256:"), "{id:?} sha256");
            assert_eq!(pin.url(), format!("https://huggingface.co/{repository}/resolve/{revision}/{}", pin.file), "{id:?} address");
        }
    }

    /// The descriptions' model keeps the pin it had in `purpose_model.rs`.
    #[test]
    fn the_descriptions_model_keeps_its_pin() {
        let pin = purpose();
        assert_eq!(
            pin.url(),
            "https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/f6d5376be1edb4d416d56da11e5397a961aca8ae/Qwen3.5-2B-Q4_K_M.gguf"
        );
        assert_eq!((pin.file, pin.bytes), ("Qwen3.5-2B-Q4_K_M.gguf", 1_280_835_840));
        assert_eq!(pin.sha256, "aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223");
    }

    #[test]
    fn every_pin_has_a_whole_sum_a_unique_name_and_a_size_that_is_shown() {
        for (at, pin) in TABLE.iter().enumerate() {
            assert_eq!(pin.sha256.len(), 64, "{}", pin.file);
            assert!(pin.sha256.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)), "{}: lowercase hex", pin.file);
            assert!(pin.url().starts_with("https://huggingface.co/"), "{}", pin.file);
            assert!(!pin.title.is_empty() && !pin.enables.is_empty() && !pin.size_shown.is_empty(), "{}", pin.file);
            assert_eq!(TABLE.iter().filter(|other| other.file == pin.file).count(), 1, "{} twice", pin.file);
            assert_eq!(Id::from_key(pin.id.key()), Some(pin.id));
            assert_eq!(TABLE.iter().position(|other| other.id == pin.id), Some(at), "one row each");
        }
    }

    /// The size on the page is the file's size, rounded the way the page's other numbers are.
    #[test]
    fn the_size_shown_is_the_size_of_the_file() {
        for pin in &TABLE {
            let megabytes = pin.bytes as f64 / 1e6;
            let shown = if megabytes >= 1000.0 { format!("{:.1} GB", megabytes / 1000.0) } else { format!("{megabytes:.0} MB") };
            assert_eq!(pin.size_shown, shown, "{}", pin.file);
        }
    }

    #[test]
    fn a_checksum_is_the_sha256_of_the_bytes() {
        let folder = temp("sum");
        std::fs::write(folder.join("x"), b"abc").unwrap();
        assert_eq!(sha256_of(&folder.join("x"), None).unwrap(), ABC);
    }

    #[test]
    fn a_file_with_the_right_size_and_sum_gets_its_name_and_nothing_is_left_behind() {
        let _turn = take_turn();
        let (source, folder) = (temp("ok-src"), temp("ok-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        let url = format!("file://{}", source.join("m").display());
        let seen = std::sync::Mutex::new(Vec::new());
        let stop = AtomicBool::new(false);
        let outcome = download(&folder, &fetch(&url, 3, ABC), &stop, |n| seen.lock().unwrap().push(n));
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), b"abc");
        assert!(!folder.join(format!("{FILE}.part")).exists());
        assert_eq!(seen.lock().unwrap().last(), Some(&3));
    }

    #[test]
    fn a_folder_that_does_not_exist_yet_is_made_for_the_first_download() {
        let _turn = take_turn();
        let (source, base) = (temp("mk-src"), temp("mk-base"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        let folder = base.join("never").join("made");
        let url = format!("file://{}", source.join("m").display());
        assert_eq!(download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), b"abc");
    }

    #[test]
    fn bytes_that_are_not_the_expected_ones_never_get_the_name_and_are_thrown_away() {
        let (source, folder) = (temp("bad-src"), temp("bad-to"));
        std::fs::write(source.join("m"), b"abd").unwrap();
        let url = format!("file://{}", source.join("m").display());
        let outcome = download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {});
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(!folder.join(FILE).exists());
        assert!(!folder.join(format!("{FILE}.part")).exists());
    }

    #[test]
    fn a_part_that_is_there_is_resumed_and_a_whole_one_is_only_checked() {
        let _turn = take_turn();
        let (source, folder) = (temp("resume-src"), temp("resume-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        std::fs::write(folder.join(format!("{FILE}.part")), b"ab").unwrap();
        let url = format!("file://{}", source.join("m").display());
        assert_eq!(download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), b"abc");
        // The part is whole already: no transfer is started (the address is not even valid).
        let folder = temp("whole-to");
        std::fs::write(folder.join(format!("{FILE}.part")), b"abc").unwrap();
        assert_eq!(download(&folder, &fetch("file:///no/such", 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
    }

    #[test]
    fn a_transfer_that_fails_keeps_what_it_has_and_says_so() {
        let folder = temp("fail-to");
        let outcome = download(&folder, &fetch("file:///no/such/file", 3, ABC), &AtomicBool::new(false), |_| {});
        assert!(matches!(outcome, Outcome::Dropped(ref why) if why.contains("stopped")), "{outcome:?}");
        assert!(!folder.join(FILE).exists());
    }

    #[test]
    fn an_address_that_is_not_https_is_refused_by_the_real_fetch() {
        let (source, folder) = (temp("proto-src"), temp("proto-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        let url = format!("file://{}", source.join("m").display());
        let pinned = Fetch { file: FILE, url: &url, proto: "=https", bytes: 3, sha256: ABC };
        let outcome = download(&folder, &pinned, &AtomicBool::new(false), |_| {});
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(!folder.join(FILE).exists());
    }

    #[test]
    fn a_stop_ends_the_transfer_and_keeps_the_part() {
        let folder = temp("stop-to");
        let stop = AtomicBool::new(true);
        // A address nobody answers: curl would wait; the stop flag is looked at first.
        let outcome = download(&folder, &fetch("file:///no/such/file", 3, ABC), &stop, |_| {});
        assert_eq!(outcome, Outcome::Stopped);
    }

    #[test]
    fn present_is_a_file_of_the_right_size() {
        let folder = temp("present");
        let pin = pin(Id::Purpose);
        assert!(present(&folder, pin).is_none());
        std::fs::write(folder.join(pin.file), b"short").unwrap();
        assert!(present(&folder, pin).is_none(), "wrong size");
    }

    #[test]
    fn curl_is_told_to_ignore_the_persons_curlrc_and_to_give_up_on_a_stalled_transfer() {
        let args: Vec<String> = curl_arguments(Path::new("/m/part"), &fetch("https://x/y", 3, ABC))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "--disable", "first, or curl reads ~/.curlrc before it sees it");
        for flag in ["--connect-timeout", "--speed-limit", "--speed-time", "--max-time"] {
            assert!(args.iter().any(|a| a == flag), "{flag} in {args:?}");
        }
    }

    #[cfg(unix)]
    fn alive(pid: u32) -> bool {
        Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// A pipe nobody writes to: curl opening it waits for ever, as a connection that has stalled does.
    #[cfg(unix)]
    fn silent_pipe(folder: &Path) -> String {
        let pipe = folder.join("silent");
        assert!(Command::new("/usr/bin/mkfifo").arg(&pipe).status().unwrap().success());
        format!("file://{}", pipe.display())
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_kills_curl_and_waits_for_it_so_none_is_left_behind() {
        let (source, folder) = (temp("kill-src"), temp("kill-to"));
        let url = silent_pipe(&source);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let later = stop.clone();
        let pid_seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let watching = pid_seen.clone();
        let pids = pid_file(&folder.join(format!("{FILE}.part")));
        let stopper = std::thread::spawn(move || {
            for _ in 0..100 {
                if let Some(pid) = std::fs::read_to_string(&pids).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
                    *watching.lock().unwrap() = Some(pid);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            later.store(true, Ordering::SeqCst);
        });
        let outcome = download(&folder, &fetch(&url, 3, ABC), &stop, |_| {});
        stopper.join().unwrap();
        assert_eq!(outcome, Outcome::Stopped);
        let pid = pid_seen.lock().unwrap().expect("curl was started and its id written");
        assert!(!alive(pid), "curl {pid} still runs");
        assert!(!pid_file(&folder.join(format!("{FILE}.part"))).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_curl_left_behind_on_the_part_is_ended_before_another_starts() {
        let (source, folder) = (temp("orphan-src"), temp("orphan-to"));
        let part = folder.join(format!("{FILE}.part"));
        // An orphan: a curl on this part's name that waits on a pipe.
        let url = silent_pipe(&source);
        let orphan = Command::new("curl")
            .args(["--disable", "--proto", "=file", "--output"])
            .arg(&part)
            .arg(&url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = orphan.id();
        std::fs::write(pid_file(&part), pid.to_string()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(alive(pid));
        end_orphan(&part);
        let mut orphan = orphan;
        let _ = orphan.wait(); // reaped here: a child that ended stays known to the system until it is
        assert!(!alive(pid));
        assert!(!pid_file(&part).exists());
    }

    #[test]
    fn a_stranger_with_a_recorded_number_is_left_alone() {
        let folder = temp("stranger");
        let part = folder.join(format!("{FILE}.part"));
        let mut other = Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(pid_file(&part), other.id().to_string()).unwrap();
        end_orphan(&part);
        assert!(other.try_wait().unwrap().is_none(), "a process that is not curl on this part was ended");
        let _ = other.kill();
        let _ = other.wait();
    }

    #[test]
    fn a_stop_while_the_sum_is_being_worked_out_keeps_the_part() {
        let (source, folder) = (temp("hash-src"), temp("hash-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        std::fs::write(folder.join(format!("{FILE}.part")), b"abc").unwrap();
        let outcome = download(&folder, &fetch("file:///unused", 3, ABC), &AtomicBool::new(true), |_| {});
        assert_eq!(outcome, Outcome::Stopped);
        assert!(folder.join(format!("{FILE}.part")).exists());
    }

    #[test]
    fn a_file_is_checked_once_and_again_when_it_changes() {
        let _turn = take_turn();
        let folder = temp("verified");
        let file = folder.join("m");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(verified_as(&file, ABC, None), Some(file.to_path_buf()));
        // The same file asked again: the answer is the remembered one, whatever sum is asked for.
        assert_eq!(verified_as(&file, "not the sum", None), Some(file.to_path_buf()));
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&file, b"abd").unwrap();
        assert_eq!(verified_as(&file, ABC, None), None, "changed, so looked at again");
    }

    #[test]
    fn a_stop_while_a_file_is_checked_gives_up_and_the_file_is_not_called_bad() {
        let _turn = take_turn();
        let folder = temp("verified-stop");
        let file = folder.join("m");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(verified_as(&file, ABC, Some(&AtomicBool::new(true))), None);
        assert_eq!(verified_as(&file, ABC, Some(&AtomicBool::new(false))), Some(file.to_path_buf()));
    }

    #[test]
    fn a_just_downloaded_file_is_not_read_again_to_be_verified() {
        let _turn = take_turn();
        let (source, folder) = (temp("once-src"), temp("once-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        let url = format!("file://{}", source.join("m").display());
        let before = HASHED.with(std::cell::Cell::get);
        assert_eq!(download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
        let after_download = HASHED.with(std::cell::Cell::get);
        assert_eq!(after_download - before, 1, "the download checks the part once");
        assert_eq!(verified_as(&folder.join(FILE), ABC, None), Some(folder.join(FILE)));
        assert_eq!(HASHED.with(std::cell::Cell::get), after_download, "and the verified file is not hashed a second time");
    }

    #[test]
    fn a_stop_during_the_check_of_a_whole_model_leaves_the_model_alone() {
        let _turn = take_turn();
        let folder = temp("whole-stop");
        std::fs::write(folder.join(FILE), b"abc").unwrap();
        let outcome = download(&folder, &fetch("file:///unused", 3, ABC), &AtomicBool::new(true), |_| {});
        assert_eq!(outcome, Outcome::Stopped);
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), b"abc", "a whole model was thrown away on a stop");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_neither_deleted_nor_called_bad() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = take_turn();
        let folder = temp("unreadable");
        let file = folder.join(FILE);
        std::fs::write(&file, b"abc").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A process that can read anyway (root) can't show this.
        if std::fs::File::open(&file).is_ok() {
            return;
        }
        let known = std::sync::Mutex::new(Vec::new());
        let checked = check_in(&known, &file, ABC, None);
        let outcome = download(&folder, &fetch("file:///unused", 3, ABC), &AtomicBool::new(false), |_| {});
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(checked, Check::Unreadable(_)), "{checked:?}");
        assert!(known.lock().unwrap().is_empty(), "an unreadable file was remembered as bad");
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"abc", "a file that could not be read was thrown away");
    }

    #[test]
    fn a_whole_size_file_that_is_not_the_model_is_still_replaced() {
        let _turn = take_turn();
        let (source, folder) = (temp("replace-src"), temp("replace-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        std::fs::write(folder.join(FILE), b"xyz").unwrap();
        let url = format!("file://{}", source.join("m").display());
        assert_eq!(download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), b"abc");
    }

    #[test]
    fn a_wait_for_the_check_lock_hears_a_stop() {
        let folder = temp("lock-stop");
        let file = folder.join("m");
        std::fs::write(&file, b"abc").unwrap();
        let known = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let held = known.clone();
        // Another check holds the lock (a 1.3 GB file being read) for a while.
        let holder = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            std::thread::sleep(Duration::from_millis(1500));
        });
        std::thread::sleep(Duration::from_millis(100));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let later = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            later.store(true, Ordering::SeqCst);
        });
        let began = std::time::Instant::now();
        assert_eq!(verified_in(&known, &file, ABC, Some(&stop)), None);
        let waited = began.elapsed();
        holder.join().unwrap();
        assert!(waited < Duration::from_millis(1000), "waited {waited:?} for the lock after the stop");
    }

    /// How long a stop takes to be heard while a big file is being checked: `cargo test --release measure_stop -- --ignored
    /// --nocapture`. A 512 MB file, the stop set 100 ms in.
    #[test]
    #[ignore = "a measurement; writes 512 MB"]
    fn measure_stop_latency_of_the_check() {
        let folder = temp("measure-stop");
        let file = folder.join("big");
        std::fs::write(&file, vec![7u8; 512 << 20]).unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let later = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            later.store(true, Ordering::SeqCst);
        });
        let began = std::time::Instant::now();
        let outcome = sha256_of(&file, Some(&stop));
        println!("stopped at {:?} after the flag was set at 100 ms: {outcome:?}", began.elapsed());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn the_wait_between_tries_doubles_to_a_minute() {
        let waits: Vec<u64> = (1..=8).map(|drops| wait_after(drops).as_secs()).collect();
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn a_transfer_that_keeps_breaking_is_tried_again_and_then_given_up_with_the_reason() {
        let folder = temp("retry-fail");
        let (told, paused) = (std::sync::Mutex::new(0u32), std::sync::Mutex::new(Vec::new()));
        let outcome = download_retrying(
            &folder, &fetch("file:///no/such/file", 3, ABC), &AtomicBool::new(false), |_| {},
            |why, _, _| {
                assert!(why.contains("stopped"), "{why}");
                *told.lock().unwrap() += 1;
            },
            |wait| {
                paused.lock().unwrap().push(wait);
                true
            },
        );
        assert!(matches!(outcome, Outcome::Failed(ref why) if why.contains("stopped")), "{outcome:?}");
        assert_eq!(*told.lock().unwrap(), MOST_DROPS);
        assert_eq!(paused.lock().unwrap().len(), MOST_DROPS as usize);
    }

    fn why() -> String {
        "the download stopped".to_string()
    }

    #[test]
    fn an_http_answer_that_retrying_cannot_change_is_permanent() {
        for http in [400, 401, 403, 404, 410] {
            assert_eq!(classify(Some(22), http, None, false, why()), Outcome::Failed(why()), "{http}");
        }
        assert_eq!(classify(Some(3), 0, None, false, why()), Outcome::Failed(why()));
        assert_eq!(classify(Some(1), 0, None, false, why()), Outcome::Failed(why()));
    }

    #[test]
    fn a_server_that_is_busy_or_broken_is_tried_again_not_given_up_on() {
        for http in [408, 500, 502, 503, 504] {
            assert_eq!(classify(Some(22), http, None, false, why()), Outcome::Dropped(why()), "{http}");
        }
        assert_eq!(classify(Some(56), 0, None, false, why()), Outcome::Dropped(why()), "a reset");
        assert_eq!(classify(Some(35), 0, None, false, why()), Outcome::Dropped(why()), "a TLS failure counts against the limit");
    }

    #[test]
    fn too_many_requests_waits_as_long_as_the_server_asks_up_to_five_minutes() {
        assert_eq!(classify(Some(22), 429, Some(120), false, why()), Outcome::Throttled(why(), Duration::from_secs(120)));
        assert_eq!(classify(Some(22), 429, Some(86_400), false, why()), Outcome::Throttled(why(), MOST_RETRY_AFTER));
        assert_eq!(classify(Some(22), 429, None, false, why()), Outcome::Throttled(why(), Duration::ZERO));
        assert_eq!(classify(Some(22), 503, Some(30), false, why()), Outcome::Throttled(why(), Duration::from_secs(30)));
        assert_eq!(MOST_RETRY_AFTER, Duration::from_secs(300));
    }

    fn small_pin() -> Pin {
        Pin {
            id: Id::Purpose,
            file: "model.gguf",
            repository: "x/y",
            revision: "r",
            bytes: 3,
            sha256: ABC,
            title: "t",
            enables: "e",
            size_shown: "3 B",
            requires: None,
        }
    }

    fn adopted_with(theirs_bytes: &[u8], link: impl Fn(&Path, &Path) -> std::io::Result<()>) -> (Adopted, Scratch, Scratch) {
        let (theirs, own) = (temp("adopt-theirs"), temp("adopt-own"));
        std::fs::write(theirs.join("model.gguf"), theirs_bytes).unwrap();
        let result = adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &|| true, link);
        (result, theirs, own)
    }

    #[test]
    fn a_model_in_another_programs_folder_is_linked_into_ours_and_theirs_is_not_touched() {
        let _turn = take_turn();
        let (result, theirs, own) = adopted_with(b"abc", |from, to| std::fs::hard_link(from, to));
        assert_eq!(result, Adopted::Linked);
        assert_eq!(std::fs::read(own.join("model.gguf")).unwrap(), b"abc");
        assert_eq!(std::fs::read(theirs.join("model.gguf")).unwrap(), b"abc");
        let names: Vec<_> = std::fs::read_dir(&theirs.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "nothing was added there");
    }

    #[test]
    fn when_a_link_cannot_be_made_it_is_copied_checked_again_and_theirs_is_not_touched() {
        let _turn = take_turn();
        let (theirs, own) = (temp("adopt-copy-theirs"), temp("adopt-copy-own"));
        std::fs::write(theirs.join("model.gguf"), b"abc").unwrap();
        let before = std::fs::metadata(theirs.join("model.gguf")).unwrap().modified().unwrap();
        let result = adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &|| true, |_, _| Err(std::io::Error::other("another volume")));
        assert_eq!(result, Adopted::Copied);
        assert_eq!(std::fs::read(own.join("model.gguf")).unwrap(), b"abc");
        assert!(!own.join("model.gguf.adopt").exists());
        assert_eq!(std::fs::metadata(theirs.join("model.gguf")).unwrap().modified().unwrap(), before, "their file is as it was");
        assert_eq!(std::fs::read(theirs.join("model.gguf")).unwrap(), b"abc");
        assert_eq!(std::fs::read_dir(&theirs.0).unwrap().count(), 1);
    }

    #[test]
    fn a_corrupt_model_in_another_programs_folder_is_not_taken_and_nothing_is_written_there() {
        let _turn = take_turn();
        let (result, theirs, own) = adopted_with(b"abd", |from, to| std::fs::hard_link(from, to));
        assert_eq!(result, Adopted::NotTheModel);
        assert_eq!(std::fs::read_dir(&own.0).unwrap().count(), 0);
        assert_eq!(std::fs::read(theirs.join("model.gguf")).unwrap(), b"abd");
        assert_eq!(std::fs::read_dir(&theirs.0).unwrap().count(), 1);
    }

    /// A pin of the table's shape that a file of `bytes` is the model of.
    fn small_pin_named(id: Id, file: &'static str, bytes: u64, sha256: &'static str) -> Pin {
        Pin { id, file, bytes, sha256, ..small_pin() }
    }

    /// Two small stand-ins for the search halves, and a DigUp-like folder holding both (their sums: sha256 of "abc" and "abd").
    fn halves() -> (Pin, Pin) {
        (small_pin_named(Id::Text, "text.gguf", 3, ABC), small_pin_named(Id::Media, "media.gguf", 3, ABC))
    }

    fn mtimes(folder: &Path) -> Vec<(std::ffi::OsString, std::time::SystemTime, Vec<u8>)> {
        let mut all: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), e.metadata().unwrap().modified().unwrap(), std::fs::read(e.path()).unwrap())
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn both_search_halves_are_linked_into_ours_and_theirs_stay_byte_identical_with_the_same_mtime() {
        let _turn = take_turn();
        let (theirs, own) = (temp("all-link-theirs"), temp("all-link-own"));
        let (text, media) = halves();
        std::fs::write(theirs.join("text.gguf"), b"abc").unwrap();
        std::fs::write(theirs.join("media.gguf"), b"abc").unwrap();
        let before = mtimes(&theirs);
        let done = take_from(&theirs, &own, &[&text, &media], &AtomicBool::new(false), |_| true, |from, to| std::fs::hard_link(from, to));
        assert_eq!(done, vec![(Id::Text, Adopted::Linked), (Id::Media, Adopted::Linked)]);
        assert_eq!(std::fs::read(own.join("text.gguf")).unwrap(), b"abc");
        assert_eq!(std::fs::read(own.join("media.gguf")).unwrap(), b"abc");
        assert_eq!(mtimes(&theirs), before);
    }

    #[test]
    fn both_search_halves_are_copied_when_linking_fails_and_theirs_stay_byte_identical_with_the_same_mtime() {
        let _turn = take_turn();
        let (theirs, own) = (temp("all-copy-theirs"), temp("all-copy-own"));
        let (text, media) = halves();
        std::fs::write(theirs.join("text.gguf"), b"abc").unwrap();
        std::fs::write(theirs.join("media.gguf"), b"abc").unwrap();
        let before = mtimes(&theirs);
        let done = take_from(&theirs, &own, &[&text, &media], &AtomicBool::new(false), |_| true, |_, _| Err(std::io::Error::other("another volume")));
        assert_eq!(done, vec![(Id::Text, Adopted::Copied), (Id::Media, Adopted::Copied)]);
        assert_eq!(std::fs::read(own.join("media.gguf")).unwrap(), b"abc");
        assert_eq!(mtimes(&theirs), before);
        assert_eq!(std::fs::read_dir(&own.0).unwrap().count(), 2, "no `.adopt` copy is left");
    }

    #[test]
    fn a_corrupt_half_is_not_adopted_and_the_other_still_is() {
        let _turn = take_turn();
        let (theirs, own) = (temp("all-bad-theirs"), temp("all-bad-own"));
        let (text, media) = halves();
        std::fs::write(theirs.join("text.gguf"), b"abd").unwrap();
        std::fs::write(theirs.join("media.gguf"), b"abc").unwrap();
        let done = take_from(&theirs, &own, &[&text, &media], &AtomicBool::new(false), |_| true, |from, to| std::fs::hard_link(from, to));
        assert_eq!(done, vec![(Id::Text, Adopted::NotTheModel), (Id::Media, Adopted::Linked)]);
        assert!(present(&own, &text).is_none(), "so the shell downloads it");
        assert!(present(&own, &media).is_some());
    }

    #[test]
    fn the_start_up_sequence_takes_both_halves_removes_a_leftover_copy_and_leaves_theirs_and_our_other_files_alone() {
        let _turn = take_turn();
        let (theirs, own) = (temp("seq-theirs"), temp("seq-own"));
        let (text, media) = halves();
        std::fs::write(theirs.join("text.gguf"), b"abc").unwrap();
        std::fs::write(theirs.join("media.gguf"), b"abc").unwrap();
        std::fs::write(theirs.join("text.gguf.adopt"), b"theirs").unwrap();
        // What a cut-short adoption left in ours, and files beside it that are not its.
        std::fs::write(own.join("text.gguf.adopt"), b"half").unwrap();
        std::fs::write(own.join("media.gguf.adopt"), b"half").unwrap();
        std::fs::write(own.join("settings-note.txt"), b"keep").unwrap();
        std::fs::write(own.join("other.gguf.part"), b"keep").unwrap();
        let before = mtimes(&theirs);
        let done = take_from(&theirs, &own, &[&text, &media], &AtomicBool::new(false), |_| true, |from, to| std::fs::hard_link(from, to));
        assert!(any_taken(&done), "so the shell applies the models and asks for the downloads again");
        assert_eq!(std::fs::read(own.join("text.gguf")).unwrap(), b"abc");
        assert_eq!(std::fs::read(own.join("media.gguf")).unwrap(), b"abc");
        assert!(!own.join("text.gguf.adopt").exists() && !own.join("media.gguf.adopt").exists(), "leftovers are gone");
        assert_eq!(std::fs::read(own.join("settings-note.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read(own.join("other.gguf.part")).unwrap(), b"keep");
        assert_eq!(mtimes(&theirs), before, "theirs (their own `.adopt` file too) are as they were");
    }

    #[test]
    fn nothing_taken_means_nothing_to_apply() {
        let _turn = take_turn();
        let (theirs, own) = (temp("none-theirs"), temp("none-own"));
        let (text, _) = halves();
        let done = take_from(&theirs, &own, &[&text], &AtomicBool::new(false), |_| true, |from, to| std::fs::hard_link(from, to));
        assert_eq!(done, vec![(Id::Text, Adopted::Nothing)]);
        assert!(!any_taken(&done));
    }

    #[test]
    fn a_model_switched_off_while_its_file_is_being_checked_is_not_taken() {
        let _turn = take_turn();
        let (theirs, own) = (temp("off-theirs"), temp("off-own"));
        std::fs::write(theirs.join("model.gguf"), b"abc").unwrap();
        // Wanted when the check begins, not any more when it is done.
        let asked = std::cell::Cell::new(0);
        let still = || {
            asked.set(asked.get() + 1);
            asked.get() < 2
        };
        let result = adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &still, |from, to| std::fs::hard_link(from, to));
        assert_eq!(result, Adopted::Nothing);
        assert_eq!(std::fs::read_dir(&own.0).unwrap().count(), 0);
        // And one switched off from the start is not even checked.
        let (theirs, own) = (temp("off2-theirs"), temp("off2-own"));
        std::fs::write(theirs.join("model.gguf"), b"abc").unwrap();
        assert_eq!(adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &|| false, |_, _| unreachable!()), Adopted::Nothing);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_theirs_is_not_taken() {
        let _turn = take_turn();
        let (theirs, own, elsewhere) = (temp("sym-theirs"), temp("sym-own"), temp("sym-elsewhere"));
        std::fs::write(elsewhere.join("real.gguf"), b"abc").unwrap();
        std::os::unix::fs::symlink(elsewhere.join("real.gguf"), theirs.join("model.gguf")).unwrap();
        let result = adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &|| true, |from, to| std::fs::hard_link(from, to));
        assert!(matches!(result, Adopted::Failed(_)), "{result:?}");
        assert_eq!(std::fs::read_dir(&own.0).unwrap().count(), 0);
    }

    #[test]
    fn a_model_that_was_taken_is_not_read_again_to_be_checked() {
        let _turn = take_turn();
        let (theirs, own) = (temp("known-theirs"), temp("known-own"));
        std::fs::write(theirs.join("model.gguf"), b"abc").unwrap();
        let pin = small_pin();
        assert_eq!(adopt_from(&theirs, &own, &pin, &AtomicBool::new(false), &|| true, |from, to| std::fs::hard_link(from, to)), Adopted::Linked);
        let hashed = HASHED.with(std::cell::Cell::get);
        assert!(verified_unless_stopped(&own, &pin, &AtomicBool::new(false)).is_some());
        assert_eq!(HASHED.with(std::cell::Cell::get), hashed, "its sum was already known");
    }

    #[test]
    fn a_copy_that_is_told_to_stop_stops_between_pieces_and_leaves_nothing() {
        let (from, to) = (temp("stopcopy-from"), temp("stopcopy-to"));
        std::fs::write(from.join("m"), b"abc").unwrap();
        let stopped = copy_stoppable(&from.join("m"), &to.join("m.adopt"), &AtomicBool::new(true));
        assert_eq!(stopped.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        copy_stoppable(&from.join("m"), &to.join("m.adopt"), &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read(to.join("m.adopt")).unwrap(), b"abc");
    }

    #[test]
    fn deleting_our_link_leaves_the_file_in_theirs() {
        let _turn = take_turn();
        let (theirs, own) = (temp("all-del-theirs"), temp("all-del-own"));
        let (text, _) = halves();
        std::fs::write(theirs.join("text.gguf"), b"abc").unwrap();
        assert_eq!(take_from(&theirs, &own, &[&text], &AtomicBool::new(false), |_| true, |from, to| std::fs::hard_link(from, to))[0].1, Adopted::Linked);
        std::fs::remove_file(own.join("text.gguf")).unwrap();
        assert_eq!(std::fs::read(theirs.join("text.gguf")).unwrap(), b"abc");
    }

    #[test]
    fn a_model_we_already_have_is_left_alone() {
        let _turn = take_turn();
        let (theirs, own) = (temp("adopt-have-theirs"), temp("adopt-have-own"));
        std::fs::write(theirs.join("model.gguf"), b"abc").unwrap();
        std::fs::write(own.join("model.gguf"), b"xyz").unwrap();
        assert_eq!(adopt_from(&theirs, &own, &small_pin(), &AtomicBool::new(false), &|| true, |_, _| unreachable!()), Adopted::Nothing);
        assert_eq!(std::fs::read(own.join("model.gguf")).unwrap(), b"xyz");
    }

    #[test]
    fn no_network_is_its_own_kind() {
        for code in [6, 7, 28] {
            assert_eq!(classify(Some(code), 0, None, false, why()), Outcome::Offline(why()), "{code}");
        }
        // A timeout after bytes arrived (a stall, the longest time) is a break like the others, counted against the limit.
        assert_eq!(classify(Some(28), 0, None, true, why()), Outcome::Dropped(why()));
        assert_eq!(classify(Some(6), 0, None, true, why()), Outcome::Offline(why()), "no name found is no network whatever came before");
        assert_eq!(classify(Some(0), 200, None, false, why()), Outcome::Done);
    }

    #[test]
    fn what_curl_wrote_out_is_read_and_what_it_could_not_say_is_nothing() {
        assert_eq!(written_out("429\n120"), (429, Some(120)));
        assert_eq!(written_out("404\n"), (404, None));
        assert_eq!(written_out("503\n%header{retry-after}"), (503, None), "an older curl");
        assert_eq!(written_out("503\nWed, 21 Oct 2026 07:28:00 GMT"), (503, None), "a date is not waited for");
        assert_eq!(written_out(""), (0, None));
    }

    #[test]
    fn the_curl_arguments_carry_the_status_and_a_size_limit_over_the_pinned_size() {
        let args: Vec<String> = curl_arguments(Path::new("/m/f.part"), &fetch("https://x/f", 1000, ABC))
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|arg| arg == "--max-filesize").unwrap();
        assert_eq!(args[at + 1], (1000 + MAX_FILESIZE_MARGIN).to_string());
        assert!(args.iter().any(|arg| arg.contains("%{http_code}")));
        let output = args.iter().position(|arg| arg == "--output").unwrap();
        assert_eq!(args[output + 1], "/m/f.part", "the part follows --output");
    }

    #[test]
    fn no_network_is_waited_out_with_no_count_limit_and_says_so() {
        let mut script = (0..(MOST_DROPS * 3)).map(|_| Outcome::Offline("couldn't resolve host".into())).collect::<Vec<_>>();
        script.push(Outcome::Done);
        let mut script = script.into_iter();
        let (told, waits) = (std::sync::Mutex::new(Vec::new()), std::sync::Mutex::new(Vec::new()));
        let outcome = retrying(
            || script.next().unwrap(),
            |_, _, offline| told.lock().unwrap().push(offline),
            |wait| {
                waits.lock().unwrap().push(wait);
                true
            },
        );
        assert_eq!(outcome, Outcome::Done, "past the limit that other breaks have");
        assert!(told.lock().unwrap().iter().all(|offline| *offline));
        assert_eq!(told.lock().unwrap().len(), (MOST_DROPS * 3) as usize);
        assert!(waits.lock().unwrap().iter().all(|wait| *wait <= Duration::from_secs(60)), "the wait stays capped");
    }

    #[test]
    fn other_breaks_still_stop_at_the_limit_and_a_throttle_waits_what_it_was_asked() {
        let mut script = std::iter::repeat_with(|| Outcome::Dropped("reset".into()));
        let outcome = retrying(|| script.next().unwrap(), |_, _, offline| assert!(!offline), |_| true);
        assert_eq!(outcome, Outcome::Failed("reset".into()));
        let mut once = vec![Outcome::Done, Outcome::Throttled("slow down".into(), Duration::from_secs(200))];
        let waits = std::sync::Mutex::new(Vec::new());
        let outcome = retrying(
            || once.pop().unwrap(),
            |_, _, _| {},
            |wait| {
                waits.lock().unwrap().push(wait);
                true
            },
        );
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(*waits.lock().unwrap(), [Duration::from_secs(200)]);
    }

    #[test]
    fn a_stop_during_the_wait_between_tries_ends_the_download_and_keeps_the_part() {
        let folder = temp("retry-stop");
        std::fs::write(folder.join(format!("{FILE}.part")), b"a").unwrap();
        let outcome = download_retrying(&folder, &fetch("file:///no/such/file", 3, ABC), &AtomicBool::new(false), |_| {}, |_, _, _| {}, |_| false);
        assert_eq!(outcome, Outcome::Stopped);
        assert!(folder.join(format!("{FILE}.part")).exists());
    }

    #[test]
    fn a_wait_hears_a_stop_at_once() {
        let began = std::time::Instant::now();
        assert!(!wait_unless_stopped(Duration::from_secs(30), &AtomicBool::new(true)));
        assert!(began.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_partial_the_swift_helper_left_is_resumed_as_the_part() {
        let (source, folder) = (temp("partial-src"), temp("partial-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        std::fs::write(folder.join(format!("{FILE}.partial")), b"ab").unwrap();
        let url = format!("file://{}", source.join("m").display());
        assert_eq!(download(&folder, &fetch(&url, 3, ABC), &AtomicBool::new(false), |_| {}), Outcome::Done);
        assert!(!folder.join(format!("{FILE}.partial")).exists(), "taken over, not left beside");
    }

    #[test]
    fn what_was_checked_is_remembered_for_each_file_and_the_list_has_a_limit() {
        let mut known = Checked::new();
        let now = std::time::SystemTime::now();
        for number in 0..MOST_CHECKED + 3 {
            remember(&mut known, Path::new(&format!("/m/{number}")), 1, now, true);
        }
        assert_eq!(known.len(), MOST_CHECKED);
        assert_eq!(remembered(&known, Path::new("/m/0"), 1, now), None, "the oldest went");
        assert_eq!(remembered(&known, Path::new("/m/10"), 1, now), Some(true));
        remember(&mut known, Path::new("/m/10"), 1, now, false);
        assert_eq!(remembered(&known, Path::new("/m/10"), 1, now), Some(false), "one entry per file");
        assert_eq!(known.len(), MOST_CHECKED);
    }

    #[test]
    fn downloads_take_turns_and_a_waiting_one_is_told_to_wait_and_hears_a_stop() {
        let busy = AtomicBool::new(false);
        let first = Turn::take(&busy, &AtomicBool::new(false), || panic!("nobody is ahead")).expect("free");
        let told = std::cell::Cell::new(0);
        let stopped = AtomicBool::new(true);
        assert!(Turn::take(&busy, &stopped, || told.set(told.get() + 1)).is_none(), "stopped while another has the turn");
        drop(first);
        assert!(Turn::take(&busy, &AtomicBool::new(false), || {}).is_some(), "free again once the first is dropped");
    }

    #[test]
    fn a_download_that_waits_for_the_turn_goes_when_the_other_ends() {
        let busy = std::sync::Arc::new(AtomicBool::new(false));
        let first = Turn::take(&busy, &AtomicBool::new(false), || {}).unwrap();
        let waiting = busy.clone();
        let told = std::sync::Arc::new(AtomicBool::new(false));
        let said = told.clone();
        let second = std::thread::spawn(move || Turn::take(&waiting, &AtomicBool::new(false), || said.store(true, Ordering::SeqCst)).is_some());
        std::thread::sleep(Duration::from_millis(600));
        assert!(told.load(Ordering::SeqCst), "it said it was waiting");
        drop(first);
        assert!(second.join().unwrap(), "and went on when the first was done");
    }
}
