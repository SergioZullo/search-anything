//! What the crawl asks the file system, and nothing that opens a file's contents (except the 43 bytes of a
//! `CACHEDIR.TAG`, and only where that file exists).

use std::borrow::Cow;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// What a path is, as `lstat` says (a link is not followed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Regular,
    Folder,
    Link,
    Other,
}

/// The facts the crawl keeps about a file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stat {
    pub entry: Entry,
    pub size: u64,
    pub mtime_ns: i64,
    pub device: u64,
    pub inode: u64,
    pub dataless: bool,
}

/// macOS marks a file whose contents live in the cloud (iCloud "Optimize Mac Storage", File Providers) with
/// `SF_DATALESS` in `st_flags`. Reading it would download it.
const SF_DATALESS: u32 = 0x4000_0000;

/// Whether `st_flags` say the file's contents are not on this computer.
pub fn is_dataless(st_flags: u32) -> bool {
    st_flags & SF_DATALESS != 0
}

pub(crate) fn stat_of(metadata: &Metadata) -> Stat {
    let file_type = metadata.file_type();
    let entry = if file_type.is_symlink() {
        Entry::Link
    } else if file_type.is_dir() {
        Entry::Folder
    } else if file_type.is_file() {
        Entry::Regular
    } else {
        Entry::Other
    };
    let (mtime_ns, device, inode) = ids(metadata);
    Stat {
        entry,
        size: metadata.len(),
        mtime_ns,
        device,
        inode,
        dataless: dataless(metadata),
    }
}

#[cfg(unix)]
fn ids(metadata: &Metadata) -> (i64, u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let ns = metadata
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec());
    (ns, metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn ids(metadata: &Metadata) -> (i64, u64, u64) {
    // No device or inode here: moves are not detected, everything else works.
    let ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_nanos()).unwrap_or(i64::MAX)
        });
    (ns, 0, 0)
}

#[cfg(target_os = "macos")]
fn dataless(metadata: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    is_dataless(metadata.st_flags())
}

#[cfg(not(target_os = "macos"))]
fn dataless(_: &Metadata) -> bool {
    false
}

/// `lstat`.
pub(crate) fn lstat(path: &Path) -> std::io::Result<Stat> {
    std::fs::symlink_metadata(path).map(|metadata| stat_of(&metadata))
}

/// The path with its name in composed Unicode form, for matching. macOS keeps a name in whatever form it was created
/// with and finds it in either, so `é` typed in a `.gitignore` and `é` on disk can differ in bytes only.
pub(crate) fn composed(path: &Path) -> Cow<'_, Path> {
    match path.to_str() {
        Some(text) if !text.is_ascii() => Cow::Owned(PathBuf::from(text.nfc().collect::<String>())),
        _ => Cow::Borrowed(path),
    }
}

/// `text` in composed form.
pub(crate) fn composed_str(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.nfc().collect())
    }
}

/// A name or path folded for comparing on a disk that ignores case: composed, then lowercased.
pub(crate) fn folded(text: &str) -> String {
    text.nfc().collect::<String>().to_lowercase()
}

/// Whether the disk holding `path` (a folder that exists) ignores case: the same folder answers to its name with the
/// case of one letter changed. Asked by reading only. A folder with no letters in its path says no.
pub(crate) fn ignores_case(path: &Path) -> bool {
    let Some(original) = path.to_str() else {
        return false;
    };
    let Some(here) = identity(path) else {
        return false;
    };
    // Flip the last letter of the path: a different name for the same file on a disk that ignores case.
    let Some((at, letter)) = original
        .char_indices()
        .rev()
        .find(|(_, letter)| letter.is_ascii_alphabetic())
    else {
        return false;
    };
    let flipped = if letter.is_ascii_lowercase() {
        letter.to_ascii_uppercase()
    } else {
        letter.to_ascii_lowercase()
    };
    let mut other = String::with_capacity(original.len());
    other.push_str(&original[..at]);
    other.push(flipped);
    other.push_str(&original[at + 1..]);
    identity(Path::new(&other)) == Some(here)
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|metadata| {
        let stat = stat_of(&metadata);
        (stat.device, stat.inode)
    })
}

/// What a file is counted under: its extension, or its whole name in lowercase when it has none (`dockerfile`).
pub(crate) fn type_key(name: &str) -> String {
    let ext = engine::kinds::extension_of(name);
    if ext.is_empty() { folded(name) } else { ext }
}

/// A directory marked as a cache by the Cache Directory Tagging specification: `CACHEDIR.TAG` starting with the exact
/// signature. Looks first with `lstat`, so a folder without the file costs one call.
pub(crate) fn is_cache_folder(dir: &Path) -> bool {
    use std::io::Read;
    const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
    let tag = dir.join("CACHEDIR.TAG");
    match lstat(&tag) {
        Ok(stat) if stat.entry == Entry::Regular && !stat.dataless => {}
        _ => return false,
    }
    let Ok(mut file) = std::fs::File::open(&tag) else {
        return false;
    };
    let mut head = [0u8; SIGNATURE.len()];
    file.read_exact(&mut head).is_ok() && head == SIGNATURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dataless_flag_is_bit_30() {
        assert!(is_dataless(0x4000_0000));
        assert!(is_dataless(0x4000_0000 | 0x20));
        assert!(!is_dataless(0));
        assert!(!is_dataless(0x2000_0000));
        assert!(!is_dataless(0x8000_0000));
    }

    #[test]
    fn composed_makes_both_forms_one() {
        let nfd = "cafe\u{301}";
        let nfc = "caf\u{e9}";
        assert_ne!(nfd, nfc);
        assert_eq!(composed_str(nfd), nfc);
        assert_eq!(composed_str(nfc), nfc);
        assert!(matches!(composed_str("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn ignoring_case_is_what_the_disk_does() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Mixed");
        std::fs::create_dir(&folder).unwrap();
        let flipped = dir.path().join("MixeD");
        assert_eq!(ignores_case(&folder), flipped.exists());
        assert!(!ignores_case(Path::new("/")));
    }

    #[test]
    fn a_cache_tag_needs_the_signature() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_cache_folder(dir.path()));
        std::fs::write(dir.path().join("CACHEDIR.TAG"), "Signature: nope").unwrap();
        assert!(!is_cache_folder(dir.path()));
        std::fs::write(
            dir.path().join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n# a cache",
        )
        .unwrap();
        assert!(is_cache_folder(dir.path()));
    }
}
