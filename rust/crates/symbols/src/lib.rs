//! Where the outlines of code files are kept and searched by keyword: the **structure** level of the enhanced index
//! (ARCHITECTURE.md). No model, no vectors.
//!
//! One SQLite file of its own, `symbols.sqlite`, beside a side's `engine.sqlite`, with its own lock file
//! (`symbols.lock`; the store's `writer.lock` is a different file). It never opens, reads or writes `engine.sqlite`,
//! and its keyword index is a table of its own, so the store's statistics (and Swift parity) are untouched.
//!
//! * **Keyed by content.** An outline depends on the bytes' BLAKE3 hash (what the store calls a content key) and on
//!   `outline`'s version, nothing else, so a row is keyed by [`ContentKey`] and [`Config::outline_version`]. No
//!   transaction with `engine.sqlite` exists; the row of a content that is no longer indexed is harmless and
//!   [`Writer::collect`] takes it out later.
//! * **Off = delete the file.** A damaged file, or one of an older schema, is moved aside by [`Writer::open`] and a
//!   new one is made at once (everything in it can be made again, and quickly). `engine.sqlite` is never touched.
//! * **The clock is not stored.** An outline that stopped on `ParseTimeout` or `WalkTimeout` says something about the
//!   moment, not the file, so [`Writer::put`] counts a try instead; at [`MAX_TRIES`] the content counts as not
//!   outlined, with the reason, until the outline version changes. `Cancelled` is neither stored nor counted: the
//!   caller stopping (the person pausing the work) must not use up a file's tries.
//! * **One writer, many readers**, in any process (WAL). A second writer gets [`Error::WriterBusy`].
//!
//! ```text
//!   caller                              symbols.sqlite
//!   needs(keys) ───────────────────────► which keys have no outline and are not given up on
//!   outline(...) per key                 (outside this crate)
//!   put([(key, &outline), ...]) ───────► one commit: outline, symbols, keyword rows; or a try counted
//!   get(key), symbol_at(key, line) ────► the outline back, equal to what was put; the innermost symbol at a line
//!   search(words, limit) ──────────────► symbols by keyword, best first
//!   collect(keys still referenced) ────► the rest goes, in small commits
//! ```
//!
//! # Search
//!
//! Each symbol is one row of an FTS5 table with the columns and weights of [`BM25_WEIGHTS`]: name, name split into
//! words, qualified name, kind, signature, bases, attributes, doc. The tokenizer is the store's ([`TOKENIZER`]), built
//! into FTS5, so no tokenizer is registered here and there is no `unsafe`. As in `engine`'s lookup, a query is
//! lowercased and cut at what is not a letter or a digit, a snake_case name searched as one phrase; unlike it,
//! camelCase is also split (`CancelOrderAsync` is indexed as `cancelorderasync` and as `cancel order async`), so the
//! name as written and its parts both find it.
//!
//! # Limits
//!
//! See [`limits`]: the constants are exported and each sits next to what it limits.

mod codec;
mod error;
pub mod limits;
mod lock;
mod reader;
mod schema;
mod types;
mod words;
mod writer;

pub use error::{Error, Result};
pub use limits::*;
pub use reader::Reader;
pub use schema::{BM25_WEIGHTS, SCHEMA_VERSION, TOKENIZER};
pub use types::{
    CollectReport, Config, ContentKey, Found, Hit, OpenReport, Put, Stats, Status, SymbolAt,
};
pub use words::{MAX_QUERY_WORDS, MAX_WORD_CHARS};
pub use writer::{CollectStep, Writer};

/// The file's name, in the folder given to [`Writer::open`] and [`Reader::open`].
pub const DB_FILE: &str = "symbols.sqlite";
