//! The tables.

use crate::error::Result;
use rusqlite::Connection;

/// `PRAGMA user_version`. 2: outline numbers are never given again (AUTOINCREMENT). No migration exists: a file of another number is set aside (older) or left alone (newer),
/// because everything in it can be made again from the files.
pub const SCHEMA_VERSION: i64 = 2;

/// The keyword index's tokenizer: the store's (`store::TOKENIZER`; a test holds the two equal). A string of built-in
/// FTS5 tokenizers, so nothing is registered and no `unsafe` is needed. Marks (M*) count as letters.
pub const TOKENIZER: &str = "porter unicode61 remove_diacritics 2 categories 'L* N* Co M*'";

/// The columns of `symbol_fts` in order, and bm25's weight for each. A higher weight counts a match in that column more.
///
/// * `name` 8 and `words` 6: the symbol's own name, as one word and split into words. What a person types is mostly a
///   name, so a name match leads. One match in both (an identifier) counts 14.
/// * `qualified` 2: the names of everything it is inside, whole and split. Low, so the members of `OrderService` do not
///   all beat `OrderService` when the query says `order service`.
/// * `kind` 0.5: `class`, `method`, `enum member`: lets `interface` narrow a search without outvoting a name.
/// * `signature` 1.5: types and parameter names say what a thing takes and gives.
/// * `bases` 2: `IPriced`, `BaseService`: who inherits or implements what.
/// * `attributes` 1: `[ApiController]`, `@dataclass`: noisy, as every controller has the same ones.
/// * `doc` 3: a sentence written for people; a few words matching in it are less certain than the name, more than a
///   word in the signature.
///
/// bm25 also divides by a column's length, so a short doc that is all about the word beats a long one that mentions it.
pub const BM25_WEIGHTS: [f64; 8] = [8.0, 6.0, 2.0, 0.5, 1.5, 2.0, 1.0, 3.0];

/// Columns of `symbol_fts`, in the order of [`BM25_WEIGHTS`].
pub(crate) const FTS_COLUMNS: &str =
    "name, words, qualified, kind, signature, bases, attributes, doc";

pub(crate) fn bm25_call() -> String {
    let weights: Vec<String> = BM25_WEIGHTS.iter().map(f64::to_string).collect();
    format!("bm25(symbol_fts, {})", weights.join(", "))
}

pub(crate) fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "
        BEGIN IMMEDIATE;

        -- One row for each content outlined at one outline version. The same bytes at a new version are a new row; the
        -- old one waits for `collect`. `why` is null for a whole outline; never ParseTimeout, WalkTimeout or Cancelled.
        -- AUTOINCREMENT: the number of a deleted outline is never given to another, so a reader that finds an outline's
        -- head and then its symbols can't be handed another outline's symbols in between.
        CREATE TABLE outlines(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            hash BLOB NOT NULL,
            variant TEXT NOT NULL,
            version INTEGER NOT NULL,
            complete INTEGER NOT NULL,
            why INTEGER,
            errors INTEGER NOT NULL,
            error_bytes INTEGER NOT NULL,
            lines INTEGER NOT NULL,
            imports BLOB NOT NULL,
            UNIQUE(hash, variant, version)
        );
        CREATE INDEX outlines_version ON outlines(version);

        -- Symbols in the order the outline lists them (`ordinal`). Lists are length-prefixed (`codec`).
        CREATE TABLE symbols(
            id INTEGER PRIMARY KEY,
            outline INTEGER NOT NULL REFERENCES outlines(id) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            kind INTEGER NOT NULL,
            name TEXT NOT NULL,
            qualified TEXT NOT NULL,
            parent INTEGER,
            signature TEXT NOT NULL,
            bases BLOB NOT NULL,
            attributes BLOB NOT NULL,
            modifiers BLOB NOT NULL,
            doc TEXT NOT NULL,
            first_line INTEGER NOT NULL,
            last_line INTEGER NOT NULL,
            body_first_line INTEGER,
            UNIQUE(outline, ordinal)
        );
        -- 'which symbol is at line n': a range over the lines of one outline, answered from the index.
        CREATE INDEX symbols_lines ON symbols(outline, first_line, last_line);

        -- Tries that ran out of time, and what was given up on. Keyed by version, so a new outline version starts clean.
        CREATE TABLE failures(
            id INTEGER PRIMARY KEY,
            hash BLOB NOT NULL,
            variant TEXT NOT NULL,
            version INTEGER NOT NULL,
            tries INTEGER NOT NULL,
            reason INTEGER NOT NULL,
            given_up INTEGER NOT NULL,
            UNIQUE(hash, variant, version)
        );

        -- Keyword search over the symbols' text; rowid = symbols.id. Contentless: the text is in `symbols` once and this
        -- keeps only the index. `contentless_delete` lets a row be deleted by its rowid.
        CREATE VIRTUAL TABLE symbol_fts USING fts5(
            {FTS_COLUMNS},
            content = '', contentless_delete = 1, tokenize = \"{TOKENIZER}\"
        );

        PRAGMA user_version = {SCHEMA_VERSION};
        COMMIT;
        "
    ))?;
    Ok(())
}
