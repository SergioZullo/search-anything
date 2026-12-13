//! Reading one of the person's files. It is only ever read: opened without following a link, checked on the open file
//! (not the path), read up to a limit and no further, and looked at again afterwards to see whether it changed while
//! it was being read.

use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

/// What a read came to.
#[derive(Debug)]
pub enum Read {
    /// The bytes, and their BLAKE3 hash.
    Bytes {
        /// The whole file.
        data: Vec<u8>,
        /// BLAKE3 of `data`.
        hash: [u8; 32],
        /// The size and modification time (ns) of the open file as read: what the store checks again at the commit.
        stamp: (u64, i64),
    },
    /// Hashed and not kept, for a file whose reader takes the open file itself (a document with a reader, `docworker`):
    /// its size can be anything up to the reader's ceiling, so it is never held whole.
    Streamed {
        /// BLAKE3 of the whole file, hashed through a buffer of `HASH_BUFFER` bytes.
        hash: [u8; 32],
        /// The size and modification time (ns) of the open file as read: what the store checks again at the commit.
        stamp: (u64, i64),
        /// What `fstat` said of it: the reader's own open of the file must find the same.
        identity: Stamp,
    },
    /// Not to be read, and why (shown to the person as the file's note).
    Skipped(String),
    /// Could not be read, and why.
    Failed(String),
    /// It changed while it was being read: try again later.
    Changed,
    /// Could not be read for a reason that passes (a busy disk, too many open files, a folder that is away): the file
    /// stays pending, and is tried again at the next sync.
    Transient(String),
}

/// What `fstat` said, to see a change.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub struct Stamp {
    size: u64,
    mtime_ns: i128,
    /// The inode change time: a rewrite that sets the modification time back (a copy tool, `touch -r`) still moves it,
    /// and a person can't set it by hand.
    ctime_ns: i128,
    inode: u64,
    device: u64,
}

/// The buffer a file is hashed through: the most of a streamed file that is in memory at a time.
pub const HASH_BUFFER: usize = 64 << 10;

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    Stamp {
        size: meta.len(),
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        inode: meta.ino(),
        device: meta.dev(),
    }
}

/// Words for a size limit: "1 MB", "512 KB".
pub fn size_words(bytes: u64) -> String {
    if bytes >= 1 << 20 && bytes.is_multiple_of(1 << 20) {
        format!("{} MB", bytes >> 20)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / f64::from(1 << 20))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// Opens the file at `path` as every read here does: without following a link, and checked on the open file, not on the
/// path (a regular file, at most `limit` bytes). What it can't be is a `Read`.
fn open_checked(path: &Path, limit: u64) -> Result<(std::fs::File, Stamp), Read> {
    // O_NOFOLLOW: a link made since the crawl is not followed. O_NONBLOCK: opening a pipe someone swapped in doesn't
    // wait for a writer; a regular file is not affected.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| failure(&e, path))?;
    // On the open file, so nothing can be swapped between the check and the read.
    let before = file.metadata().map_err(|e| failure(&e, path))?;
    if !before.is_file() {
        return Err(Read::Skipped("not a regular file".into()));
    }
    if before.len() > limit {
        return Err(Read::Skipped(format!("over {}", size_words(limit))));
    }
    Ok((file, stamp(&before)))
}

/// Reads the file at `path` if it is a regular file of at most `limit` bytes.
pub fn read_file(path: &Path, limit: u64) -> Read {
    let (mut file, first) = match open_checked(path, limit) {
        Ok(opened) => opened,
        Err(read) => return read,
    };
    let mut data = Vec::with_capacity(usize::try_from(first.size).unwrap_or(0));
    // One byte past the limit: a file that grew since the check is caught here, and no more is read.
    let mut reader = (&mut file).take(limit.saturating_add(1));
    if let Err(e) = reader.read_to_end(&mut data) {
        return failure(&e, path);
    }
    if data.len() as u64 > limit {
        return Read::Skipped(format!("over {}", size_words(limit)));
    }
    let after = match file.metadata() {
        Ok(meta) => stamp(&meta),
        Err(e) => return failure(&e, path),
    };
    if after != first || data.len() as u64 != first.size {
        return Read::Changed;
    }
    let hash = *blake3::hash(&data).as_bytes();
    let stamp = (
        first.size,
        i64::try_from(first.mtime_ns).unwrap_or(i64::MAX),
    );
    Read::Bytes { data, hash, stamp }
}

/// Hashes the file at `path` without keeping it: `read_file`'s checks, through a buffer of `HASH_BUFFER` bytes, for a file
/// that may be hundreds of MB. At most `limit` bytes are read (one more, to tell a file that grew).
pub fn hash_file(path: &Path, limit: u64) -> Read {
    let (mut file, first) = match open_checked(path, limit) {
        Ok(opened) => opened,
        Err(read) => return read,
    };
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; HASH_BUFFER];
    let mut total: u64 = 0;
    loop {
        let n = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return failure(&e, path),
        };
        total += n as u64;
        if total > limit {
            return Read::Skipped(format!("over {}", size_words(limit)));
        }
        hasher.update(&buffer[..n]);
    }
    let after = match file.metadata() {
        Ok(meta) => stamp(&meta),
        Err(e) => return failure(&e, path),
    };
    if after != first || total != first.size {
        return Read::Changed;
    }
    Read::Streamed {
        hash: *hasher.finalize().as_bytes(),
        stamp: (
            first.size,
            i64::try_from(first.mtime_ns).unwrap_or(i64::MAX),
        ),
        identity: first,
    }
}

/// Opens the file again for a reader that takes the open file (`docworker`), the same way, and finds it as `identity`
/// (what `hash_file` saw) or says it changed. The reader is given this open file, not the path.
pub fn reopen(path: &Path, identity: Stamp) -> Result<std::fs::File, Read> {
    let (file, now) = open_checked(path, u64::MAX)?;
    if now == identity {
        Ok(file)
    } else {
        Err(Read::Changed)
    }
}

/// Whether the open file is still as `identity` says (looked at after a reader has read it).
pub fn unchanged(file: &std::fs::File, identity: Stamp) -> bool {
    file.metadata().is_ok_and(|meta| stamp(&meta) == identity)
}

/// Errors that go away by themselves or with the disk: not the file's own fault.
fn passing(code: i32) -> bool {
    [
        libc::EIO,
        libc::EMFILE,
        libc::ENFILE,
        libc::ETIMEDOUT,
        libc::ESTALE,
        libc::EINTR,
        libc::ENOTCONN,
    ]
    .contains(&code)
}

fn failure(e: &std::io::Error, path: &Path) -> Read {
    use std::io::ErrorKind as K;
    if e.raw_os_error().is_some_and(passing) {
        return Read::Transient(format!("couldn't be read for now: {e}"));
    }
    // Gone with its folder (a drive that was taken out, a folder that is being moved): it may be back.
    if e.kind() == K::NotFound && path.parent().is_some_and(|p| !p.exists()) {
        return Read::Transient("its folder is not there now".into());
    }
    let why = match e.kind() {
        K::NotFound => "not there any more".to_owned(),
        K::PermissionDenied => "can't be opened: permission denied".to_owned(),
        _ => match e.raw_os_error() {
            Some(code) if code == libc::ELOOP => "is a link now".to_owned(),
            _ => format!("unreadable: {e}"),
        },
    };
    Read::Failed(why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_small_file_comes_back_with_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"hello").unwrap();
        match read_file(&path, 100) {
            Read::Bytes { data, hash, .. } => {
                assert_eq!(data, b"hello");
                assert_eq!(hash, *blake3::hash(b"hello").as_bytes());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_file_over_the_limit_is_left_out_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&[b'x'; 2000])
            .unwrap();
        assert!(matches!(read_file(&path, 1024), Read::Skipped(s) if s.starts_with("over ")));
    }

    #[test]
    fn a_streamed_file_has_the_hash_of_its_bytes_and_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        let data: Vec<u8> = (0..3 * HASH_BUFFER + 17).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        match hash_file(&path, 1 << 20) {
            Read::Streamed { hash, stamp, .. } => {
                assert_eq!(hash, *blake3::hash(&data).as_bytes());
                assert_eq!(stamp.0, data.len() as u64);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(hash_file(&path, 100), Read::Skipped(s) if s.starts_with("over ")));
    }

    #[test]
    fn a_file_that_changes_after_it_was_hashed_is_found_changed_by_the_reopen_and_by_the_look_after()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        std::fs::write(&path, b"first bytes").unwrap();
        let Read::Streamed { identity, .. } = hash_file(&path, 1 << 20) else {
            panic!("not streamed")
        };
        let file = reopen(&path, identity).unwrap();
        assert!(unchanged(&file, identity));
        // It grows while a reader has it open.
        let mut grown = OpenOptions::new().append(true).open(&path).unwrap();
        grown.write_all(b" and more").unwrap();
        assert!(!unchanged(&file, identity));
        assert!(matches!(reopen(&path, identity), Err(Read::Changed)));
        // A link is not followed by the reopen either.
        let link = dir.path().join("l");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(matches!(reopen(&link, identity), Err(Read::Failed(why)) if why.contains("link")));
    }

    #[test]
    fn a_rewrite_of_the_same_size_with_the_time_put_back_is_found_by_its_change_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        std::fs::write(&path, b"first bytes").unwrap();
        let Read::Streamed { identity, .. } = hash_file(&path, 1 << 20) else {
            panic!("not streamed")
        };
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        let file = reopen(&path, identity).unwrap();
        // Other bytes, the same size, and the modification time as it was: the size and the time can't tell.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let rewritten = OpenOptions::new().write(true).open(&path).unwrap();
        (&rewritten).write_all(b"other bytes").unwrap();
        rewritten.set_modified(before).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.len(), 11);
        assert_eq!(meta.modified().unwrap(), before);
        assert!(!unchanged(&file, identity));
        assert!(matches!(reopen(&path, identity), Err(Read::Changed)));
    }

    #[test]
    fn a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        std::fs::write(&target, b"x").unwrap();
        let link = dir.path().join("l");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(read_file(&link, 100), Read::Failed(why) if why.contains("link")));
    }

    #[test]
    fn a_folder_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(read_file(dir.path(), 100), Read::Skipped(_)));
    }

    #[test]
    fn errors_that_pass_are_transient_and_lasting_ones_are_not() {
        let path = Path::new("/");
        for code in [
            libc::EIO,
            libc::EMFILE,
            libc::ENFILE,
            libc::ETIMEDOUT,
            libc::ESTALE,
            libc::EINTR,
            libc::ENOTCONN,
        ] {
            let e = std::io::Error::from_raw_os_error(code);
            assert!(matches!(failure(&e, path), Read::Transient(_)), "{code}");
        }
        for code in [libc::EACCES, libc::ENOTDIR] {
            let e = std::io::Error::from_raw_os_error(code);
            assert!(matches!(failure(&e, path), Read::Failed(_)), "{code}");
        }
    }

    #[test]
    fn a_file_gone_with_its_folder_is_transient_but_one_gone_alone_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let alone = read_file(&dir.path().join("none"), 100);
        assert!(matches!(alone, Read::Failed(_)));
        let with_folder = read_file(&dir.path().join("gone/none"), 100);
        assert!(matches!(with_folder, Read::Transient(_)));
    }

    #[test]
    fn a_missing_file_is_a_failure_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            matches!(read_file(&dir.path().join("none"), 100), Read::Failed(why) if why.contains("not there"))
        );
    }
}
