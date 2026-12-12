//! The index on disk: `engine.sqlite` (files, contents, stretches, keywords) and `vectors-*.f16` (one fixed-size row per
//! stretch with a vector). SQLite is the truth; the vector file is only ever added to, and what SQLite doesn't know about
//! is cut off the next time a writer opens it.
//!
//! One `Writer` per index (a lock file), any number of `Reader`s in any process. See `writer` for what a commit does and
//! why a kill at any point leaves the index whole, and `scan` for the one `unsafe` block.
//!
//! ## Names and content
//!
//! A *content* is what was read once, keyed by its hash. A *file* points at a content, so copies with different names
//! cost a row and are never read, cut or encoded again. A file's name takes part in search through a row of its own in
//! the keyword index (its name, and its folders as low-weight words): every copy has one, so a name matches for every
//! copy and only that copy. The words of a stretch are in the index once, however many files share them; a hit on a
//! stretch lists every path of its content (`Snapshot::files_of_content`).
//!
//! ## What the stretches' text is stored as
//!
//! Only in the keyword index, as the Swift engine does: `body` is the text normalised for matching, `original` the text
//! as written when normalising changed it. `Snapshot::stretch` gives it back as written. (A third copy in `stretches`
//! would cost another 540 MB at 300,000 stretches.)

mod db;
mod error;
mod lock;
mod reader;
mod scan;
mod schema;
mod types;
mod vecfile;
mod writer;

pub use error::{Error, Result};
pub use reader::{Reader, Snapshot};
pub use scan::{Hit, Nearest, RowMask, ScoreStats, VectorMap};
pub use schema::{BM25_WEIGHTS, SCHEMA_VERSION, TOKENIZER, kind_rank};
pub use types::{
    Batch, CommitReport, ContentKey, Counts, FileInfo, FileOutcome, FileSeen, KeywordHit,
    NewContent, NewStretch, Outcome, Seen, State, Stretch, Target,
};
pub use vecfile::{DIM, HEADER_BYTES, ROW_BYTES};
pub use writer::{
    CompactReport, Config, DEFAULT_COMPACT_SHARE, MAX_BATCH_FILES, MAX_BATCH_STRETCHES, MAX_PURGE,
    MAX_SET_ASIDE, MIN_DEAD_ROWS, OpenReport, PurgeReport, SetAsideReason, Writer,
};

/// What the checksum row of `meta` holds for these values (tests make a damaged index whose checksum is right).
#[cfg(feature = "test-hooks")]
pub fn state_checksum(generation: u64, rows: u64, next_row: i64) -> String {
    db::checksum(generation, rows, next_row)
}
