//! The tables.

use crate::error::Result;
use rusqlite::Connection;

/// `PRAGMA user_version`. No migration exists: a file of another number is set aside (older) or left alone (newer),
/// because what is in it can be made again from the files, at the cost of the model's time.
pub const SCHEMA_VERSION: i64 = 1;

pub(crate) fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "
        BEGIN IMMEDIATE;

        -- One row per method summary. The key is the whole of what the text depends on: the bytes' hash and the language,
        -- the outline version the line numbers belong to, the model and the prompt. `vector` is null until the encoder
        -- has been through it; a row without one is not used by a search.
        CREATE TABLE summaries(
            id INTEGER PRIMARY KEY,
            hash BLOB NOT NULL,
            variant TEXT NOT NULL,
            version INTEGER NOT NULL,
            model TEXT NOT NULL,
            prompt INTEGER NOT NULL,
            ordinal INTEGER NOT NULL,
            first_line INTEGER NOT NULL,
            last_line INTEGER NOT NULL,
            text TEXT NOT NULL,
            -- The title the vector is made with (the file's place in its repository), as the stretches of the file have.
            title TEXT NOT NULL,
            vector BLOB,
            UNIQUE(hash, variant, version, model, prompt, ordinal)
        );
        -- 'which summaries overlap these lines': one content's rows, in line order.
        CREATE INDEX summaries_lines ON summaries(hash, variant, version, model, prompt, first_line);
        -- Rows waiting for a vector, found without a scan.
        CREATE INDEX summaries_waiting ON summaries(id) WHERE vector IS NULL;

        -- A content that is done (state 1) or given up on (state 2), and the tries that failed before. A content with
        -- rows and no row here was stopped half way: its remaining methods are summarised next time.
        CREATE TABLE contents(
            id INTEGER PRIMARY KEY,
            hash BLOB NOT NULL,
            variant TEXT NOT NULL,
            version INTEGER NOT NULL,
            model TEXT NOT NULL,
            prompt INTEGER NOT NULL,
            tries INTEGER NOT NULL,
            state INTEGER NOT NULL,
            methods INTEGER NOT NULL,
            short INTEGER NOT NULL,
            UNIQUE(hash, variant, version, model, prompt)
        );

        PRAGMA user_version = {SCHEMA_VERSION};
        COMMIT;
        "
    ))?;
    Ok(())
}
