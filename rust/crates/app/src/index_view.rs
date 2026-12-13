//! What this program needs to ask the index that `store` has no call for yet, asked through a second, read-only
//! connection to the same `engine.sqlite`. It reads the tables as `store/src/schema.rs` documents them and writes
//! nothing. Each question is one of these gaps, to be turned into a `store` call when that crate is next opened:
//!
//! - `known_files` / `known_under`: the files the index knows, for `crawl::compare` and `Plan::changes_for`;
//! - `rows_of_content`, `contents_of_rows`: which vector rows belong to a content (a search needs the best row of a
//!   content that only its words found, and the content of every row it scored);
//! - `files_under`: a folder's files by state (the `summaries` op, the dump of the tests).

use crate::error::{Error, Result};
use crawl::Known;
use rusqlite::{Connection, OpenFlags, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Rows asked for at a time when walking every file.
const PAGE: usize = 2000;

/// A read-only connection to the index.
pub struct IndexView {
    conn: Connection,
}

/// A file as the index has it, for listings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Where.
    pub path: String,
    /// "code", "doc".
    pub kind: String,
    /// "pending", "done", ...
    pub state: String,
    /// Why, for a skipped or failed one.
    pub detail: Option<String>,
}

/// path, kind, state, detail, content hash, content variant.
pub type FileRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn sql(e: rusqlite::Error) -> Error {
    Error::Store(store::Error::from(e))
}

/// One page of [`IndexView::code_files_after`].
#[derive(Debug, Default)]
pub struct CodePage {
    /// Path and content hash of the files that have a usable one, in path order.
    pub files: Vec<(String, [u8; 32])>,
    /// The last path the query returned, with or without a usable hash: the next page goes after it.
    pub last: Option<String>,
    /// The query returned as many rows as it was asked for (there may be more), counted before any was dropped.
    pub full: bool,
}

impl IndexView {
    /// Opens the index in `dir` for reading. It must exist.
    pub fn open(dir: &Path) -> Result<IndexView> {
        let path = dir.join("engine.sqlite");
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(sql)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(sql)?;
        Ok(IndexView { conn })
    }

    /// The fingerprint the index was made with.
    pub fn fingerprint(&self) -> Result<Option<String>> {
        self.meta("fingerprint")
    }

    /// One of the index's notes.
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT value FROM meta WHERE key = ?1")
            .map_err(sql)?;
        let mut rows = stmt.query([key]).map_err(sql)?;
        match rows.next().map_err(sql)? {
            Some(row) => Ok(Some(row.get(0).map_err(sql)?)),
            None => Ok(None),
        }
    }

    /// Every file the index knows, in path order, a page at a time (no list of all of them is held).
    pub fn known_files(&self) -> KnownFiles<'_> {
        KnownFiles {
            view: self,
            after: None,
            page: Vec::new().into_iter(),
            done: false,
            failed: None,
        }
    }

    fn page_after(&self, after: Option<&str>) -> Result<Vec<(String, Known)>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT path, size, mtime_ns, device, inode FROM files WHERE path > ?1 ORDER BY path LIMIT ?2",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![after.unwrap_or(""), PAGE as i64], known_row)
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// The files known at `path` or under it (`path` a file or a folder).
    pub fn known_under(&self, path: &Path) -> Result<Vec<Known>> {
        let text = path.to_string_lossy();
        let folder = if text.ends_with('/') {
            text.to_string()
        } else {
            format!("{text}/")
        };
        let end = format!("{folder}\u{10FFFF}");
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT path, size, mtime_ns, device, inode FROM files
                 WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![text.as_ref(), folder, end], known_row)
            .map_err(sql)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sql)?.1);
        }
        Ok(out)
    }

    /// How many stretches a content has, and the last line of the last one.
    pub fn shape_of_content(&self, content: i64) -> Result<(usize, u32)> {
        let mut stmt = self
            .conn
            .prepare_cached(
                // A description (the stretch with the description line) is not a chunk or a page of the file: "Part 2 of 3"
                // and "463 pages" count the file's own.
                "SELECT count(*), coalesce(max(last_line), 0) FROM stretches WHERE content = ?1 AND first_line <> 0",
            )
            .map_err(sql)?;
        let (n, last): (i64, i64) = stmt
            .query_row([content], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        Ok((
            usize::try_from(n).unwrap_or(0),
            u32::try_from(last).unwrap_or(0),
        ))
    }

    /// The vector rows of a content, in the order of its stretches.
    pub fn rows_of_content(&self, content: i64) -> Result<Vec<u64>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT vec_row FROM stretches WHERE content = ?1 AND vec_row IS NOT NULL ORDER BY ordinal",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([content], |r| r.get::<_, i64>(0))
            .map_err(sql)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(u64::try_from(row.map_err(sql)?).unwrap_or(0));
        }
        Ok(out)
    }

    /// The stretches of one content that match `phrase` (an FTS5 expression), by line, with their text as written: where
    /// a name looked up is defined (`Searcher.codePlace`). At most 300.
    pub fn stretches_matching(
        &self,
        content: i64,
        phrase: &str,
    ) -> Result<Vec<(i64, u32, String)>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT s.id, s.first_line, coalesce(fts.original, fts.body) FROM fts
                 JOIN stretches s ON s.id = fts.rowid
                 WHERE fts MATCH ?1 AND s.content = ?2 ORDER BY s.first_line LIMIT 300",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(rusqlite::params![phrase, content], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(sql)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, line, text) = row.map_err(sql)?;
            out.push((id, u32::try_from(line).unwrap_or(0), text));
        }
        Ok(out)
    }

    /// Code files that have a content (done or partly done), by path after `after`, at most `limit`: a page of the walk
    /// the structure level makes; nothing is kept between pages.
    pub fn code_files_after(&self, after: &str, limit: usize) -> Result<CodePage> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT f.path, c.hash FROM files f JOIN contents c ON c.id = f.content
                 WHERE f.path > ?1 AND f.kind = 'code' AND f.state IN ('done', 'partial')
                 ORDER BY f.path LIMIT ?2",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![after, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })
            .map_err(sql)?;
        let mut page = CodePage::default();
        let mut rows_read = 0usize;
        for row in rows {
            let (path, hash) = row.map_err(sql)?;
            rows_read += 1;
            page.last = Some(path.clone());
            // A hash that is not 32 bytes is not one this program wrote: the file has no key, so it has no outline. It
            // still counts as a row of the page and the walk goes on after it.
            if let Ok(hash) = <[u8; 32]>::try_from(hash) {
                page.files.push((path, hash));
            }
        }
        page.full = rows_read >= limit;
        Ok(page)
    }

    /// What the walk of the structure level would look at, in two numbers that change when it has new work: the
    /// highest content id (an edited file has a new content) and the number of code files with a content (a file added
    /// or taken away). Two small queries; nothing is read from the files.
    pub fn code_mark(&self) -> Result<(i64, u64)> {
        let contents: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM contents", [], |r| {
                r.get(0)
            })
            .map_err(sql)?;
        let files: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE kind = 'code' AND state IN ('done', 'partial')",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        Ok((contents, u64::try_from(files).unwrap_or(0)))
    }

    /// The ids of the first `limit` files that have this content, lowest first.
    pub fn file_ids_of_content(&self, content: i64, limit: usize) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM files WHERE content = ?1 ORDER BY id LIMIT ?2")
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![content, limit as i64], |r| r.get::<_, i64>(0))
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// The hash of the content a file at `path` has.
    pub fn hash_of_path(&self, path: &str) -> Result<Option<[u8; 32]>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT c.hash FROM files f JOIN contents c ON c.id = f.content WHERE f.path = ?1",
            )
            .map_err(sql)?;
        let mut rows = stmt.query([path]).map_err(sql)?;
        match rows.next().map_err(sql)? {
            Some(row) => Ok(<[u8; 32]>::try_from(row.get::<_, Vec<u8>>(0).map_err(sql)?).ok()),
            None => Ok(None),
        }
    }

    /// The contents with these bytes' hash (one for each variant the bytes were read as).
    pub fn contents_with_hash(&self, hash: &[u8; 32]) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM contents WHERE hash = ?1 ORDER BY id")
            .map_err(sql)?;
        let rows = stmt
            .query_map([hash.as_slice()], |r| r.get::<_, i64>(0))
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// A content's stretches in order: id, first line, last line.
    pub fn stretch_spans(&self, content: i64) -> Result<Vec<(i64, u32, u32)>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, first_line, last_line FROM stretches WHERE content = ?1 ORDER BY ordinal",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([content], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                    u32::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                ))
            })
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// The content each of `rows` belongs to.
    pub fn contents_of_rows(&self, rows: &[u64]) -> Result<HashMap<u64, i64>> {
        let mut out = HashMap::with_capacity(rows.len());
        for part in rows.chunks(500) {
            let marks = vec!["?"; part.len()].join(",");
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT vec_row, content FROM stretches WHERE vec_row IN ({marks})"
                ))
                .map_err(sql)?;
            let values: Vec<i64> = part.iter().map(|&r| r as i64).collect();
            let found = stmt
                .query_map(rusqlite::params_from_iter(values), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(sql)?;
            for item in found {
                let (row, content) = item.map_err(sql)?;
                out.insert(u64::try_from(row).unwrap_or(0), content);
            }
        }
        Ok(out)
    }

    /// Of `rows`, those that hold a model's description of a document (a stretch with first line 0).
    pub fn description_rows(&self, rows: &[u64]) -> Result<std::collections::HashSet<u64>> {
        let mut out = std::collections::HashSet::new();
        for part in rows.chunks(500) {
            let marks = vec!["?"; part.len()].join(",");
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT vec_row FROM stretches WHERE first_line = 0 AND vec_row IN ({marks})"
                ))
                .map_err(sql)?;
            let values: Vec<i64> = part.iter().map(|&r| r as i64).collect();
            let found = stmt
                .query_map(rusqlite::params_from_iter(values), |r| r.get::<_, i64>(0))
                .map_err(sql)?;
            for item in found {
                out.insert(u64::try_from(item.map_err(sql)?).unwrap_or(0));
            }
        }
        Ok(out)
    }

    /// The vector rows of every description (a stretch with first line 0): one for each described document, so as many
    /// as there are documents and no more.
    pub fn all_description_rows(&self) -> Result<Vec<u64>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT vec_row FROM stretches WHERE first_line = 0 AND vec_row IS NOT NULL",
            )
            .map_err(sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0)).map_err(sql)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(u64::try_from(row.map_err(sql)?).unwrap_or(0));
        }
        Ok(out)
    }

    /// Calls `each` with the files under `folder` (a prefix), by path, one at a time: nothing is kept.
    pub fn each_under(&self, folder: &str, mut each: impl FnMut(Listed)) -> Result<()> {
        let prefix = if folder.ends_with('/') {
            folder.to_owned()
        } else {
            format!("{folder}/")
        };
        let end = format!("{prefix}\u{10FFFF}");
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT path, kind, state, detail FROM files WHERE path >= ?1 AND path < ?2 ORDER BY path",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![prefix, end], |r| {
                Ok(Listed {
                    path: r.get(0)?,
                    kind: r.get(1)?,
                    state: r.get(2)?,
                    detail: r.get(3)?,
                })
            })
            .map_err(sql)?;
        for row in rows {
            each(row.map_err(sql)?);
        }
        Ok(())
    }

    /// The files under `folder` (a prefix), by path.
    pub fn files_under(&self, folder: &str) -> Result<Vec<Listed>> {
        let prefix = if folder.ends_with('/') {
            folder.to_owned()
        } else {
            format!("{folder}/")
        };
        let end = format!("{prefix}\u{10FFFF}");
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT path, kind, state, detail FROM files WHERE path >= ?1 AND path < ?2 ORDER BY path",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map(params![prefix, end], |r| {
                Ok(Listed {
                    path: r.get(0)?,
                    kind: r.get(1)?,
                    state: r.get(2)?,
                    detail: r.get(3)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// Every stretch with what the dump needs: content hash (hex), variant, title, ordinal, lines, vector row, text.
    pub fn stretch_dump(&self) -> Result<Vec<DumpedStretch>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT lower(hex(c.hash)), c.variant, coalesce(c.title, ''), s.ordinal, s.first_line, s.last_line,
                        s.vec_row, coalesce(fts.original, fts.body, '')
                 FROM contents c JOIN stretches s ON s.content = c.id LEFT JOIN fts ON fts.rowid = s.id
                 ORDER BY c.hash, c.variant, s.ordinal",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(DumpedStretch {
                    hash: r.get(0)?,
                    variant: r.get(1)?,
                    title: r.get(2)?,
                    ordinal: r.get(3)?,
                    first: r.get(4)?,
                    last: r.get(5)?,
                    row: r
                        .get::<_, Option<i64>>(6)?
                        .map(|v| u64::try_from(v).unwrap_or(0)),
                    text: r.get(7)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    /// Every file with the hash and variant of its content: what the dump compares.
    pub fn file_dump(&self) -> Result<Vec<FileRow>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.path, f.kind, f.state, f.detail, lower(hex(c.hash)), c.variant
                 FROM files f LEFT JOIN contents c ON c.id = f.content ORDER BY f.path",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }
}

/// One stretch in a dump.
#[derive(Debug, Clone)]
pub struct DumpedStretch {
    /// The content's hash, hex.
    pub hash: String,
    /// Its variant.
    pub variant: String,
    /// Its title.
    pub title: String,
    /// Place in the content.
    pub ordinal: i64,
    /// First line.
    pub first: i64,
    /// Last line.
    pub last: i64,
    /// Its vector row, if it has a vector.
    pub row: Option<u64>,
    /// Its text.
    pub text: String,
}

fn known_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Known)> {
    let path: String = r.get(0)?;
    Ok((
        path.clone(),
        Known {
            path: PathBuf::from(path),
            size: u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
            mtime_ns: r.get(2)?,
            device: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
            inode: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
        },
    ))
}

/// The files of the index, one page at a time.
pub struct KnownFiles<'a> {
    view: &'a IndexView,
    after: Option<String>,
    page: std::vec::IntoIter<(String, Known)>,
    done: bool,
    failed: Option<Error>,
}

impl KnownFiles<'_> {
    /// The error that ended the walk early, if one did. A walk that failed must not be taken for the whole list: files
    /// missing from it would look gone.
    pub fn take_error(&mut self) -> Option<Error> {
        self.failed.take()
    }
}

impl Iterator for KnownFiles<'_> {
    type Item = Known;

    fn next(&mut self) -> Option<Known> {
        loop {
            if let Some((path, known)) = self.page.next() {
                self.after = Some(path);
                return Some(known);
            }
            if self.done {
                return None;
            }
            match self.view.page_after(self.after.as_deref()) {
                Ok(rows) => {
                    self.done = rows.len() < PAGE;
                    self.page = rows.into_iter();
                }
                Err(e) => {
                    self.done = true;
                    self.failed = Some(e);
                    return None;
                }
            }
        }
    }
}
