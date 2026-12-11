//! The vector file: a header, then fixed-size rows of 768 little-endian float16, only ever added to.
//!
//! ```text
//!  0   8   magic "SAVECTOR"
//!  8   4   format version (1)
//! 12   4   dimension (768)
//! 16   8   generation (1 for the first file; a compaction writes the next number)
//! 24   4   length of the fingerprint
//! 28 228   fingerprint (the model and cutter this index was made for), zero padded
//! 256      row 0, row 1, ... each 1,536 bytes
//! ```
//!
//! Row `n` is at `256 + n * 1536`. The header size is a multiple of 2, so a row read from a page-aligned map is aligned
//! for `f16`.

use crate::error::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DIM: usize = 768;
pub const ROW_BYTES: usize = DIM * 2;
pub const HEADER_BYTES: usize = 256;
pub const MAGIC: &[u8; 8] = b"SAVECTOR";
pub const VERSION: u32 = 1;
/// The longest fingerprint the header holds.
pub const MAX_FINGERPRINT: usize = HEADER_BYTES - 28;

#[cfg(target_endian = "big")]
compile_error!(
    "the vector file is little-endian and is read in place; big-endian machines are not supported"
);

/// `vectors.f16` for the first generation, `vectors-<n>.f16` after a compaction.
pub fn path_of(dir: &Path, generation: u64) -> PathBuf {
    if generation <= 1 {
        dir.join("vectors.f16")
    } else {
        dir.join(format!("vectors-{generation}.f16"))
    }
}

/// The generation a file name stands for, if it is one of ours.
pub fn generation_of_name(name: &str) -> Option<u64> {
    if name == "vectors.f16" {
        return Some(1);
    }
    name.strip_prefix("vectors-")?
        .strip_suffix(".f16")?
        .parse()
        .ok()
}

/// Bytes a file holding `rows` rows has. Saturates instead of wrapping: row counts are checked against
/// `db::MAX_ROWS` where they come from, and a number that large can never be a size that exists.
pub fn bytes_for(rows: u64) -> u64 {
    (ROW_BYTES as u64)
        .saturating_mul(rows)
        .saturating_add(HEADER_BYTES as u64)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub generation: u64,
    pub fingerprint: String,
}

pub fn encode_header(generation: u64, fingerprint: &str) -> Result<[u8; HEADER_BYTES]> {
    if fingerprint.len() > MAX_FINGERPRINT {
        return Err(Error::Invalid(format!(
            "the fingerprint is {} bytes; at most {MAX_FINGERPRINT} fit",
            fingerprint.len()
        )));
    }
    let mut h = [0u8; HEADER_BYTES];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&(DIM as u32).to_le_bytes());
    h[16..24].copy_from_slice(&generation.to_le_bytes());
    h[24..28].copy_from_slice(&(fingerprint.len() as u32).to_le_bytes());
    h[28..28 + fingerprint.len()].copy_from_slice(fingerprint.as_bytes());
    Ok(h)
}

/// `None` when the bytes aren't a header of this format.
pub fn decode_header(h: &[u8]) -> Option<Header> {
    if h.len() < HEADER_BYTES || &h[..8] != MAGIC {
        return None;
    }
    let u32_at = |at: usize| u32::from_le_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
    if u32_at(8) != VERSION || u32_at(12) != DIM as u32 {
        return None;
    }
    let mut g = [0u8; 8];
    g.copy_from_slice(&h[16..24]);
    let len = u32_at(24) as usize;
    if len > MAX_FINGERPRINT {
        return None;
    }
    let fingerprint = String::from_utf8(h[28..28 + len].to_vec()).ok()?;
    Some(Header {
        generation: u64::from_le_bytes(g),
        fingerprint,
    })
}

/// Reads the header of an open file.
pub fn read_header(file: &File, path: &Path) -> Result<Option<Header>> {
    let mut h = [0u8; HEADER_BYTES];
    match read_exact_at(file, &mut h, 0) {
        Ok(()) => Ok(decode_header(&h)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(Error::io(format!("reading {}", path.display()), e)),
    }
}

/// A new, empty vector file, on disk before anything refers to it.
pub fn create(path: &Path, generation: u64, fingerprint: &str) -> Result<File> {
    let header = encode_header(generation, fingerprint)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| Error::io(format!("creating {}", path.display()), e))?;
    file.write_all(&header)
        .and_then(|()| file.sync_all())
        .map_err(|e| Error::io(format!("writing {}", path.display()), e))?;
    Ok(file)
}

/// Makes a directory entry (a created or removed file) durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| Error::io(format!("syncing {}", dir.display()), e))
    }
    #[cfg(not(unix))]
    {
        // Windows can't open a directory like this; NTFS makes the entry durable with the file's own flush.
        let _ = dir;
        Ok(())
    }
}

#[cfg(unix)]
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(unix)]
pub fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
pub fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}
