//! The files a crawl kept, in as little memory as is reasonable.
//!
//! Every path is stored once, in one string shared by all of them, as an offset and a length. A file costs a 40-byte
//! entry plus its path (about 90 bytes on a typical code tree, so about 130 bytes in all). Nothing else holds a second
//! copy: a change set points at entries by [`FileId`].

use engine::kinds::FileKind;
use std::path::Path;

/// Which file of a crawl: an index into it, valid for that crawl only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub(crate) u32);

/// A file the crawl kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRef<'a> {
    /// Where it is.
    pub path: &'a Path,
    /// Its size in bytes.
    pub size: u64,
    /// When it was last changed, in nanoseconds since 1970.
    pub mtime_ns: i64,
    /// The device it is on.
    pub device: u64,
    /// Its inode.
    pub inode: u64,
    /// What it is read as.
    pub kind: FileKind,
}

#[derive(Clone, Copy, Debug)]
struct Row {
    offset: u32,
    length: u16,
    kind: FileKind,
    size: u64,
    mtime_ns: i64,
    device: u64,
    inode: u64,
}

/// A file as the walk found it, before it has a place in the list.
pub(crate) struct Found<'a> {
    pub path: &'a str,
    pub size: u64,
    pub mtime_ns: i64,
    pub device: u64,
    pub inode: u64,
    pub kind: FileKind,
}

/// Why a file could not be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddError {
    /// More than the limit.
    TooMany,
    /// A path longer than 65,535 bytes, or text past 4 GB.
    PathTooLong,
}

/// The kept files, in path order once [`FileList::sort`] has run.
#[derive(Default)]
pub struct FileList {
    text: String,
    rows: Vec<Row>,
}

impl FileList {
    pub(crate) fn add(&mut self, found: &Found<'_>, limit: usize) -> Result<(), AddError> {
        if self.rows.len() >= limit {
            return Err(AddError::TooMany);
        }
        let length = u16::try_from(found.path.len()).map_err(|_| AddError::PathTooLong)?;
        let offset = u32::try_from(self.text.len()).map_err(|_| AddError::PathTooLong)?;
        u32::try_from(self.text.len() + found.path.len()).map_err(|_| AddError::PathTooLong)?;
        self.text.push_str(found.path);
        self.rows.push(Row {
            offset,
            length,
            kind: found.kind,
            size: found.size,
            mtime_ns: found.mtime_ns,
            device: found.device,
            inode: found.inode,
        });
        Ok(())
    }

    fn path_of(&self, row: &Row) -> &str {
        let start = row.offset as usize;
        // The offsets come from `add`, which wrote exactly this range.
        self.text
            .get(start..start + usize::from(row.length))
            .unwrap_or_default()
    }

    /// Puts the files in path order, so the same folders always give the same list and a path can be found by
    /// bisecting.
    pub(crate) fn sort(&mut self) {
        let text = &self.text;
        self.rows.sort_unstable_by(|a, b| {
            let path = |row: &Row| {
                let start = row.offset as usize;
                text.get(start..start + usize::from(row.length))
                    .unwrap_or_default()
            };
            path(a).cmp(path(b))
        });
    }

    /// How many files.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// No files.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// One file.
    pub fn get(&self, id: FileId) -> Option<FileRef<'_>> {
        self.rows.get(id.0 as usize).map(|row| self.view(row))
    }

    fn view(&self, row: &Row) -> FileRef<'_> {
        FileRef {
            path: Path::new(self.path_of(row)),
            size: row.size,
            mtime_ns: row.mtime_ns,
            device: row.device,
            inode: row.inode,
            kind: row.kind,
        }
    }

    /// All files, in path order.
    pub fn iter(&self) -> impl Iterator<Item = FileRef<'_>> + '_ {
        self.rows.iter().map(|row| self.view(row))
    }

    /// All files with their ids.
    pub fn iter_ids(&self) -> impl Iterator<Item = (FileId, FileRef<'_>)> + '_ {
        self.rows.iter().enumerate().map(|(index, row)| {
            // `add` refuses past `u32::MAX` bytes of text, and a row is at least a byte of it.
            (
                FileId(u32::try_from(index).unwrap_or(u32::MAX)),
                self.view(row),
            )
        })
    }

    /// The id of the file at `path`. Only after `sort`.
    pub fn find(&self, path: &Path) -> Option<FileId> {
        let wanted = path.to_str()?;
        self.rows
            .binary_search_by(|row| self.path_of(row).cmp(wanted))
            .ok()
            .and_then(|index| u32::try_from(index).ok())
            .map(FileId)
    }

    /// Bytes held: the paths and the entries.
    pub fn bytes_held(&self) -> usize {
        self.text.capacity() + self.rows.capacity() * std::mem::size_of::<Row>()
    }

    pub(crate) fn shrink(&mut self) {
        self.text.shrink_to_fit();
        self.rows.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str) -> Found<'_> {
        Found {
            path,
            size: 1,
            mtime_ns: 2,
            device: 3,
            inode: 4,
            kind: FileKind::Code,
        }
    }

    #[test]
    fn files_come_back_in_path_order_and_can_be_found() {
        let mut list = FileList::default();
        for path in ["/b/y.rs", "/a/x.rs", "/b/x.rs"] {
            list.add(&found(path), 10).unwrap();
        }
        list.sort();
        let paths: Vec<_> = list
            .iter()
            .map(|file| file.path.to_str().unwrap().to_owned())
            .collect();
        assert_eq!(paths, ["/a/x.rs", "/b/x.rs", "/b/y.rs"]);
        let id = list.find(Path::new("/b/x.rs")).unwrap();
        assert_eq!(list.get(id).unwrap().inode, 4);
        assert!(list.find(Path::new("/b/z.rs")).is_none());
    }

    #[test]
    fn the_limit_is_kept() {
        let mut list = FileList::default();
        list.add(&found("/a"), 1).unwrap();
        assert_eq!(list.add(&found("/b"), 1), Err(AddError::TooMany));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn a_row_is_forty_bytes() {
        assert_eq!(std::mem::size_of::<Row>(), 40);
    }
}
