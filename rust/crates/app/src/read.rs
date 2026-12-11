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
struct Stamp {
    size: u64,
    mtime_ns: i128,
    inode: u64,
    device: u64,
}

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    Stamp {
        size: meta.len(),
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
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

/// Reads the file at `path` if it is a regular file of at most `limit` bytes.
pub fn read_file(path: &Path, limit: u64) -> Read {
    // O_NOFOLLOW: a link made since the crawl is not followed. O_NONBLOCK: opening a pipe someone swapped in doesn't
    // wait for a writer; a regular file is not affected.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) => return failure(&e, path),
    };
    // On the open file, so nothing can be swapped between the check and the read.
    let before = match file.metadata() {
        Ok(meta) => meta,
        Err(e) => return failure(&e, path),
    };
    if !before.is_file() {
        return Read::Skipped("not a regular file".into());
    }
    if before.len() > limit {
        return Read::Skipped(format!("over {}", size_words(limit)));
    }
    let first = stamp(&before);
    let mut data = Vec::with_capacity(usize::try_from(before.len()).unwrap_or(0));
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
