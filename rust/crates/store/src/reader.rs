//! Reading an index from any number of processes while the writer works.
//!
//! A `Snapshot` is one SQLite read transaction (a frozen view of the database, as of its first read) together with the
//! vector file as that view describes it: the generation, and the committed rows. They are taken together, so a row
//! number from the database always means the same row in the mapped file. A snapshot is short-lived by design: while
//! one is open, SQLite can't recycle the log past it.

use crate::db::{self, DB_FILE, FILE_COLUMNS};
use crate::error::{Error, Result};
use crate::scan::{RowMask, VectorMap};
use crate::types::{Counts, FileInfo, KeywordHit, Stretch, Target};
use crate::vecfile;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many times a snapshot is taken again when the vector file it names has just been replaced by a compaction.
const SNAPSHOT_TRIES: u32 = 8;

pub struct Reader {
    dir: PathBuf,
    conn: Connection,
    fingerprint: String,
    /// The database file this reader opened. If the path names another file later, the index was set aside or replaced.
    db_id: Option<(u64, u64)>,
}

impl Reader {
    /// Opens the index in `dir` for reading. `fingerprint` is what the caller expects: another one is an error, and the
    /// reader leaves the index as it is (only a writer sets one aside).
    pub fn open(dir: &Path, fingerprint: &str) -> Result<Reader> {
        let path = dir.join(DB_FILE);
        if !path.exists() {
            return Err(Error::NotFound(dir.to_owned()));
        }
        let db_id = crate::lock::file_id_of(&path);
        let conn = db::open(&path, false)?;
        let reader = Reader {
            dir: dir.to_owned(),
            conn,
            fingerprint: fingerprint.to_owned(),
            db_id,
        };
        let tx = Transaction::new_unchecked(&reader.conn, TransactionBehavior::Deferred)?;
        reader.check(&tx)?;
        drop(tx);
        Ok(reader)
    }

    fn check(&self, conn: &Connection) -> Result<()> {
        let version = db::user_version(conn)?;
        if version == 0 {
            // The writer made the file and was killed before it got its tables. A reader waits for the writer to do it.
            return Err(Error::NotFound(self.dir.clone()));
        }
        if version > crate::schema::SCHEMA_VERSION {
            return Err(Error::NewerVersion {
                found: version,
                known: crate::schema::SCHEMA_VERSION,
            });
        }
        if version < crate::schema::SCHEMA_VERSION {
            return Err(Error::NeedsUpgrade {
                found: version,
                known: crate::schema::SCHEMA_VERSION,
            });
        }
        let found = db::meta(conn, "fingerprint")?.unwrap_or_default();
        if found != self.fingerprint {
            return Err(Error::FingerprintMismatch {
                found,
                expected: self.fingerprint.clone(),
            });
        }
        Ok(())
    }

    /// A consistent view of the index as it is now. Drop it as soon as the search is answered.
    pub fn snapshot(&mut self) -> Result<Snapshot<'_>> {
        let mut last = None;
        for attempt in 0..SNAPSHOT_TRIES {
            match self.try_snapshot() {
                Ok(s) => return Ok(s),
                // The file for the generation this view names is gone: a compaction replaced it after the view was
                // taken. The next view names the new one.
                Err(Retry::Gone(e)) => {
                    last = Some(e);
                    std::thread::sleep(Duration::from_millis(10 * u64::from(attempt + 1)));
                }
                Err(Retry::Fail(e)) => return Err(e),
            }
        }
        Err(last.unwrap_or(Error::Busy))
    }

    fn try_snapshot(&self) -> std::result::Result<Snapshot<'_>, Retry> {
        // The files this reader opened must still be the index's: a writer that set the index aside has put another
        // one in their place, and the vector file under the old name is not this database's.
        if self.db_id.is_some() && crate::lock::file_id_of(&self.dir.join(DB_FILE)) != self.db_id {
            return Err(Retry::Fail(Error::Replaced));
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)
            .map_err(|e| Retry::Fail(e.into()))?;
        self.check(&tx).map_err(Retry::Fail)?;
        let position = db::read_position(&tx).map_err(Retry::Fail)?;
        let (generation, rows) = (position.generation, position.rows);
        let path = vecfile::path_of(&self.dir, generation);
        let file = match OpenOptions::new().read(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Retry::Gone(Error::Corrupt {
                    detail: format!("{} is missing", path.display()),
                    set_aside: None,
                }));
            }
            Err(e) => {
                return Err(Retry::Fail(Error::io(
                    format!("opening {}", path.display()),
                    e,
                )));
            }
        };
        let header = vecfile::read_header(&file, &path).map_err(Retry::Fail)?;
        match header {
            Some(h) if h.generation == generation && h.fingerprint == self.fingerprint => {}
            _ => {
                return Err(Retry::Fail(Error::Corrupt {
                    detail: format!("{} doesn't match the index", path.display()),
                    set_aside: None,
                }));
            }
        }
        // Before anything is sized by the row count: is there a file that long?
        VectorMap::check_size(&file, &path, rows).map_err(Retry::Fail)?;
        let top: Option<i64> = tx
            .query_row("SELECT MAX(vec_row) FROM stretches", [], |r| r.get(0))
            .map_err(|e| Retry::Fail(e.into()))?;
        if let Some(top) = top
            && u64::try_from(top).map_or(true, |t| t >= rows)
        {
            return Err(Retry::Fail(Error::Corrupt {
                detail: format!("a stretch has row {top} of {rows}"),
                set_aside: None,
            }));
        }
        let rows_len = usize::try_from(rows)
            .map_err(|_| Retry::Fail(Error::Invalid("too many rows".into())))?;
        let mut dead = RowMask::empty(rows_len);
        // Rows nobody uses: dead ones, and those of contents no file points at (until they are purged).
        for sql in [
            "SELECT row FROM dead_rows",
            "SELECT s.vec_row FROM orphans o JOIN stretches s ON s.content = o.content WHERE s.vec_row IS NOT NULL",
        ] {
            let mut stmt = tx.prepare_cached(sql).map_err(|e| Retry::Fail(e.into()))?;
            let mut it = stmt.query([]).map_err(|e| Retry::Fail(e.into()))?;
            while let Some(r) = it.next().map_err(|e| Retry::Fail(e.into()))? {
                let row = r.get::<_, i64>(0).map_err(|e| Retry::Fail(e.into()))?;
                dead.set(db::row_of(row).map_err(Retry::Fail)?);
            }
        }
        // The rows of descriptions, which every scan leaves out of its statistics (DECISIONS 16). One read of the partial
        // index over them, one bit a row: as many as there are described documents, and no arithmetic.
        let mut apart = RowMask::empty(rows_len);
        {
            let mut stmt = tx
                .prepare_cached(
                    "SELECT vec_row FROM stretches WHERE first_line = 0 AND vec_row IS NOT NULL",
                )
                .map_err(|e| Retry::Fail(e.into()))?;
            let mut it = stmt.query([]).map_err(|e| Retry::Fail(e.into()))?;
            while let Some(r) = it.next().map_err(|e| Retry::Fail(e.into()))? {
                let row = r.get::<_, i64>(0).map_err(|e| Retry::Fail(e.into()))?;
                apart.set(db::row_of(row).map_err(Retry::Fail)?);
            }
        }
        let vectors = VectorMap::open(&file, &path, rows, dead, apart).map_err(Retry::Fail)?;
        Ok(Snapshot {
            tx,
            generation,
            vectors,
        })
    }

    /// For a status line and for checks that want the whole file read.
    pub fn integrity_check(&self) -> Result<Vec<String>> {
        db::integrity_check(&self.conn)
    }
}

enum Retry {
    Gone(Error),
    Fail(Error),
}

/// A frozen view: the database as of one moment, and the vector file's rows as of the same moment.
pub struct Snapshot<'r> {
    tx: Transaction<'r>,
    generation: u64,
    vectors: VectorMap,
}

impl Snapshot<'_> {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The vectors: a read-only map of the committed rows. The pages are the system's to drop and fetch again.
    pub fn vectors(&self) -> &VectorMap {
        &self.vectors
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        db::meta(&self.tx, key)
    }

    /// For a status line.
    pub fn counts(&self) -> Result<Counts> {
        db::counts(&self.tx)
    }

    /// Rows of the keyword index (one per file and per stretch). Reads the whole table: for checks, not a status line.
    pub fn keyword_rows(&self) -> Result<u64> {
        db::keyword_rows(&self.tx)
    }

    // ----- vectors ----------------------------------------------------------------------------------------------

    /// The stretch a row of the vector file belongs to.
    pub fn stretch_of_row(&self, row: usize) -> Result<Option<i64>> {
        Ok(self
            .tx
            .prepare_cached("SELECT id FROM stretches WHERE vec_row = ?1")?
            .query_row([i64::try_from(row).unwrap_or(-1)], |r| r.get(0))
            .optional()?)
    }

    /// The rows of the vector file that hold a stretch of a file under one of `folders` (and, when `kinds` is given, of
    /// one of those kinds): the filter of `VectorMap::nearest`. A folder is matched as a path prefix; to cover two
    /// spellings of one folder (`/var` and `/private/var`), pass both.
    pub fn folder_mask(&self, folders: &[String], kinds: Option<&[String]>) -> Result<RowMask> {
        if folders.iter().any(String::is_empty) {
            return Err(Error::Invalid("a folder is the empty string".into()));
        }
        let mut mask = RowMask::empty(self.vectors.rows());
        let kind_filter = match kinds {
            None => String::new(),
            Some([]) => " AND 0".to_owned(),
            Some(k) => format!(" AND f.kind IN ({})", vec!["?"; k.len()].join(",")),
        };
        let sql = format!(
            "SELECT s.vec_row FROM files f JOIN stretches s ON s.content = f.content
             WHERE f.path >= ? AND f.path < ? AND s.vec_row IS NOT NULL{kind_filter}"
        );
        let mut stmt = self.tx.prepare_cached(&sql)?;
        for folder in folders {
            let prefix = if folder.ends_with('/') {
                folder.clone()
            } else {
                format!("{folder}/")
            };
            // The first string after everything that starts with the prefix: its last byte, '/', raised to '0'.
            let mut end = prefix.clone();
            end.pop();
            end.push('0');
            let mut values: Vec<&str> = vec![&prefix, &end];
            if let Some(k) = kinds {
                values.extend(k.iter().map(String::as_str));
            }
            let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
            while let Some(r) = rows.next()? {
                mask.set(db::row_of(r.get::<_, i64>(0)?)?);
            }
        }
        Ok(mask)
    }

    // ----- stretches and files ----------------------------------------------------------------------------------

    /// A stretch with its text as written.
    pub fn stretch(&self, id: i64) -> Result<Option<Stretch>> {
        let found = self
            .tx
            .prepare_cached(
                "SELECT s.id, s.content, s.ordinal, s.first_line, s.last_line, s.vec_row,
                        coalesce(fts.original, fts.body)
                 FROM stretches s JOIN fts ON fts.rowid = s.id WHERE s.id = ?1",
            )?
            .query_row([id], |r| {
                Ok(Stretch {
                    id: r.get(0)?,
                    content: r.get(1)?,
                    ordinal: r.get(2)?,
                    first_line: r.get(3)?,
                    last_line: r.get(4)?,
                    vec_row: r
                        .get::<_, Option<i64>>(5)?
                        .map(|v| u64::try_from(v).unwrap_or(u64::MAX)),
                    text: r.get(6)?,
                })
            })
            .optional()?;
        Ok(found)
    }

    /// The first line (a PDF's page, the first with text) of the first real stretch of a content, not counting its
    /// description. `None` when it has none.
    pub fn first_line_of_content(&self, content: i64) -> Result<Option<u32>> {
        let n: Option<i64> = self
            .tx
            .prepare_cached(
                "SELECT MIN(first_line) FROM stretches WHERE content = ?1 AND first_line <> 0",
            )?
            .query_row([content], |r| r.get(0))?;
        Ok(n.and_then(|n| u32::try_from(n).ok()))
    }

    /// Up to `limit` stretch ids greater than `after`, in order: a way to walk every stretch of the snapshot.
    pub fn stretch_ids(&self, after: i64, limit: usize) -> Result<Vec<i64>> {
        let mut stmt = self
            .tx
            .prepare_cached("SELECT id FROM stretches WHERE id > ?1 ORDER BY id LIMIT ?2")?;
        let rows = stmt.query_map(params![after, limit.min(i64::MAX as usize) as i64], |r| {
            r.get(0)
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Every file that has this content: all the paths a search result can list.
    pub fn files_of_content(&self, content: i64) -> Result<Vec<FileInfo>> {
        db::files_of_content(&self.tx, content)
    }

    pub fn file(&self, id: i64) -> Result<Option<FileInfo>> {
        self.file_where("id = ?1", params![id])
    }

    pub fn file_by_path(&self, path: &str) -> Result<Option<FileInfo>> {
        self.file_where("path = ?1", params![path])
    }

    fn file_where(&self, condition: &str, p: impl rusqlite::Params) -> Result<Option<FileInfo>> {
        let mut stmt = self.tx.prepare_cached(&format!(
            "SELECT {FILE_COLUMNS} FROM files WHERE {condition}"
        ))?;
        let mut rows = stmt.query(p)?;
        match rows.next()? {
            Some(r) => Ok(Some(db::file_from_row(r)?)),
            None => Ok(None),
        }
    }

    // ----- keywords ---------------------------------------------------------------------------------------------

    /// Keyword search, as the Swift engine runs it: an FTS5 match, best first by bm25 with a word in a file's name
    /// weighing three times a word in its body. `query` is an FTS5 expression (`engine::query::fts_query` makes one).
    /// Hits are rows of the full-text index: the name or folders of one file, or a stretch, which every file of its
    /// content shares (`files_of_content`). Ties come out in SQLite's order, as they do in the original.
    pub fn keyword_search(&self, query: &str, limit: usize) -> Result<Vec<KeywordHit>> {
        let mut stmt = self.tx.prepare_cached(&format!(
            "SELECT fts.rowid, f.id, s.id, s.content, snippet(fts, 1, '«', '»', '…', 12), fts.original,
                    bm25(fts, {w})
             FROM fts
             LEFT JOIN files f ON f.name_row = fts.rowid
             LEFT JOIN stretches s ON s.id = fts.rowid
             WHERE fts MATCH ?1
               AND NOT EXISTS (SELECT 1 FROM orphans o WHERE o.content = s.content)
             ORDER BY bm25(fts, {w}) LIMIT ?2",
            w = crate::schema::BM25_WEIGHTS
        ))?;
        let mut rows = stmt.query(params![query, limit.min(i64::MAX as usize) as i64])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            let target = match (r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?) {
                (Some(file), _) => Target::Name { file },
                (None, Some(id)) => Target::Stretch {
                    id,
                    content: r.get(3)?,
                },
                (None, None) => {
                    return Err(Error::Corrupt {
                        detail: format!("keyword row {rowid} belongs to no file or stretch"),
                        set_aside: None,
                    });
                }
            };
            out.push(KeywordHit {
                rowid,
                score: r.get(6)?,
                target,
                snippet: r.get(4)?,
                original: r.get(5)?,
            });
        }
        Ok(out)
    }

    /// Whether `query` matches anything (`Searcher.isIndexed`).
    pub fn keyword_exists(&self, query: &str) -> Result<bool> {
        Ok(self
            .tx
            .prepare_cached(
                "SELECT 1 FROM fts LEFT JOIN stretches s ON s.id = fts.rowid
                 WHERE fts MATCH ?1
                   AND NOT EXISTS (SELECT 1 FROM orphans o WHERE o.content = s.content) LIMIT 1",
            )?
            .query_row([query], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Of the files `among`, those that `query` matches somewhere: in their name, or in any stretch of their content
    /// (`Searcher`'s word coverage). A model's description of a document is not counted: what the file says is one
    /// thing and what a model guessed of it another (DECISIONS 16; see [`Snapshot::files_matching_description`]).
    pub fn files_matching(&self, query: &str, among: &[i64]) -> Result<Vec<i64>> {
        self.files_matching_in(query, among, false)
    }

    /// Of the files `among`, those whose description (a stretch with first line 0) `query` matches.
    pub fn files_matching_description(&self, query: &str, among: &[i64]) -> Result<Vec<i64>> {
        self.files_matching_in(query, among, true)
    }

    fn files_matching_in(&self, query: &str, among: &[i64], description: bool) -> Result<Vec<i64>> {
        if among.is_empty() {
            return Ok(Vec::new());
        }
        let ids = among
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = if description {
            self.tx.prepare(&format!(
                "SELECT f.id FROM fts JOIN stretches s ON s.id = fts.rowid JOIN files f ON f.content = s.content
                 WHERE fts MATCH ?1 AND s.first_line = 0 AND f.id IN ({ids})"
            ))?
        } else {
            self.tx.prepare(&format!(
                "SELECT f.id FROM fts JOIN files f ON f.name_row = fts.rowid WHERE fts MATCH ?1 AND f.id IN ({ids})
                 UNION
                 SELECT f.id FROM fts JOIN stretches s ON s.id = fts.rowid JOIN files f ON f.content = s.content
                 WHERE fts MATCH ?1 AND s.first_line <> 0 AND f.id IN ({ids})"
            ))?
        };
        let rows = stmt.query_map([query], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Of the files `among`, those with a stretch of their own words (a name or a description never counts) where
    /// `expression` (made by [`crate::near_expression`]) matches, each with the first such stretch found. FTS5 works out
    /// the match over every stretch that has the words before the `IN` list narrows it, so the cost follows the index,
    /// not `among` (measured in DECISIONS, 2026-12-13).
    pub fn files_matching_together(
        &self,
        expression: &str,
        among: &[i64],
    ) -> Result<Vec<(i64, i64)>> {
        if among.is_empty() {
            return Ok(Vec::new());
        }
        let ids = among
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = self.tx.prepare(&format!(
            "SELECT f.id, s.id FROM fts JOIN stretches s ON s.id = fts.rowid JOIN files f ON f.content = s.content
             WHERE fts MATCH ?1 AND s.first_line <> 0 AND f.id IN ({ids}) ORDER BY s.id"
        ))?;
        let rows = stmt.query_map([expression], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out: Vec<(i64, i64)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let (file, stretch) = row?;
            if seen.insert(file) {
                out.push((file, stretch));
            }
        }
        Ok(out)
    }

    /// Of the stretches `ids`, those that are a model's description of their document.
    pub fn description_stretches(&self, ids: &[i64]) -> Result<std::collections::HashSet<i64>> {
        let mut out = std::collections::HashSet::new();
        for part in ids.chunks(500) {
            let marks = vec!["?"; part.len()].join(",");
            let mut stmt = self.tx.prepare(&format!(
                "SELECT id FROM stretches WHERE first_line = 0 AND id IN ({marks})"
            ))?;
            let found = stmt.query_map(rusqlite::params_from_iter(part), |r| r.get::<_, i64>(0))?;
            for id in found {
                out.insert(id?);
            }
        }
        Ok(out)
    }
}
