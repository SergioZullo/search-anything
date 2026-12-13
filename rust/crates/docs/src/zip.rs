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

/// The end-of-central-directory record is 22 bytes: signature, disk numbers, counts, directory size and offset, comment
/// length.
const END_RECORD: usize = 22;
/// A central directory entry's fixed part, and where its fields sit.
const ENTRY_HEADER: usize = 46;
const ENTRY_SIGNATURE: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const ENTRY_SIZE_AT: usize = 24;
const ENTRY_NAME_LEN_AT: usize = 28;
const ENTRY_EXTRA_LEN_AT: usize = 30;
const ENTRY_COMMENT_LEN_AT: usize = 32;
/// The most of a name that is looked at: `.rels` is the longer of the two suffixes the readers take text from. Names
/// are matched as the reader matches them, byte for byte and in the case written.
const SUFFIX_LEN: usize = 5;
/// A field that is full means "see the zip64 record" (or an extra field): what it stands for is not read here.
const FULL_16: u16 = 0xFFFF;
const FULL_32: u32 = 0xFFFF_FFFF;

/// The largest declared (inflated) size among the `.xml` and `.rels` entries of a zip, `u64::MAX` for an entry whose
/// size is the zip64 sentinel, or `None` when the directory can't be trusted (no end record that agrees with the file,
/// a zip64 directory, a truncated or odd entry, a read that fails). The caller treats `None` as "needs the most".
///
/// This is the parent's look at a file it does not trust yet, so it holds to constants: nothing is collected per entry
/// (the zip crate keeps about 266 bytes for each, and a name of any length) and no entry's name is read whole. Memory:
/// the last `END_RECORD + 0xFFFF` bytes of the file (the longest comment a zip may have) while the end record is looked
/// for, then a header of `ENTRY_HEADER` bytes and at most `SUFFIX_LEN` bytes of a name. Reads: only inside the
/// directory the end record gives, which must lie within the file and end before the record; at most
/// `Limits::max_entries` entries, two small reads each.
pub(crate) fn largest_declared_part<R: Read + Seek>(reader: &mut R) -> Option<u64> {
    let length = reader.seek(SeekFrom::End(0)).ok()?;
    let (directory, end, count) = find_directory(reader, length)?;
    let most = Limits::DEFAULT.max_entries as u64;
    let mut at = directory;
    let mut largest = 0u64;
    for _ in 0..u64::from(count).min(most) {
        let after_header = at.checked_add(ENTRY_HEADER as u64)?;
        if after_header > end {
            return None;
        }
        let mut header = [0u8; ENTRY_HEADER];
        reader.seek(SeekFrom::Start(at)).ok()?;
        reader.read_exact(&mut header).ok()?;
        if header[..4] != ENTRY_SIGNATURE {
            return None;
        }
        let field16 = |i: usize| u64::from(u16::from_le_bytes([header[i], header[i + 1]]));
        let (name, extra, comment) = (
            field16(ENTRY_NAME_LEN_AT),
            field16(ENTRY_EXTRA_LEN_AT),
            field16(ENTRY_COMMENT_LEN_AT),
        );
        let next = after_header
            .checked_add(name)?
            .checked_add(extra)?
            .checked_add(comment)?;
        if next > end {
            return None;
        }
        let kept = name.min(SUFFIX_LEN as u64);
        let mut tail = [0u8; SUFFIX_LEN];
        let tail = &mut tail[..kept as usize];
        reader
            .seek(SeekFrom::Start(after_header + name - kept))
            .ok()?;
        reader.read_exact(tail).ok()?;
        if tail.ends_with(b".xml") || tail.ends_with(b".rels") {
            let size = u32::from_le_bytes([
                header[ENTRY_SIZE_AT],
                header[ENTRY_SIZE_AT + 1],
                header[ENTRY_SIZE_AT + 2],
                header[ENTRY_SIZE_AT + 3],
            ]);
            largest = largest.max(if size == FULL_32 {
                u64::MAX
            } else {
                u64::from(size)
            });
        }
        at = next;
    }
    Some(largest)
}

/// Where the central directory starts and ends, and how many entries it says it has, from the last end record in the
/// file that agrees with the file: the directory lies inside the file and ends before the record, and the record's
/// comment runs to the end of the file. A stray signature (in a comment, in a later fake record) is passed over, the way
/// the zip crate passes over it, so both read the same directory. Zip64 (a full field) is not followed: `None`.
fn find_directory<R: Read + Seek>(reader: &mut R, length: u64) -> Option<(u64, u64, u16)> {
    let tail_len = length.min((END_RECORD + usize::from(FULL_16)) as u64);
    let start = length - tail_len;
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    reader.read_exact(&mut tail).ok()?;
    let last = tail.len().checked_sub(END_RECORD)?;
    for at in (0..=last).rev() {
        if tail[at..at + 4] != END_SIGNATURE {
            continue;
        }
        let record = &tail[at..at + END_RECORD];
        let field16 = |i: usize| u16::from_le_bytes([record[i], record[i + 1]]);
        let field32 =
            |i: usize| u32::from_le_bytes([record[i], record[i + 1], record[i + 2], record[i + 3]]);
        let (count, size, offset, comment) = (field16(10), field32(12), field32(16), field16(20));
        if at + END_RECORD + usize::from(comment) != tail.len() {
            continue;
        }
        let record_at = start + at as u64;
        let end = u64::from(offset) + u64::from(size);
        if end > record_at {
            continue;
        }
        if count == FULL_16 || size == FULL_32 || offset == FULL_32 {
            return None;
        }
        return Some((u64::from(offset), end, count));
    }
    None
}
