//! The model that writes the descriptions of methods (the purpose level, DECISIONS 14): where it comes from, and how it is
//! fetched. It is downloaded only when a person switches descriptions on for a folder, never at first launch: 1.3 GB.
//!
//! The address is pinned to one revision of the repository, and the file is the one with this size and SHA-256, whatever
//! the server sends. It is written under a name of its own (`….part`, so a stop or a crash leaves something to resume)
//! and gets its final name only after both checks, so a file with the final name is always a whole, checked one (the same
//! rule as the embedding model's, which the Swift helper downloads). The transfer itself is `curl`, which every system
//! this app runs on has; the checks are ours.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The model's file name, in the folder of models.
pub const FILE: &str = "Qwen3.5-2B-Q4_K_M.gguf";
const REPOSITORY: &str = "unsloth/Qwen3.5-2B-GGUF";
const REVISION: &str = "f6d5376be1edb4d416d56da11e5397a961aca8ae";
/// Its size in bytes.
pub const BYTES: u64 = 1_280_835_840;
/// Its SHA-256, lowercase hex.
pub const SHA256: &str = "aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223";
/// The pinned address.
pub fn url() -> String {
    format!("https://huggingface.co/{REPOSITORY}/resolve/{REVISION}/{FILE}")
}

/// How often a running download looks at its stop flag and its size.
const POLL: Duration = Duration::from_millis(250);
/// The most redirects the address may go through (Hugging Face sends the file from its CDN).
const MAX_REDIRECTS: &str = "5";
/// Size of the pieces the checksum reads.
const READ_PIECE: usize = 8 << 20;

/// The file, when it is in `folder` at the right size. Whole and checked by the way it got its name.
pub fn present(folder: &Path) -> Option<PathBuf> {
    let file = folder.join(FILE);
    std::fs::metadata(&file).ok().filter(|m| m.is_file() && m.len() == BYTES).map(|_| file)
}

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

/// What a file's size and modification time were when its SHA-256 was last checked in this process.
type Checked = Option<(PathBuf, u64, std::time::SystemTime, bool)>;
static CHECKED: std::sync::Mutex<Checked> = std::sync::Mutex::new(None);

/// `verified`, giving up (None) when `stop` is set: looked at between the 8 MB pieces, so a stop is heard within a few
/// hundredths of a second whatever the disk (the program quitting or a person switching descriptions off must not wait for
/// 1.3 GB to be read). A file given up on is not remembered as bad.
pub fn verified_unless_stopped(folder: &Path, stop: &AtomicBool) -> Option<PathBuf> {
    verified_as(&present(folder)?, SHA256, Some(stop))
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
pub fn verify(folder: &Path, stop: &AtomicBool) -> Check {
    match present(folder) {
        Some(file) => check_in(&CHECKED, &file, SHA256, Some(stop)),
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
    if let Some((path, s, m, good)) = known.as_ref() {
        if path == file && *s == size && *m == modified {
            return if *good { Check::Good(file.to_path_buf()) } else { Check::NotTheModel };
        }
    }
    // Held while the file is read: a second asker waits for the answer instead of reading it as well.
    let good = match sha256_of(file, stop) {
        Ok(sum) => sum == sha256,
        // Stopped part-way: nothing is known about the file, and nothing is remembered.
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Check::Stopped,
        // Any other error says nothing about the bytes: not remembered as bad.
        Err(error) => return Check::Unreadable(error.to_string()),
    };
    *known = Some((file.to_path_buf(), size, modified, good));
    if good { Check::Good(file.to_path_buf()) } else { Check::NotTheModel }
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
    *known = Some((file.to_path_buf(), size, modified, true));
}

/// How a download ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file is in the folder, checked.
    Done,
    /// It was stopped; what was fetched is kept to resume.
    Stopped,
    /// It failed, in words a person reads. A transfer that stopped is kept to resume; a file that is not the expected one
    /// is deleted.
    Failed(String),
}

/// What a fetch is asked for. `proto` is what curl may speak (`=https`); only a test passes another.
pub struct Fetch<'a> {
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
    let (file, part) = (folder.join(FILE), folder.join(format!("{FILE}.part")));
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
        "--max-time", LONGEST_SECONDS, "--proto", fetch.proto, "--proto-redir", fetch.proto, "--max-redirs", MAX_REDIRECTS,
        "--output",
    ] {
        args.push(arg.into());
    }
    args.push(part.into());
    args.push(fetch.url.into());
    args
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
    let mut command = Command::new("curl");
    command.args(curl_arguments(part, fetch)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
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
                let first = message.lines().next().unwrap_or("").trim();
                break Outcome::Failed(if first.is_empty() { "the download stopped".into() } else { format!("the download stopped: {first}") });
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

    fn fetch<'a>(url: &'a str, bytes: u64, sha256: &'a str) -> Fetch<'a> {
        Fetch { url, proto: "=file", bytes, sha256 }
    }

    #[test]
    fn the_address_is_pinned_to_the_revision_and_the_file() {
        assert_eq!(
            url(),
            "https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/resolve/f6d5376be1edb4d416d56da11e5397a961aca8ae/Qwen3.5-2B-Q4_K_M.gguf"
        );
        assert_eq!((BYTES, SHA256.len()), (1_280_835_840, 64));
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
        assert!(matches!(outcome, Outcome::Failed(ref why) if why.contains("stopped")), "{outcome:?}");
        assert!(!folder.join(FILE).exists());
    }

    #[test]
    fn an_address_that_is_not_https_is_refused_by_the_real_fetch() {
        let (source, folder) = (temp("proto-src"), temp("proto-to"));
        std::fs::write(source.join("m"), b"abc").unwrap();
        let url = format!("file://{}", source.join("m").display());
        let pinned = Fetch { url: &url, proto: "=https", bytes: 3, sha256: ABC };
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
        assert!(present(&folder).is_none());
        std::fs::write(folder.join(FILE), b"short").unwrap();
        assert!(present(&folder).is_none(), "wrong size");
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
        let known = std::sync::Mutex::new(None);
        let checked = check_in(&known, &file, ABC, None);
        let outcome = download(&folder, &fetch("file:///unused", 3, ABC), &AtomicBool::new(false), |_| {});
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(checked, Check::Unreadable(_)), "{checked:?}");
        assert!(known.lock().unwrap().is_none(), "an unreadable file was remembered as bad");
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
        let known = std::sync::Arc::new(std::sync::Mutex::new(None));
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
}
