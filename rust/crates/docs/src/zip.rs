//! A zip file's entries, read from memory, as the Swift engine's portable `ZipArchive` (miniz) reads them.

use std::io::{Read, Seek, SeekFrom};

use crate::error::DocError;
use crate::limits::Limits;

pub(crate) struct Archive<R: Read + Seek> {
    zip: zip::ZipArchive<R>,
    limits: Limits,
    inflated: u64,
    reads: usize,
}

/// The end-of-central-directory signature, and where its entry count sits.
const END_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const COUNT_OFFSET: usize = 10;
/// The longest comment a zip may end with (a `u16`), after the 22-byte record.
const LONGEST_TAIL: usize = 22 + 0xFFFF;

impl<R: Read + Seek> Archive<R> {
    /// `unreadable: not a zip file` for anything the zip reader refuses, as Swift's `mz_zip_reader_init` failure.
    pub(crate) fn open(mut reader: R, limits: Limits) -> Result<Self, DocError> {
        // The entry count, before the central directory is read: the reader keeps a record per entry.
        if let Some(count) = declared_entries(&mut reader)
            && count > limits.max_entries
        {
            return Err(too_many(&limits));
        }
        let zip =
            zip::ZipArchive::new(reader).map_err(|_| DocError::unreadable("not a zip file"))?;
        if zip.len() > limits.max_entries {
            return Err(too_many(&limits));
        }
        Ok(Self {
            zip,
            limits,
            inflated: 0,
            reads: 0,
        })
    }

    /// The entry's bytes, or `None` when the archive has no such entry (names match exactly, byte for byte, as miniz
    /// matches them). The declared size is checked first, then the inflated size as it comes.
    pub(crate) fn data(&mut self, name: &str) -> Result<Option<Vec<u8>>, DocError> {
        self.reads += 1;
        if self.reads > self.limits.max_part_reads {
            return Err(DocError::unreadable(format!(
                "more than {} parts read",
                self.limits.max_part_reads
            )));
        }
        let Some(index) = self.zip.index_for_name_raw(name.as_bytes()) else {
            return Ok(None);
        };
        let cant = || DocError::unreadable(format!("can't read {name}"));
        let declared = self.zip.by_index_raw(index).map_err(|_| cant())?.size();
        if declared > self.limits.max_entry_bytes {
            return Err(over_size(name, declared));
        }
        let entry = self.zip.by_index(index).map_err(|_| cant())?;
        let bytes = read_capped(entry, name, declared, self.limits.max_entry_bytes)?;
        let read = bytes.len();
        self.inflated += read as u64;
        if self.inflated > self.limits.max_total_inflated {
            return Err(DocError::unreadable(format!(
                "more than {} inside",
                crate::limits::size(self.limits.max_total_inflated)
            )));
        }
        Ok(Some(bytes))
    }

    pub(crate) fn limits(&self) -> Limits {
        self.limits
    }

    /// An entry the format can't do without.
    pub(crate) fn required(&mut self, name: &str) -> Result<Vec<u8>, DocError> {
        self.data(name)?
            .ok_or_else(|| DocError::unreadable(format!("no {name} inside")))
    }
}

fn over_size(name: &str, size: u64) -> DocError {
    DocError::unreadable(format!("{name} is {} MB, more than is read", size >> 20))
}

fn too_many(limits: &Limits) -> DocError {
    DocError::unreadable(format!("more than {} parts inside", limits.max_entries))
}

/// The entry count of the last end-of-central-directory record in the file's tail (at most `LONGEST_TAIL` bytes are
/// read, from the end), if there is one. A zip64 archive writes 0xFFFF here when the count is bigger, which is over any
/// limit set here. A reader that can't be read or seeked says nothing: opening the archive then fails as it would.
fn declared_entries<R: Read + Seek>(reader: &mut R) -> Option<usize> {
    let size = reader.seek(SeekFrom::End(0)).ok()?;
    let start = size.saturating_sub(LONGEST_TAIL as u64);
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::with_capacity(LONGEST_TAIL);
    reader
        .by_ref()
        .take(LONGEST_TAIL as u64)
        .read_to_end(&mut tail)
        .ok()?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    let at = tail
        .windows(4)
        .rposition(|window| window == END_SIGNATURE)?;
    let count = tail.get(at + COUNT_OFFSET..at + COUNT_OFFSET + 2)?;
    Some(usize::from(u16::from_le_bytes([count[0], count[1]])))
}

/// What an entry inflates to, read through `take(cap + 1)`: a reader that doesn't stop at the entry's declared size
/// (the zip crate does, but this doesn't depend on it) is cut at the cap, and the entry is refused.
pub(crate) fn read_capped(
    entry: impl Read,
    name: &str,
    declared: u64,
    cap: u64,
) -> Result<Vec<u8>, DocError> {
    let mut bytes = Vec::new();
    // Past the cap by one byte, so "exactly the cap" and "more" can be told apart without reading on.
    let read = entry
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DocError::unreadable(format!("can't read {name}")))? as u64;
    if read > cap {
        return Err(over_size(name, read));
    }
    // miniz fails an entry that inflates to other than its declared size.
    if read != declared {
        return Err(DocError::unreadable(format!("can't read {name}")));
    }
    Ok(bytes)
}
