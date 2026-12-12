//! Everything that only looks. A [`crate::Writer`] has all of it too (it dereferences to a `Reader`).

use crate::codec::{decode_list, kind_from, why_from};
use crate::error::{Error, Result};
use crate::limits::{
    BUSY_TIMEOUT_SECS, MAX_NEEDS_KEYS, MAX_RANKED_MATCHES, MAX_SEARCH_LIMIT, READER_CACHE_KIB,
};
use crate::schema::{SCHEMA_VERSION, bm25_call};
use crate::types::{Config, ContentKey, Found, Hit, Stats, Status, SymbolAt};
use crate::words::match_text;
use outline::{Outline, Symbol};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;
use std::time::Duration;

/// A connection to `symbols.sqlite` that can read it: any number, in any process, while a writer writes.
///
/// A reader never changes or moves anything, even when the file is damaged: it says [`Error::Corrupt`] and the next
/// [`crate::Writer::open`] sets the file aside.
pub struct Reader {
    pub(crate) conn: Connection,
    pub(crate) outline_version: i64,
}

/// `PRAGMA user_version` of a file that has no tables yet (made and killed before its schema was committed).
pub(crate) const EMPTY: i64 = 0;

/// Opens the file, as a writer or as a reader. A writer makes it if it isn't there, and switches it to WAL.
pub(crate) fn open_connection(path: &Path, writer: bool, cache_kib: i64) -> Result<Connection> {
    // A file that is not there, or is there with nothing in it, is new: it takes its page handling now.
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
            // Takes back freed pages a few at a time (`collect`), instead of a file that only ever grows. It has to be
            // chosen before the switch to WAL, which writes the file's first page, and before the first table.
            conn.pragma_update(None, "auto_vacuum", 2)?;
        }
        // Two processes opening a new file at once can get "locked" from the switch to WAL even with a timeout (SQLite's
        // rule against deadlocks). The writer lock makes that rare, and a few tries cover the rest.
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
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_size_limit", crate::limits::WAL_SIZE_LIMIT)?;
    }
    Ok(conn)
}

pub(crate) fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

fn hash_param(key: &ContentKey) -> &[u8] {
    &key.hash[..]
}

fn count(conn: &Connection, sql: &str, version: i64) -> Result<u64> {
    let n: i64 = conn.query_row(sql, [version], |r| r.get(0))?;
    Ok(n.max(0) as u64)
}

impl Reader {
    /// Opens `symbols.sqlite` in `dir` for reading. [`Error::NotFound`] when there is none (or it never got its tables),
    /// [`Error::Corrupt`] when it is damaged, [`Error::NewerVersion`] or [`Error::OlderVersion`] when it is of another
    /// schema.
    pub fn open(dir: &Path, config: Config) -> Result<Reader> {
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
        Ok(Reader {
            conn,
            outline_version: i64::from(config.outline_version),
        })
    }

    /// Which of `keys` have no outline at this outline version and are not given up on: the indexes into `keys`, in
    /// order. At most [`MAX_NEEDS_KEYS`] keys a call ([`Error::Invalid`] past it); the caller asks again for the next
    /// ones. A key twice in `keys` is answered twice.
    pub fn needs(&self, keys: &[ContentKey]) -> Result<Vec<usize>> {
        if keys.len() > MAX_NEEDS_KEYS {
            return Err(Error::Invalid(format!(
                "{} keys in one call; at most {MAX_NEEDS_KEYS}",
                keys.len()
            )));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM outlines WHERE hash = ?1 AND variant = ?2 AND version = ?3)
                 OR EXISTS(SELECT 1 FROM failures WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND given_up = 1)",
        )?;
        let mut wanted = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let have: bool = stmt.query_row(
                params![hash_param(key), key.variant, self.outline_version],
                |r| r.get(0),
            )?;
            if !have {
                wanted.push(i);
            }
        }
        Ok(wanted)
    }

    /// What is known about one content at this outline version.
    pub fn status(&self, key: &ContentKey) -> Result<Status> {
        let tx = self.conn.unchecked_transaction()?;
        let args = params![hash_param(key), key.variant, self.outline_version];
        let stored: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM outlines WHERE hash = ?1 AND variant = ?2 AND version = ?3)",
            args,
            |r| r.get(0),
        )?;
        if stored {
            return Ok(Status::Outlined);
        }
        let failure: Option<(i64, i64, bool)> = self
            .conn
            .query_row(
                "SELECT tries, reason, given_up FROM failures WHERE hash = ?1 AND variant = ?2 AND version = ?3",
                args,
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match failure {
            None => Status::Unknown,
            Some((tries, _, false)) => Status::Trying {
                tries: u32::try_from(tries).unwrap_or(u32::MAX),
            },
            Some((_, reason, true)) => Status::NotOutlined {
                reason: why_from(reason)?,
            },
        })
    }

    /// The outline of a content, equal to the one that was put. `None` when there is none at this outline version
    /// (never put, collected, given up on).
    pub fn get(&self, key: &ContentKey) -> Result<Option<Outline>> {
        // One snapshot for the head and the symbols: a commit between the two can't mix two outlines.
        let tx = self.conn.unchecked_transaction()?;
        let head = self
            .conn
            .query_row(
                "SELECT id, complete, why, errors, error_bytes, lines, imports FROM outlines
                 WHERE hash = ?1 AND variant = ?2 AND version = ?3",
                params![hash_param(key), key.variant, self.outline_version],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, u32>(3)?,
                        r.get::<_, u32>(4)?,
                        r.get::<_, u32>(5)?,
                        r.get::<_, Vec<u8>>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, complete, why, errors, error_bytes, lines, imports)) = head else {
            return Ok(None);
        };
        let mut stmt = tx.prepare_cached(
            "SELECT ordinal, kind, name, qualified, parent, signature, bases, attributes, modifiers, doc,
                    first_line, last_line, body_first_line
             FROM symbols WHERE outline = ?1 ORDER BY ordinal",
        )?;
        let mut rows = stmt.query([id])?;
        let mut symbols: Vec<Symbol> = Vec::new();
        while let Some(r) = rows.next()? {
            let ordinal: i64 = r.get(0)?;
            if usize::try_from(ordinal).ok() != Some(symbols.len()) {
                return Err(Error::Corrupt(format!(
                    "an outline has no symbol number {}",
                    symbols.len()
                )));
            }
            symbols.push(Symbol {
                kind: kind_from(r.get(1)?)?,
                name: r.get(2)?,
                qualified_name: r.get(3)?,
                parent: r.get(4)?,
                signature: r.get(5)?,
                bases: decode_list(&r.get::<_, Vec<u8>>(6)?)?,
                attributes: decode_list(&r.get::<_, Vec<u8>>(7)?)?,
                modifiers: decode_list(&r.get::<_, Vec<u8>>(8)?)?,
                doc: r.get(9)?,
                first_line: r.get(10)?,
                last_line: r.get(11)?,
                body_first_line: r.get(12)?,
            });
        }
        Ok(Some(Outline {
            symbols,
            imports: decode_list(&imports)?,
            complete,
            why: why.map(why_from).transpose()?,
            errors,
            error_bytes,
            lines,
        }))
    }

    /// How many symbols of `kind` an outline has that span at least `min_lines` lines (first and last line counted), for
    /// a content at this outline version; 0 when it has no outline. Answered from the index; the outline is not read.
    /// What the purpose level counts to say how many methods it has to describe.
    pub fn count_spans(
        &self,
        key: &ContentKey,
        kind: outline::Kind,
        min_lines: u32,
    ) -> Result<u64> {
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM outlines o JOIN symbols s ON s.outline = o.id
             WHERE o.hash = ?1 AND o.variant = ?2 AND o.version = ?3 AND s.kind = ?4
               AND s.last_line - s.first_line + 1 >= ?5",
            )?
            .query_row(
                params![
                    hash_param(key),
                    key.variant,
                    self.outline_version,
                    crate::codec::kind_code(kind),
                    i64::from(min_lines)
                ],
                |r| r.get(0),
            )?;
        Ok(n.max(0) as u64)
    }

    /// The innermost symbol that holds `line` (1-based): of those whose first and last line enclose it, the one with
    /// the fewest lines; of equal extent, the one that comes later in the outline (the one inside). `None` between
    /// symbols and outside them, and for a content with no outline. Answered from the index on lines, over at most
    /// `outline::MAX_SYMBOLS` entries of one outline; the outline is not read.
    pub fn symbol_at(&self, key: &ContentKey, line: u32) -> Result<Option<SymbolAt>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.ordinal, s.qualified, s.kind, s.first_line, s.last_line
             FROM outlines o JOIN symbols s ON s.outline = o.id
             WHERE o.hash = ?1 AND o.variant = ?2 AND o.version = ?3 AND s.first_line <= ?4 AND s.last_line >= ?4
             ORDER BY s.last_line - s.first_line ASC, s.ordinal DESC LIMIT 1",
        )?;
        let found = stmt
            .query_row(
                params![
                    hash_param(key),
                    key.variant,
                    self.outline_version,
                    i64::from(line)
                ],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, u32>(3)?,
                        r.get::<_, u32>(4)?,
                    ))
                },
            )
            .optional()?;
        found
            .map(|(ordinal, qualified_name, kind, first_line, last_line)| {
                Ok(SymbolAt {
                    ordinal,
                    qualified_name,
                    kind: kind_from(kind)?,
                    first_line,
                    last_line,
                })
            })
            .transpose()
    }

    /// Symbols that match any of `words`, best first, at most `limit` (1 to [`MAX_SEARCH_LIMIT`]). Each word is
    /// searched as it is and, for a camelCase one, split into its parts; the weights of the columns are in
    /// [`crate::BM25_WEIGHTS`]. At most [`crate::MAX_QUERY_WORDS`] words are used (`Found::cut`). Nothing a person
    /// types is syntax. Only symbols of outlines at this outline version are found, and at most [`MAX_RANKED_MATCHES`] matches are ranked (`Found::capped`).
    pub fn search(&self, words: &[&str], limit: usize) -> Result<Found> {
        self.search_ranking(words, limit, MAX_RANKED_MATCHES)
    }

    /// [`Reader::search`] with the number of matches that are ranked given (a test uses a small one).
    pub(crate) fn search_ranking(
        &self,
        words: &[&str],
        limit: usize,
        ranked: usize,
    ) -> Result<Found> {
        if limit == 0 || limit > MAX_SEARCH_LIMIT {
            return Err(Error::Invalid(format!(
                "a search gives 1 to {MAX_SEARCH_LIMIT} hits, not {limit}"
            )));
        }
        let (text, cut) = match_text(words);
        let Some(text) = text else {
            return Ok(Found {
                hits: Vec::new(),
                cut,
                capped: false,
            });
        };
        // The matches of this outline version are taken first (one more than `ranked`, to know whether there were more),
        // ranked, and only then ordered and cut to `limit`. MATERIALIZED keeps SQLite from folding the cap away.
        let mut stmt = self.conn.prepare_cached(&format!(
            "WITH m AS MATERIALIZED (
                 SELECT s.id AS id, {bm25} AS score
                 FROM symbol_fts
                 JOIN symbols s ON s.id = symbol_fts.rowid
                 JOIN outlines o ON o.id = s.outline
                 WHERE symbol_fts MATCH ?1 AND o.version = ?2
                 LIMIT ?4)
             SELECT o.hash, o.variant, s.ordinal, s.qualified, s.kind, s.first_line, s.last_line, m.score,
                    (SELECT COUNT(*) FROM m)
             FROM m JOIN symbols s ON s.id = m.id JOIN outlines o ON o.id = s.outline
             ORDER BY m.score, s.id LIMIT ?3",
            bm25 = bm25_call()
        ))?;
        let mut rows = stmt.query(params![
            text,
            self.outline_version,
            limit as i64,
            ranked as i64 + 1
        ])?;
        let mut hits = Vec::new();
        let mut capped = false;
        while let Some(r) = rows.next()? {
            let hash: Vec<u8> = r.get(0)?;
            capped = r.get::<_, i64>(8)? > ranked as i64;
            hits.push(Hit {
                key: ContentKey {
                    hash: hash
                        .try_into()
                        .map_err(|_| Error::Corrupt("a content hash is not 32 bytes".into()))?,
                    variant: r.get(1)?,
                },
                ordinal: r.get(2)?,
                qualified_name: r.get(3)?,
                kind: kind_from(r.get(4)?)?,
                first_line: r.get(5)?,
                last_line: r.get(6)?,
                score: -r.get::<_, f64>(7)?,
            });
        }
        Ok(Found { hits, cut, capped })
    }

    /// What is in the file. Counts rows, so not for a status line.
    pub fn stats(&self) -> Result<Stats> {
        let tx = self.conn.unchecked_transaction()?;
        let v = self.outline_version;
        let page_size: i64 = tx.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let pages: i64 = tx.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let free: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        Ok(Stats {
            outlines: count(&tx, "SELECT COUNT(*) FROM outlines WHERE version = ?1", v)?,
            symbols: count(
                &tx,
                "SELECT COUNT(*) FROM symbols s JOIN outlines o ON o.id = s.outline WHERE o.version = ?1",
                v,
            )?,
            stale_outlines: count(&tx, "SELECT COUNT(*) FROM outlines WHERE version < ?1", v)?,
            not_outlined: count(
                &tx,
                "SELECT COUNT(*) FROM failures WHERE version = ?1 AND given_up = 1",
                v,
            )?,
            trying: count(
                &tx,
                "SELECT COUNT(*) FROM failures WHERE version = ?1 AND given_up = 0",
                v,
            )?,
            file_bytes: (pages.max(0) * page_size.max(0)) as u64,
            free_bytes: (free.max(0) * page_size.max(0)) as u64,
        })
    }
}
