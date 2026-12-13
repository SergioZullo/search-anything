//! Just enough of the OLE compound file ([MS-CFB]) to read two or three named streams of a Word document, with the bounds a
//! hostile file needs. Read only, safe Rust, through `Read + Seek`: the header, the allocation table (FAT, 4 bytes a sector)
//! and the directory (scanned, 12 bytes an entry kept) are read when the file is opened; a stream's sectors only when its
//! bytes are asked for.
//!
//! Why not the `cfb` crate (0.14.0, no `unsafe`, which was the first choice): it refuses every `.doc` that macOS's own
//! `textutil` and Cocoa write (`Malformed MiniFAT (mini sector 0 pointed to twice)`: they mark the unused entries of the
//! mini allocation table 0 and not "free"), in its permissive mode too, and the oracle's `Hiking club newsletter.doc` is
//! one. This reader follows only the chains it needs, so the unused entries are never looked at.
//!
//! Every loop is bounded and says by what:
//! - sectors in the file: the file's length over its sector size (a sector number past it is damage);
//! - the FAT: at most as many entries as the file has sectors, so 4 bytes for every sector (1/128 of the file);
//! - the DIFAT (the list of FAT sectors): at most the header's count of sectors, and no more FAT sectors than the file
//!   could use;
//! - a chain of sectors: as many steps as its stream's size needs, never more, with a bit for each sector of the file that
//!   says whether it was met, so a chain that goes back is refused ("loops") and never walked twice;
//! - the directory: at most [`MAX_DIR_ENTRIES`] entries, each one read and not kept (but 12 bytes of its links), and its
//!   tree walked with a bit for each entry, so a tree that loops ends;
//! - a stream's size: at most the file's own length.

use std::io::{Read, Seek, SeekFrom};

use crate::error::DocError;

/// The most directory entries read: 65,536 is 8 MiB of directory. A Word document has a few dozen entries (its streams
/// and, for each picture or object, a storage), a rich one a few hundred; the format allows 4 billion.
const MAX_DIR_ENTRIES: usize = 65_536;

const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const DIR_ENTRY: usize = 128;
const MINI_SECTOR: u64 = 64;
/// FAT values from here up are not sector numbers: DIFAT (0xFFFFFFFC), FAT (FD), end of chain (FE), free (FF).
const FIRST_SPECIAL: u32 = 0xFFFF_FFFC;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const FREE: u32 = 0xFFFF_FFFF;
/// The header's own list of FAT sectors.
const HEADER_DIFAT: usize = 109;
/// Directory entry types.
const ENTRY_STREAM: u8 = 2;
const ENTRY_ROOT: u8 = 5;

fn damaged() -> DocError {
    DocError::unreadable("damaged Word file")
}

/// A stream the file holds: where its sectors are and how long it is.
pub(crate) struct Stream {
    /// Sector numbers in order: file sectors, or mini sectors for a stream of the mini stream.
    chain: Vec<u32>,
    size: u64,
    mini: bool,
}

impl Stream {
    pub(crate) fn len(&self) -> u64 {
        self.size
    }
}

/// What the scan of the directory kept of an entry the reader may want.
struct Wanted {
    id: u32,
    which: usize,
    start: u32,
    size: u64,
}

pub(crate) struct Ole<R> {
    reader: R,
    sector_size: u64,
    /// Sectors in the file after the header.
    sectors: u32,
    fat: Vec<u32>,
    mini_cutoff: u64,
    mini_fat_start: u32,
    mini_fat_sectors: u32,
    root_start: u32,
    root_size: u64,
    /// Entries named like one of the streams asked for, that are children of the root.
    wanted: Vec<Wanted>,
    /// The mini stream's sectors, once a stream needs them.
    mini_stream: Option<Vec<u32>>,
    mini_fat: Option<Vec<u32>>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(eight)
}

/// One bit for each of `n` things, to tell which have been met.
struct Seen(Vec<u64>);

impl Seen {
    fn new(n: usize) -> Seen {
        Seen(vec![0; n.div_ceil(64)])
    }
    /// Marks `i` and says whether it was marked before.
    fn mark(&mut self, i: usize) -> bool {
        let (word, bit) = (i / 64, 1u64 << (i % 64));
        let was = self.0[word] & bit != 0;
        self.0[word] |= bit;
        was
    }
}

impl<R: Read + Seek> Ole<R> {
    /// Opens the compound file in `reader`, whose length is `size`, and finds the streams named in `names` (UTF-16 names
    /// compared in ASCII upper case, as the format compares them).
    pub(crate) fn open(mut reader: R, size: u64, names: &[&str]) -> Result<Ole<R>, DocError> {
        let not_word = || DocError::unreadable("not a Word 97-2003 file");
        let mut header = [0u8; 512];
        if size < 512
            || reader.seek(SeekFrom::Start(0)).is_err()
            || reader.read_exact(&mut header).is_err()
        {
            return Err(not_word());
        }
        if header[..8] != SIGNATURE || u16_at(&header, 0x1C) != 0xFFFE {
            return Err(not_word());
        }
        let sector_size: u64 = match (u16_at(&header, 0x1A), u16_at(&header, 0x1E)) {
            (3, 9) => 512,
            (4, 12) => 4096,
            _ => return Err(not_word()),
        };
        if u16_at(&header, 0x20) != 6 || size < sector_size {
            return Err(not_word());
        }
        // A last sector that is cut short counts: reading it says so.
        let sectors =
            u32::try_from((size - sector_size).div_ceil(sector_size)).map_err(|_| damaged())?;
        let per_sector = (sector_size / 4) as usize;
        let n_fat = u32_at(&header, 0x2C);
        let n_difat = u32_at(&header, 0x48);

        let mut ole = Ole {
            reader,
            sector_size,
            sectors,
            fat: Vec::new(),
            mini_cutoff: u64::from(u32_at(&header, 0x38)),
            mini_fat_start: u32_at(&header, 0x3C),
            mini_fat_sectors: u32_at(&header, 0x40),
            root_start: END_OF_CHAIN,
            root_size: 0,
            wanted: Vec::new(),
            mini_stream: None,
            mini_fat: None,
        };

        // The FAT sectors: the header lists 109; more are in the DIFAT sectors, a chain of sectors of 127 and a link. No
        // more are taken than the file has FAT entries to fill (`sectors`), however many the header or a loop names.
        let useful = (sectors as usize).div_ceil(per_sector);
        let mut fat_sectors: Vec<u32> = Vec::new();
        let listed = (0..HEADER_DIFAT).map(|i| u32_at(&header, 0x4C + 4 * i));
        for id in listed {
            if id != FREE && fat_sectors.len() < useful.min(n_fat as usize) {
                fat_sectors.push(id);
            }
        }
        let mut difat = u32_at(&header, 0x44);
        let mut seen = Seen::new(sectors as usize);
        let mut buffer = vec![0u8; sector_size as usize];
        for _ in 0..n_difat.min(sectors) {
            if difat >= FIRST_SPECIAL || fat_sectors.len() >= useful.min(n_fat as usize) {
                break;
            }
            if difat >= sectors || seen.mark(difat as usize) {
                return Err(damaged());
            }
            ole.read_sector(difat, &mut buffer)?;
            for i in 0..per_sector - 1 {
                let id = u32_at(&buffer, 4 * i);
                if id != FREE && fat_sectors.len() < useful.min(n_fat as usize) {
                    fat_sectors.push(id);
                }
            }
            difat = u32_at(&buffer, 4 * (per_sector - 1));
        }
        let mut fat = Vec::with_capacity(fat_sectors.len() * per_sector);
        for id in fat_sectors {
            if id >= sectors {
                return Err(damaged());
            }
            ole.read_sector(id, &mut buffer)?;
            fat.extend((0..per_sector).map(|i| u32_at(&buffer, 4 * i)));
        }
        fat.truncate(sectors as usize);
        ole.fat = fat;

        ole.scan_directory(u32_at(&header, 0x30), names)?;
        Ok(ole)
    }

    fn read_sector(&mut self, id: u32, into: &mut [u8]) -> Result<(), DocError> {
        let at = (u64::from(id) + 1) * self.sector_size;
        self.reader
            .seek(SeekFrom::Start(at))
            .map_err(|_| damaged())?;
        self.reader.read_exact(into).map_err(|_| damaged())
    }

    /// The sectors of the chain that starts at `start`: `count` of them if `exact` (fewer is damage), else up to the end of
    /// the chain, at most `count`. A sector met twice, or past the file, is damage.
    fn chain(&self, start: u32, count: usize, exact: bool) -> Result<Vec<u32>, DocError> {
        let mut seen = Seen::new(self.fat.len());
        let mut out = Vec::new();
        let mut at = start;
        while out.len() < count {
            if at >= FIRST_SPECIAL {
                break;
            }
            let index = at as usize;
            if index >= self.fat.len() || seen.mark(index) {
                return Err(damaged());
            }
            out.push(at);
            at = self.fat[index];
        }
        if exact && out.len() < count {
            return Err(damaged());
        }
        Ok(out)
    }

    fn scan_directory(&mut self, first: u32, names: &[&str]) -> Result<(), DocError> {
        let per_sector = (self.sector_size as usize) / DIR_ENTRY;
        let most_sectors = MAX_DIR_ENTRIES.div_ceil(per_sector);
        let sectors = self.chain(first, most_sectors + 1, false)?;
        if sectors.len() > most_sectors {
            return Err(DocError::unreadable("too many directory entries"));
        }
        // Left and right links of each entry, to walk the root's children (the entries of the tree under the root's child).
        let mut links: Vec<(u32, u32)> = Vec::new();
        let mut root_child = FREE;
        let mut buffer = vec![0u8; self.sector_size as usize];
        for sector in sectors {
            self.read_sector(sector, &mut buffer)?;
            for entry in buffer.as_chunks::<DIR_ENTRY>().0 {
                let id = links.len() as u32;
                links.push((u32_at(entry, 0x44), u32_at(entry, 0x48)));
                let kind = entry[0x42];
                let start = u32_at(entry, 0x74);
                // Version 3 files have 32 bits of size; the rest of the field is not to be read.
                let size = if self.sector_size == 512 {
                    u64::from(u32_at(entry, 0x78))
                } else {
                    u64_at(entry, 0x78)
                };
                if id == 0 {
                    if kind != ENTRY_ROOT {
                        return Err(damaged());
                    }
                    root_child = u32_at(entry, 0x4C);
                    self.root_start = start;
                    self.root_size = size;
                    if size > u64::from(self.sectors) * self.sector_size {
                        return Err(damaged());
                    }
                } else if kind == ENTRY_STREAM {
                    let length = usize::from(u16_at(entry, 0x40));
                    if (2..=64).contains(&length) && length % 2 == 0 {
                        let units: Vec<u16> =
                            (0..length / 2 - 1).map(|i| u16_at(entry, 2 * i)).collect();
                        if let Some(which) = names.iter().position(|name| same_name(&units, name)) {
                            self.wanted.push(Wanted {
                                id,
                                which,
                                start,
                                size,
                            });
                        }
                    }
                }
            }
        }
        // Only the root's own children count: the entries reachable from its child by left and right links.
        let mut reachable = vec![false; links.len()];
        let mut stack = vec![root_child];
        while let Some(id) = stack.pop() {
            let Some(seen) = reachable.get_mut(id as usize) else {
                continue;
            };
            if *seen {
                continue;
            }
            *seen = true;
            let (left, right) = links[id as usize];
            stack.push(left);
            stack.push(right);
        }
        self.wanted.retain(|entry| reachable[entry.id as usize]);
        Ok(())
    }

    /// The stream `names[which]` (the index into the list given to `open`), if the root holds one.
    pub(crate) fn stream(&mut self, which: usize) -> Result<Option<Stream>, DocError> {
        let Some(entry) = self.wanted.iter().find(|entry| entry.which == which) else {
            return Ok(None);
        };
        let (start, size) = (entry.start, entry.size);
        let file_size = u64::from(self.sectors) * self.sector_size;
        if size > file_size {
            return Err(damaged());
        }
        if size >= self.mini_cutoff {
            let count = size.div_ceil(self.sector_size) as usize;
            let chain = self.chain(start, count, true)?;
            return Ok(Some(Stream {
                chain,
                size,
                mini: false,
            }));
        }
        let mini_fat = self.mini_fat()?;
        let count = size.div_ceil(MINI_SECTOR) as usize;
        let mut seen = Seen::new(mini_fat.len());
        let mut chain = Vec::with_capacity(count);
        let mut at = start;
        while chain.len() < count {
            let index = at as usize;
            if at >= FIRST_SPECIAL || index >= mini_fat.len() || seen.mark(index) {
                return Err(damaged());
            }
            chain.push(at);
            at = mini_fat[index];
        }
        self.mini_stream()?;
        if chain
            .iter()
            .any(|&m| (u64::from(m) + 1) * MINI_SECTOR > self.root_size)
        {
            return Err(damaged());
        }
        Ok(Some(Stream {
            chain,
            size,
            mini: true,
        }))
    }

    /// The mini FAT, as far as the mini stream can use it: one entry for each of its mini sectors (`root_size / 64`, rounded
    /// up), and so the sectors that hold that many, and no more. A header that says the mini FAT is the whole file (a
    /// 128 MiB file of nothing else measured about 130 MB resident before this) is read only as far as that.
    fn mini_fat(&mut self) -> Result<&Vec<u32>, DocError> {
        if self.mini_fat.is_none() {
            let per_sector = (self.sector_size / 4) as usize;
            let entries = self.root_size.div_ceil(MINI_SECTOR) as usize;
            let most = entries.div_ceil(per_sector);
            let count = (self.mini_fat_sectors as usize).min(most);
            let sectors = self.chain(self.mini_fat_start, count, false)?;
            let mut table = Vec::with_capacity(sectors.len() * per_sector);
            let mut buffer = vec![0u8; self.sector_size as usize];
            for id in sectors {
                self.read_sector(id, &mut buffer)?;
                table.extend((0..per_sector).map(|i| u32_at(&buffer, 4 * i)));
            }
            table.truncate(entries);
            self.mini_fat = Some(table);
        }
        self.mini_fat.as_ref().ok_or_else(damaged)
    }

    fn mini_stream(&mut self) -> Result<(), DocError> {
        if self.mini_stream.is_none() {
            let count = self.root_size.div_ceil(self.sector_size) as usize;
            self.mini_stream = Some(self.chain(self.root_start, count, true)?);
        }
        Ok(())
    }

    /// Fills `buf` from the stream at `at`; reading past its end is damage.
    pub(crate) fn read_at(
        &mut self,
        stream: &Stream,
        at: u64,
        buf: &mut [u8],
    ) -> Result<(), DocError> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > stream.size)
        {
            return Err(damaged());
        }
        if stream.mini {
            return self.read_mini(stream, at, buf);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let position = at + done as u64;
            let index = (position / self.sector_size) as usize;
            let within = position % self.sector_size;
            // Sectors that follow each other in the file are read with one read.
            let mut run = 1usize;
            while index + run < stream.chain.len()
                && stream.chain[index + run] == stream.chain[index + run - 1].wrapping_add(1)
            {
                run += 1;
                if (run as u64) * self.sector_size >= within + (buf.len() - done) as u64 {
                    break;
                }
            }
            let want =
                ((run as u64) * self.sector_size - within).min((buf.len() - done) as u64) as usize;
            let file_at = (u64::from(stream.chain[index]) + 1) * self.sector_size + within;
            self.reader
                .seek(SeekFrom::Start(file_at))
                .map_err(|_| damaged())?;
            self.reader
                .read_exact(&mut buf[done..done + want])
                .map_err(|_| damaged())?;
            done += want;
        }
        Ok(())
    }

    fn read_mini(&mut self, stream: &Stream, at: u64, buf: &mut [u8]) -> Result<(), DocError> {
        self.mini_stream()?;
        let mut done = 0usize;
        while done < buf.len() {
            let position = at + done as u64;
            let mini = stream.chain[(position / MINI_SECTOR) as usize];
            let within = position % MINI_SECTOR;
            let want = (MINI_SECTOR - within).min((buf.len() - done) as u64) as usize;
            // Where that mini sector is in the mini stream, and so in the file.
            let in_stream = u64::from(mini) * MINI_SECTOR + within;
            let sector = self
                .mini_stream
                .as_ref()
                .and_then(|chain| chain.get((in_stream / self.sector_size) as usize))
                .copied()
                .ok_or_else(damaged)?;
            let file_at = (u64::from(sector) + 1) * self.sector_size + in_stream % self.sector_size;
            self.reader
                .seek(SeekFrom::Start(file_at))
                .map_err(|_| damaged())?;
            self.reader
                .read_exact(&mut buf[done..done + want])
                .map_err(|_| damaged())?;
            done += want;
        }
        Ok(())
    }
}

/// Whether a directory name (UTF-16 without its end) is `name`, compared in ASCII upper case.
fn same_name(units: &[u16], name: &str) -> bool {
    units.len() == name.len()
        && units
            .iter()
            .zip(name.bytes())
            .all(|(&unit, byte)| unit < 128 && (unit as u8).eq_ignore_ascii_case(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    /// A compound file (version 3) holding two small streams, so that the mini stream is used.
    fn small_file() -> Vec<u8> {
        let mut file =
            cfb::CompoundFile::create_with_version(cfb::Version::V3, Cursor::new(Vec::new()))
                .expect("create");
        file.create_stream("/WordDocument")
            .expect("stream")
            .write_all(&[7u8; 100])
            .expect("write");
        file.flush().expect("flush");
        file.into_inner().into_inner()
    }

    #[test]
    fn a_mini_fat_the_header_says_is_huge_is_read_only_as_far_as_the_mini_stream_can_use_it() {
        let mut data = small_file();
        let size = data.len() as u64;
        // The header says the mini FAT has 1,000,000 sectors; the chain from its first sector is a few.
        data[0x40..0x44].copy_from_slice(&1_000_000u32.to_le_bytes());
        let mut ole = Ole::open(Cursor::new(&data), size, &["WordDocument"]).expect("open");
        let stream = ole.stream(0).expect("stream").expect("found");
        let mut bytes = vec![0u8; 100];
        ole.read_at(&stream, 0, &mut bytes).expect("read");
        assert_eq!(bytes, vec![7u8; 100]);
        let table = ole.mini_fat.as_ref().expect("loaded").len();
        assert_eq!(table as u64, ole.root_size.div_ceil(MINI_SECTOR));
    }

    #[test]
    fn a_mini_fat_chain_that_is_the_whole_file_is_cut_at_what_the_mini_stream_needs() {
        let mut data = small_file();
        let size = data.len() as u64;
        // A root whose mini stream is 128 bytes (2 mini sectors) and a header that says 1,000 mini FAT sectors: at most one
        // sector of the table (128 entries) is read, cut to the 2 entries the stream can address.
        let mut ole = Ole::open(Cursor::new(&data), size, &["WordDocument"]).expect("open");
        ole.mini_fat_sectors = 1000;
        ole.mini_fat = None;
        ole.root_size = 128;
        let table = ole.mini_fat().expect("table").len();
        assert_eq!(table, 2);
        data.clear();
    }
}
