//! The tables, and the words that make a file name searchable.

use crate::error::Result;
use rusqlite::Connection;

/// `PRAGMA user_version`. A change of schema is one migration step to the next number.
pub const SCHEMA_VERSION: i64 = 2;

/// Keyword search's tokenizer, as the Swift engine has it (`IndexStore.tokenizer`). Marks (M*) count as letters, so
/// Bengali vowel signs and Arabic harakat stay inside their words.
pub const TOKENIZER: &str = "porter unicode61 remove_diacritics 2 categories 'L* N* Co M*'";

/// bm25's weights for `name` and `body`, as the Swift engine has them: a word in a file's name counts three times.
pub const BM25_WEIGHTS: &str = "3.0, 1.0";

/// The kinds of file in the order the first pass reads them (`FileKind.indexingOrderSQL`); anything else comes last.
pub fn kind_rank(kind: &str) -> i64 {
    match kind {
        "screenshot" => 0,
        "image" => 1,
        "pdf" => 2,
        "doc" => 3,
        "audio" => 4,
        "video" => 5,
        _ => 6,
    }
}

/// Stretches that were written without their vector and are waiting for it: a row per stretch, kept by content so that
/// copies, which share a content, share its debt. A stretch with no vector and no row here has none by design (text with
/// too few words). Made empty in an index that has none (everything in it was written with its vectors), so there is no
/// version step: a reader that finds no such table sees nothing owed.
pub const OWED_TABLE: &str = "CREATE TABLE IF NOT EXISTS owed(
            content INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            PRIMARY KEY(content, ordinal)
        ) WITHOUT ROWID;
        -- An engine that does not know the table still deletes contents: the trigger takes their debts with them, so
        -- a row never outlives its content (and never meets a content that is later given the same id).
        CREATE TRIGGER IF NOT EXISTS owed_with_content AFTER DELETE ON contents
        BEGIN
            DELETE FROM owed WHERE content = old.id;
        END;";

/// Makes the table of what is owed if the index has none (an index written before vectors could come later).
pub fn ensure_owed(conn: &Connection) -> Result<()> {
    conn.execute_batch(OWED_TABLE)?;
    Ok(())
}

/// An index over the description stretches' `last_line` (`first_line = 0`, see `types.rs`), so that counting them and
/// deleting them do not read every stretch of the index. Added when a writer opens an index that has none, as the table of
/// what is owed is (`ensure_owed`): an index and not a column, so there is no version step, and an engine that does not
/// know it just doesn't use it. It is empty, and costs nothing, in an index with no descriptions.
pub fn ensure_description_index(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS stretches_description ON stretches(last_line) WHERE first_line = 0;",
    )?;
    Ok(())
}

/// Deletes the debts that no stretch backs: a content that is gone, or a stretch that has its vector or does not
/// exist. Rows an engine without the trigger left behind end up here. Returns how many were deleted.
pub fn drop_stale_owed(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM owed WHERE NOT EXISTS (
             SELECT 1 FROM stretches s
             WHERE s.content = owed.content AND s.ordinal = owed.ordinal AND s.vec_row IS NULL)",
        [],
    )?)
}

pub fn create(conn: &Connection, fingerprint: &str, generation: u64) -> Result<()> {
    conn.execute_batch(&format!(
        "
        CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

        -- What was read once. The hash is BLAKE3 of the bytes; `variant` holds whatever else changes the stretches
        -- (the kind or extension, when the cutting depends on it); `title` is what the encoder was told this was
        -- (the first copy's path in its repo). Which model and cutter made the stretches is in `meta` ('fingerprint'),
        -- for the whole index: a change of either sets the index aside.
        CREATE TABLE contents(
            id INTEGER PRIMARY KEY,
            hash BLOB NOT NULL,
            variant TEXT NOT NULL,
            title TEXT,
            UNIQUE(hash, variant)
        );

        -- One row per path. `content` is null until the file has been read (or when it is skipped or failed).
        -- `name_row` is the file's own row in `fts`: its name and folders, one per copy.
        CREATE TABLE files(
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL UNIQUE,
            root TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime_ns INTEGER NOT NULL,
            device INTEGER NOT NULL,
            inode INTEGER NOT NULL,
            kind TEXT NOT NULL,
            kind_rank INTEGER NOT NULL,
            content INTEGER REFERENCES contents(id),
            state TEXT NOT NULL DEFAULT 'pending',   -- pending | done | partial | skipped | failed
            detail TEXT,
            indexed_at INTEGER,
            name_row INTEGER NOT NULL UNIQUE
        );
        CREATE INDEX files_inode ON files(device, inode);
        CREATE INDEX files_content ON files(content) WHERE content IS NOT NULL;
        CREATE INDEX files_state ON files(state, kind);
        CREATE INDEX files_root ON files(root);
        -- The order the first pass reads files in: the first N of it are the answer to 'what is next'.
        CREATE INDEX files_pending ON files(kind_rank, mtime_ns DESC, id) WHERE state = 'pending';

        -- A stretch belongs to a content, not to a file. Its words are in `fts` (rowid = id), its vector is row
        -- `vec_row` of the vector file, or none. `vec_row` is not unique: a compaction renumbers every row in one
        -- statement, and SQLite checks a unique index row by row.
        CREATE TABLE stretches(
            id INTEGER PRIMARY KEY,
            content INTEGER NOT NULL REFERENCES contents(id) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            first_line INTEGER NOT NULL,
            last_line INTEGER NOT NULL,
            vec_row INTEGER,
            UNIQUE(content, ordinal)
        );
        CREATE INDEX stretches_vec_row ON stretches(vec_row) WHERE vec_row IS NOT NULL;

        -- Contents no file points at. Their rows are out of every scan, and their words out of every keyword hit, from the
        -- moment the last file leaves; commits delete a few at a time, `purge_unreferenced` the rest.
        CREATE TABLE orphans(content INTEGER PRIMARY KEY) WITHOUT ROWID;

        {OWED_TABLE}

        -- Rows of the vector file whose stretch is gone, until a compaction takes them out.
        CREATE TABLE dead_rows(row INTEGER PRIMARY KEY) WITHOUT ROWID;

        -- Keyword search, as the Swift engine's: a row per file name (name = the file's name, body = its folders) and a
        -- row per stretch (body = its words, normalised; original = the text as written, when normalising changed it).
        -- The rowids of both come from one counter, `meta` 'next_row'.
        CREATE VIRTUAL TABLE fts USING fts5(name, body, original UNINDEXED, tokenize = \"{TOKENIZER}\");

        PRAGMA user_version = {SCHEMA_VERSION};
        "
    ))?;
    conn.execute(
        "INSERT INTO meta(key, value) VALUES('fingerprint', ?1)",
        rusqlite::params![fingerprint],
    )?;
    crate::db::write_position(
        conn,
        &crate::db::Position {
            generation,
            rows: 0,
            next_row: 1,
        },
    )?;
    Ok(())
}

/// The words of a file's name for keyword search ("Screenshot 2026-10-01 at 9.41.07 PM.png"), as `nameText` has them.
pub fn name_text(path: &str) -> &str {
    engine::swift::path::last_component(path)
}

/// The folders a file sits in, relative to the home folder ("Downloads Invoices"), as low-weight keywords
/// (`folderText`). `home` is the home folder's path, or `None` to keep whole folders.
pub fn folder_text(path: &str, home: Option<&str>) -> String {
    let folder = engine::swift::path::deleting_last_component(path);
    let rest = match home {
        Some(h) if engine::swift::has_prefix(&folder, h) => {
            engine::swift::drop_first(&folder, engine::swift::count(h))
        }
        _ => folder.as_str(),
    };
    rest.split('/')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `name` and `body` of a file's row in `fts`.
pub fn name_row_text(path: &str, home: Option<&str>) -> (String, String) {
    (
        engine::text::normalized(name_text(path)),
        engine::text::normalized(&folder_text(path, home)),
    )
}

/// `body` and `original` of a stretch's row in `fts` (`IndexStore.keywordText`): the normalised text, and the text as
/// written when that differs.
pub fn stretch_row_text(text: &str) -> (String, Option<&str>) {
    let normalized = engine::text::normalized(text);
    let same = normalized == text;
    (normalized, if same { None } else { Some(text) })
}

/// Version 1 to 2: the table of contents nobody points at, and the checksum of the position. Done in one transaction.
pub fn migrate_1_to_2(conn: &Connection) -> Result<()> {
    let int = |key: &str| -> Result<i64> { crate::db::meta_int(conn, key) };
    let (generation, rows, next_row) = (int("vec_generation")?, int("vec_rows")?, int("next_row")?);
    let (Ok(generation), Ok(rows)) = (u64::try_from(generation), u64::try_from(rows)) else {
        return Err(crate::error::Error::Corrupt {
            detail: "the vector file's position is negative".into(),
            set_aside: None,
        });
    };
    conn.execute_batch(
        "CREATE TABLE orphans(content INTEGER PRIMARY KEY) WITHOUT ROWID;
         INSERT INTO orphans SELECT id FROM contents c WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.content = c.id);",
    )?;
    crate::db::write_position(
        conn,
        &crate::db::Position {
            generation,
            rows,
            next_row,
        },
    )?;
    conn.execute_batch("PRAGMA user_version = 2")?;
    Ok(())
}
