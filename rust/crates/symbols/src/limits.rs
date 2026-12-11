//! Every limit, each written next to what it limits and used from here only.

/// Tries that ran out of time before a content is given up on. The clock depends on how busy the computer is; three
/// tries on a quiet moment each say it is the content, not the moment.
pub const MAX_TRIES: u32 = 3;
/// Outlines in one [`crate::Writer::put`], which is one commit. 256 outlines of a few hundred symbols are tens of
/// thousands of rows, a few megabytes of log.
pub const MAX_BATCH_OUTLINES: usize = 256;
/// Symbols in one [`crate::Writer::put`], over all its outlines. One outline has at most `outline::MAX_SYMBOLS` (5,000),
/// so ten of the largest fit.
pub const MAX_BATCH_SYMBOLS: usize = 50_000;
/// Bytes of text in one symbol, over all its fields. `outline` caps each (a doc 2,000 characters, a signature 400,
/// 32 attributes of 300, 32 bases of 200, ...): at four bytes a character they add up to under 90 KB, so a symbol
/// over this was made without those caps.
pub const MAX_SYMBOL_BYTES: usize = 96 * 1024;
/// Bytes of the imports of one outline: `outline::MAX_IMPORTS` of them, each as long as a path may reasonably be.
pub const MAX_IMPORT_BYTES: usize = 256 * 1024;
/// Keys in one [`crate::Reader::needs`] call.
pub const MAX_NEEDS_KEYS: usize = 1_000;
/// The most hits one search gives.
pub const MAX_SEARCH_LIMIT: usize = 200;
/// Folders of set-aside files that are kept; older ones are deleted when a new one is made. The data in them can be made
/// again from the files, so they are for finding out what went wrong, not for getting anything back.
pub const MAX_SET_ASIDE: usize = 2;
/// Outlines taken out in one commit by [`crate::Writer::collect`]: at most this many times 5,000 symbols a commit.
pub const COLLECT_CHUNK: usize = 100;
/// Keys put into the temporary list of kept contents in one commit.
pub const KEEP_BATCH: usize = 5_000;
/// SQLite's page cache for a writer, and for a reader. Limits, not reservations. (Chosen, not measured: the example
/// reports the footprint.)
pub const WRITER_CACHE_KIB: i64 = 8 * 1024;
/// See [`WRITER_CACHE_KIB`].
pub const READER_CACHE_KIB: i64 = 4 * 1024;
/// How long a statement waits for another process's lock.
pub const BUSY_TIMEOUT_SECS: u64 = 10;
/// The write-ahead log is cut back to this much after a checkpoint.
pub const WAL_SIZE_LIMIT: i64 = 16 * 1024 * 1024;
/// Matches of a search that are ranked. A word that most symbols have ("get") would otherwise have every symbol ranked
/// before `limit` is applied. Past it the matches that came first in storage order are the ones ranked and the result
/// says so (`Found::capped`); a search for a few words, which is what finds things, is far below it.
pub const MAX_RANKED_MATCHES: usize = 20_000;
/// Rounds of [`crate::Writer::collect`] giving free pages back, 2,000 pages (8 MB) each: 8 GB. It also stops at once when
/// a round frees nothing.
pub const MAX_VACUUM_ROUNDS: usize = 1_000;
/// Keys in the list of contents to keep that one [`crate::Writer::collect`] takes. The list lives in a file of its own in
/// the folder (`symbols.keep`, about 60 bytes a key), not in memory and not in the system's temporary folder. Over it
/// nothing is deleted and the call says so. Measured: 47,000 contents under ~/Source (2026-12-11).
pub const MAX_KEEP_KEYS: usize = 2_000_000;
