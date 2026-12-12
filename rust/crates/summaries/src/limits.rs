//! Every limit, each written next to what it limits and used from here only.

/// Tries that failed before a content is given up on. A summary can fail for a reason of the moment (the model was
/// stopped, a memory error); three tries say it is the content.
pub const MAX_TRIES: u32 = 3;
/// Characters of one summary kept. The prompt asks for one sentence and the answer is cut at 100 tokens, so about 500
/// characters are the most a real answer has; a summary over this was not made by the prompt and is cut, not refused.
pub const MAX_TEXT_CHARS: usize = 600;
/// Summaries in one [`crate::Writer::put`], which is one commit.
pub const MAX_BATCH_SUMMARIES: usize = 256;
/// Summaries one [`crate::Reader::overlapping`] gives: the methods that overlap one stretch of lines are a handful
/// (nested ones and overloads), so past this the call is wrong, not busy.
pub const MAX_OVERLAPPING: usize = 64;
/// Summaries one [`crate::Writer::unembedded`] gives, the unit of a batch of the encoder.
pub const MAX_UNEMBEDDED: usize = 256;
/// Vectors in one [`crate::Writer::set_vectors`].
pub const MAX_BATCH_VECTORS: usize = 256;
/// Keys in one [`crate::Reader::needs`] call.
pub const MAX_NEEDS_KEYS: usize = 1_000;
/// Folders of set-aside files that are kept; older ones are deleted when a new one is made. What is in them can be made
/// again, at the cost of the model's time, so two are kept for finding out what went wrong.
pub const MAX_SET_ASIDE: usize = 2;
/// Summaries taken out in one commit by [`crate::Writer::collect_step`].
pub const COLLECT_CHUNK: usize = 500;
/// Keys put into the temporary list of kept contents in one commit.
pub const KEEP_BATCH: usize = 5_000;
/// Keys in the list of contents to keep that one collection takes; over it nothing is deleted. The same as `symbols`'
/// (2,000,000), since a content has summaries only if it has an outline.
pub const MAX_KEEP_KEYS: usize = 2_000_000;
/// SQLite's page cache for a writer, and for a reader. Limits, not reservations.
pub const WRITER_CACHE_KIB: i64 = 8 * 1024;
/// See [`WRITER_CACHE_KIB`].
pub const READER_CACHE_KIB: i64 = 4 * 1024;
/// How long a statement waits for another process's lock.
pub const BUSY_TIMEOUT_SECS: u64 = 10;
/// The write-ahead log is cut back to this much after a checkpoint.
pub const WAL_SIZE_LIMIT: i64 = 16 * 1024 * 1024;
/// Rounds of giving free pages back, 2,000 pages (8 MB) each.
pub const MAX_VACUUM_ROUNDS: usize = 1_000;
/// The largest vector size a file may be opened with: a wrong `dim` must not make blobs of any size.
pub const MAX_DIM: usize = 4096;
