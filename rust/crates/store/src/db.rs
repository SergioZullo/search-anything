//! What a reader and the writer both do to SQLite.

use crate::error::{Error, Result};
use crate::types::{Counts, FileInfo, State};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use std::path::Path;
use std::time::Duration;

/// SQLite's page cache, per connection. Writer: 16 MiB, enough for a batch's pages and the index pages it touches.
/// Reader: 8 MiB. Both are limits, not reservations. (Chosen, not measured; the bench reports the footprint.)
pub const WRITER_CACHE_KIB: i64 = 16 * 1024;
pub const READER_CACHE_KIB: i64 = 8 * 1024;
/// How long a statement waits for another process's lock. The writer is alone by the lock file, so this only covers a
/// checkpoint or the first moments of opening.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// The write-ahead log is cut back to this much after a checkpoint.
pub const WAL_SIZE_LIMIT: i64 = 32 * 1024 * 1024;

pub const DB_FILE: &str = "engine.sqlite";

pub fn open(path: &Path, writer: bool) -> Result<Connection> {
    let flags = if writer {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(
        None,
        "cache_size",
        -(if writer {
            WRITER_CACHE_KIB
        } else {
            READER_CACHE_KIB
        }),
    )?;
    if writer {
        // Two processes opening a new index at once can get "locked" from the switch to WAL even with a timeout
        // (SQLite's rule against deadlocks); the writer lock makes that rare, and a few tries cover the rest.
        let mut tries = 0;
        loop {
            match conn.pragma_update(None, "journal_mode", "WAL") {
                Ok(()) => break,
                Err(e) => {
                    let e = Error::from(e);
                    if tries >= 50 || !e.is_busy() {
                        return Err(e);
                    }
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
    }
    Ok(conn)
}

impl Error {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Error::Busy)
    }
}

pub fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

pub fn meta_int(conn: &Connection, key: &str) -> Result<i64> {
    let text = meta(conn, key)?.ok_or_else(|| Error::Corrupt {
        detail: format!("the index has no \"{key}\""),
        set_aside: None,
    })?;
    text.parse().map_err(|_| Error::Corrupt {
        detail: format!("\"{key}\" is \"{text}\", not a number"),
        set_aside: None,
    })
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

pub const FILE_COLUMNS: &str =
    "id, path, root, kind, size, mtime_ns, device, inode, state, detail, content";

pub fn file_from_row(r: &Row<'_>) -> Result<FileInfo> {
    let state: String = r.get(8)?;
    Ok(FileInfo {
        id: r.get(0)?,
        path: r.get(1)?,
        root: r.get(2)?,
        kind: r.get(3)?,
        size: r.get::<_, i64>(4)? as u64,
        mtime_ns: r.get(5)?,
        // Stored as the same bits in a signed column, as the Swift engine does.
        device: r.get::<_, i64>(6)? as u64,
        inode: r.get::<_, i64>(7)? as u64,
        state: State::parse(&state)?,
        detail: r.get(9)?,
        content: r.get(10)?,
    })
}

pub fn counts(conn: &Connection) -> Result<Counts> {
    let mut c = Counts::default();
    let mut stmt = conn.prepare_cached(
        "SELECT kind, state, COUNT(*) FROM files GROUP BY kind, state ORDER BY kind, state",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let state: String = r.get(1)?;
        let state = State::parse(&state)?;
        let n = r.get::<_, i64>(2)? as u64;
        if state == State::Pending {
            c.pending += n;
        }
        c.files.push((r.get(0)?, state, n));
    }
    c.contents =
        conn.query_row("SELECT COUNT(*) FROM contents", [], |r| r.get::<_, i64>(0))? as u64;
    c.stretches =
        conn.query_row("SELECT COUNT(*) FROM stretches", [], |r| r.get::<_, i64>(0))? as u64;
    c.dead_rows =
        conn.query_row("SELECT COUNT(*) FROM dead_rows", [], |r| r.get::<_, i64>(0))? as u64;
    c.orphans = conn.query_row("SELECT COUNT(*) FROM orphans", [], |r| r.get::<_, i64>(0))? as u64;
    c.rows = read_position(conn)?.rows;
    c.owed = owed_contents(conn)?;
    // Rows a scan sees: not dead, and not those of contents nobody points at. Every row is one or the other, so this
    // costs a count over the (small) table of orphans.
    let orphan_rows = conn.query_row(
        "SELECT COUNT(s.vec_row) FROM orphans o JOIN stretches s ON s.content = o.content",
        [],
        |r| r.get::<_, i64>(0),
    )? as u64;
    c.vectors = c
        .rows
        .saturating_sub(c.dead_rows)
        .saturating_sub(orphan_rows);
    Ok(c)
}

/// Whether the index has the table of what is owed (one written before vectors could come later has not).
pub fn has_owed_table(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'owed')",
        [],
        |r| r.get(0),
    )?)
}

/// The contents that owe a vector: a row of `owed` counts only when it names a stretch that exists and has no vector,
/// and the content is one some file points at. (Rows an older engine left behind name neither, and owe nothing.)
pub const OWING_CONTENTS: &str = "SELECT DISTINCT o.content AS content FROM owed o
         CROSS JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal AND s.vec_row IS NULL
         WHERE NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = o.content)";

/// What a debt is, as the rows to look at: a row of `owed` that names a stretch with no vector, in a content some file
/// points at. `owed` is walked first (CROSS JOIN fixes the order): it is the small table when most debts are paid.
/// For the questions that need one row (`SELECT 1 FROM owed o ...`), not a count of contents.
pub const OWING_ROWS: &str = "owed o
         CROSS JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal AND s.vec_row IS NULL
         WHERE NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = o.content)";

/// Contents that owe a vector and that some file still points at.
pub fn owed_contents(conn: &Connection) -> Result<u64> {
    if !has_owed_table(conn)? {
        return Ok(0);
    }
    let n: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM ({OWING_CONTENTS})"),
        [],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// Every path of a content, in path order.
pub fn files_of_content(conn: &Connection, content: i64) -> Result<Vec<FileInfo>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {FILE_COLUMNS} FROM files WHERE content = ?1 ORDER BY path"
    ))?;
    let mut rows = stmt.query([content])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(file_from_row(r)?);
    }
    Ok(out)
}

/// A write transaction that takes the write lock at once (`BEGIN IMMEDIATE`), borrowing the connection only for reading
/// so the writer can look at its own state while it is open.
pub fn begin(conn: &Connection) -> Result<rusqlite::Transaction<'_>> {
    Ok(rusqlite::Transaction::new_unchecked(
        conn,
        rusqlite::TransactionBehavior::Immediate,
    )?)
}

/// `["ok"]`, or what SQLite found wrong. Reads the whole database.
pub fn integrity_check(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Rows of the keyword index: one per file and one per stretch. Reads the whole table, so not for a status line.
pub fn keyword_rows(conn: &Connection) -> Result<u64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM fts", [], |r| r.get::<_, i64>(0))? as u64)
}

/// The most rows a vector file may have. 2^32 rows are 6.6 TB: more than any count that is real, and small enough that
/// no arithmetic on a row count can overflow.
pub const MAX_ROWS: u64 = 1 << 32;

/// Where the vector file stands, as the database says it: the three numbers every other process relies on. They are
/// written together, with a checksum, so one flipped bit is noticed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub generation: u64,
    pub rows: u64,
    pub next_row: i64,
}

fn fnv(text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn checksum(generation: u64, rows: u64, next_row: i64) -> String {
    format!(
        "{:016x}",
        fnv(&format!("save:{generation}:{rows}:{next_row}"))
    )
}

fn corrupt(detail: String) -> Error {
    Error::Corrupt {
        detail,
        set_aside: None,
    }
}

fn parse_meta<T: std::str::FromStr>(conn: &Connection, key: &str) -> Result<T> {
    let text = meta(conn, key)?.ok_or_else(|| corrupt(format!("the index has no \"{key}\"")))?;
    text.parse()
        .map_err(|_| corrupt(format!("\"{key}\" is \"{text}\", not a number in range")))
}

/// Reads the position and checks it: numbers in range, and the checksum that was written with them.
pub fn read_position(conn: &Connection) -> Result<Position> {
    let generation: u64 = parse_meta(conn, "vec_generation")?;
    let rows: u64 = parse_meta(conn, "vec_rows")?;
    let next_row: i64 = parse_meta(conn, "next_row")?;
    if generation == 0 || rows > MAX_ROWS || next_row < 1 {
        return Err(corrupt(format!(
            "the vector file is said to be generation {generation} with {rows} rows, next row {next_row}"
        )));
    }
    let stored =
        meta(conn, "state_check")?.ok_or_else(|| corrupt("the index has no checksum".into()))?;
    if stored != checksum(generation, rows, next_row) {
        return Err(corrupt(format!(
            "generation {generation}, {rows} rows and next row {next_row} don't match their checksum"
        )));
    }
    Ok(Position {
        generation,
        rows,
        next_row,
    })
}

pub fn write_position(conn: &Connection, p: &Position) -> Result<()> {
    set_meta(conn, "vec_generation", &p.generation.to_string())?;
    set_meta(conn, "vec_rows", &p.rows.to_string())?;
    set_meta(conn, "next_row", &p.next_row.to_string())?;
    set_meta(
        conn,
        "state_check",
        &checksum(p.generation, p.rows, p.next_row),
    )
}

/// A row number from a column, which must not be negative or past what a file can hold.
pub fn row_of(value: i64) -> Result<usize> {
    u64::try_from(value)
        .ok()
        .filter(|&v| v < MAX_ROWS)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| corrupt(format!("a row number is {value}")))
}
