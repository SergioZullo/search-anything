//! Everything that only looks. A [`crate::Writer`] has all of it too (it dereferences to a `Reader`).

use crate::error::{Error, Result};
use crate::limits::{BUSY_TIMEOUT_SECS, MAX_NEEDS_KEYS, MAX_OVERLAPPING, READER_CACHE_KIB};
use crate::schema::SCHEMA_VERSION;
use crate::types::{Config, ContentKey, Stats};
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;
use std::time::Duration;

/// A connection to `summaries.sqlite` that can read it: any number, in any process, while a writer writes. It never
/// changes or moves anything, even when the file is damaged: it says [`Error::Corrupt`] and the next
/// [`crate::Writer::open`] sets the file aside.
pub struct Reader {
    pub(crate) conn: Connection,
    pub(crate) config: Config,
}

/// `PRAGMA user_version` of a file that has no tables yet (made and killed before its schema was committed).
pub(crate) const EMPTY: i64 = 0;

/// Opens the file, as a writer or as a reader. A writer makes it if it isn't there, and switches it to WAL.
pub(crate) fn open_connection(path: &Path, writer: bool, cache_kib: i64) -> Result<Connection> {
    let is_new = std::fs::metadata(path).map_or(true, |m| m.len() == 0);
    let flags = if writer {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(Duration::from_secs(BUSY_TIMEOUT_SECS))?;
    conn.pragma_update(None, "cache_size", -cache_kib)?;
    if writer {
        if is_new {
            // Takes back freed pages a few at a time (a collection), instead of a file that only ever grows. Chosen
            // before the switch to WAL, which writes the first page, and before the first table.
            conn.pragma_update(None, "auto_vacuum", 2)?;
        }
        // Two processes opening a new file at once can get "locked" from the switch to WAL even with a timeout; the
        // writer lock makes that rare, and a few tries cover the rest.
        let mut tries = 0;
        loop {
            match conn.pragma_update(None, "journal_mode", "WAL") {
                Ok(()) => break,
                Err(e) => {
                    let e = Error::from(e);
                    if tries >= 50 || !matches!(e, Error::Busy) {
                        return Err(e);
                    }
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "journal_size_limit", crate::limits::WAL_SIZE_LIMIT)?;
    }
    Ok(conn)
}

pub(crate) fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

pub(crate) fn check_config(config: &Config) -> Result<()> {
    if config.dim == 0 || config.dim > crate::limits::MAX_DIM {
        return Err(Error::Invalid(format!(
            "a vector has between 1 and {} numbers, not {}",
            crate::limits::MAX_DIM,
            config.dim
        )));
    }
    if config.model.len() != 64 || !config.model.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid(
            "the model is named by its SHA-256, 64 hex digits".into(),
        ));
    }
    Ok(())
}

impl Reader {
    /// Opens `summaries.sqlite` in `dir` for reading. [`Error::NotFound`] when there is none (or it never got its tables),
    /// [`Error::Corrupt`] when it is damaged, [`Error::NewerVersion`] or [`Error::OlderVersion`] when it is of another
    /// schema.
    pub fn open(dir: &Path, config: Config) -> Result<Reader> {
        check_config(&config)?;
        let path = dir.join(crate::DB_FILE);
        if !path.exists() {
            return Err(Error::NotFound(dir.to_owned()));
        }
        let conn = open_connection(&path, false, READER_CACHE_KIB)?;
        let found = user_version(&conn)?;
        if found == EMPTY {
            return Err(Error::NotFound(dir.to_owned()));
        }
        if found > SCHEMA_VERSION {
            return Err(Error::NewerVersion {
                found,
                known: SCHEMA_VERSION,
            });
        }
        if found < SCHEMA_VERSION {
            return Err(Error::OlderVersion {
                found,
                known: SCHEMA_VERSION,
            });
        }
        Ok(Reader { conn, config })
    }

    /// Which of `keys` are not done and not given up on (at this configuration): the indexes into `keys`, in order. At
    /// most [`MAX_NEEDS_KEYS`] keys a call ([`Error::Invalid`] past it).
    pub fn needs(&self, keys: &[ContentKey]) -> Result<Vec<usize>> {
        if keys.len() > MAX_NEEDS_KEYS {
            return Err(Error::Invalid(format!(
                "{} keys in one call; at most {MAX_NEEDS_KEYS}",
                keys.len()
            )));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT state FROM contents
             WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5",
        )?;
        let mut wanted = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let state: Option<i64> = stmt
                .query_row(
                    params![
                        &key.hash[..],
                        key.variant,
                        self.version(),
                        self.config.model,
                        self.prompt()
                    ],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })?;
            if state.is_none_or(|s| s == 0) {
                wanted.push(i);
            }
        }
        Ok(wanted)
    }

    /// The ordinals of the methods of `key` that already have a summary, in order: what a content that was stopped half
    /// way has.
    pub fn have(&self, key: &ContentKey) -> Result<Vec<u32>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT ordinal FROM summaries
             WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5
             ORDER BY ordinal LIMIT 100000",
        )?;
        let rows = stmt.query_map(
            params![
                &key.hash[..],
                key.variant,
                self.version(),
                self.config.model,
                self.prompt()
            ],
            |r| r.get::<_, i64>(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                u32::try_from(row?)
                    .map_err(|_| Error::Corrupt("an ordinal out of range".into()))?,
            );
        }
        Ok(out)
    }

    /// The vectors (float16, little-endian, `dim` numbers each) of the summaries of `key` whose lines overlap
    /// `first_line..=last_line` (the ends count), in line order. A summary with no vector yet is not in it. At most
    /// [`MAX_OVERLAPPING`].
    pub fn overlapping(
        &self,
        key: &ContentKey,
        first_line: u32,
        last_line: u32,
    ) -> Result<Vec<Vec<u8>>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT vector FROM summaries
             WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5
               AND vector IS NOT NULL AND first_line <= ?7 AND last_line >= ?6
             ORDER BY first_line, ordinal LIMIT ?8",
        )?;
        let rows = stmt.query_map(
            params![
                &key.hash[..],
                key.variant,
                self.version(),
                self.config.model,
                self.prompt(),
                i64::from(first_line),
                i64::from(last_line),
                MAX_OVERLAPPING as i64
            ],
            |r| r.get::<_, Vec<u8>>(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            let blob = row?;
            if blob.len() != self.config.dim * 2 {
                return Err(Error::Corrupt(format!(
                    "a vector of {} bytes where {} were expected",
                    blob.len(),
                    self.config.dim * 2
                )));
            }
            out.push(blob);
        }
        Ok(out)
    }

    /// What the file holds at this configuration.
    pub fn stats(&self) -> Result<Stats> {
        let n = |sql: &str| -> Result<u64> {
            let v: i64 = self.conn.query_row(
                sql,
                params![self.version(), self.config.model, self.prompt()],
                |r| r.get(0),
            )?;
            Ok(v.max(0) as u64)
        };
        let mine = "version = ?1 AND model = ?2 AND prompt = ?3";
        Ok(Stats {
            summaries: n(&format!("SELECT COUNT(*) FROM summaries WHERE {mine}"))?,
            embedded: n(&format!(
                "SELECT COUNT(*) FROM summaries WHERE {mine} AND vector IS NOT NULL"
            ))?,
            contents_done: n(&format!(
                "SELECT COUNT(*) FROM contents WHERE {mine} AND state = 1"
            ))?,
            given_up: n(&format!(
                "SELECT COUNT(*) FROM contents WHERE {mine} AND state = 2"
            ))?,
            short: n(&format!(
                "SELECT COALESCE(SUM(short), 0) FROM contents WHERE {mine} AND state = 1"
            ))?,
        })
    }

    pub(crate) fn version(&self) -> i64 {
        i64::from(self.config.outline_version)
    }

    pub(crate) fn prompt(&self) -> i64 {
        i64::from(self.config.prompt)
    }
}
