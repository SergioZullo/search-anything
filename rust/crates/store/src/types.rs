//! Plain types that go in and out of the store. Nothing here knows about llama or the crawler.

use crate::error::{Error, Result};

/// Where a file is in its life, as `files.state` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Done,
    /// A long file read as far as it will go for now.
    Partial,
    Skipped,
    Failed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Done => "done",
            State::Partial => "partial",
            State::Skipped => "skipped",
            State::Failed => "failed",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "pending" => State::Pending,
            "done" => State::Done,
            "partial" => State::Partial,
            "skipped" => State::Skipped,
            "failed" => State::Failed,
            other => {
                return Err(Error::Corrupt {
                    detail: format!("a file has the state \"{other}\""),
                    set_aside: None,
                });
            }
        })
    }
}

/// A file the crawler saw. Two sightings are the same file state when size, date, device, inode and kind agree.
#[derive(Clone, Debug)]
pub struct FileSeen {
    pub path: String,
    /// The folder the person chose, under which it was found.
    pub root: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub device: u64,
    pub inode: u64,
    /// "code", "doc", "pdf"…: also the order the first pass reads them in.
    pub kind: String,
}

/// What `see_files` did with a sighting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    New,
    Unchanged,
    /// It differs from what was indexed: its content is let go and it is pending again.
    Changed,
}

/// A file as the index knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub id: i64,
    pub path: String,
    pub root: String,
    pub kind: String,
    pub size: u64,
    pub mtime_ns: i64,
    pub device: u64,
    pub inode: u64,
    pub state: State,
    pub detail: Option<String>,
    pub content: Option<i64>,
}

/// What identifies a content: the bytes' hash, and what else changes the stretches (the kind or extension, when the
/// cutting depends on it).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentKey {
    pub hash: [u8; 32],
    pub variant: String,
}

/// A run of whole lines. `text` is as written; the vector is the encoder's 768 numbers, or none. A vector of zeros, or
/// with a number that isn't finite, is refused.
///
/// A stretch with no vector is one of two things, and `owed` tells them apart: text that is for keyword search only, by
/// design (`owed: false`, it never gets one), or text whose vector is still to be made (`owed: true`: its words are
/// written now and the index lists it as owing a vector, to be paid by `Writer::commit_vectors`). A stretch can't be
/// both: `owed` with a vector is refused.
#[derive(Clone, Debug)]
pub struct NewStretch {
    pub first_line: u32,
    pub last_line: u32,
    pub text: String,
    pub vector: Option<Vec<f32>>,
    pub owed: bool,
}

/// A content read for the first time.
#[derive(Clone, Debug)]
pub struct NewContent {
    pub key: ContentKey,
    pub title: Option<String>,
    pub stretches: Vec<NewStretch>,
}

/// What became of a file in a batch.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// It reads as this content (one in the same batch, or one known already): done.
    Content(ContentKey),
    /// It has no content: skipped or failed, with the reason.
    Mark {
        state: State,
        detail: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct FileOutcome {
    pub path: String,
    pub outcome: Outcome,
}

/// Everything one transaction writes. The contents' vectors go to the vector file and are synced before the
/// transaction that refers to them starts.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub contents: Vec<NewContent>,
    pub files: Vec<FileOutcome>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitReport {
    pub contents_added: usize,
    /// Contents in the batch that were in the index already (nothing was stored for them).
    pub contents_known: usize,
    pub stretches_added: usize,
    pub vectors_added: usize,
    /// Stretches written without a vector that the index now lists as owing one.
    pub stretches_owed: usize,
    /// Files in the batch that are no longer in the index (removed while they were being read).
    pub files_missing: usize,
    /// Files whose size or date is not what the reader saw (see `Writer::commit_expecting`): left pending.
    pub files_changed: usize,
    /// Files whose content is neither in the batch nor in the index any more: left pending.
    pub files_content_gone: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub id: i64,
    pub content: i64,
    pub ordinal: u32,
    pub first_line: u32,
    pub last_line: u32,
    pub vec_row: Option<u64>,
    /// As written.
    pub text: String,
}

/// What a keyword hit is a hit on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The name or folders of one file.
    Name { file: i64 },
    /// The words of a stretch, which every file of its content shares.
    Stretch { id: i64, content: i64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeywordHit {
    pub rowid: i64,
    /// bm25 as FTS5 reports it: lower is better, and negative for a match.
    pub score: f64,
    pub target: Target,
    /// The matching words of the body, between « and ».
    pub snippet: Option<String>,
    /// The text as written, when normalising changed it.
    pub original: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// (kind, state, how many files)
    pub files: Vec<(String, State, u64)>,
    pub contents: u64,
    pub stretches: u64,
    /// Rows of the vector file that a stretch uses (`rows` less `dead_rows`).
    pub vectors: u64,
    /// Rows of the vector file no stretch uses.
    pub dead_rows: u64,
    /// Contents no file points at, waiting to be purged. Their rows are out of every scan already.
    pub orphans: u64,
    /// Rows the vector file holds in all.
    pub rows: u64,
    pub pending: u64,
    /// Contents with at least one stretch whose vector is still to be made (not counting those no file points at).
    pub owed: u64,
}

impl Counts {
    pub fn files_in(&self, state: State) -> u64 {
        self.files
            .iter()
            .filter(|(_, s, _)| *s == state)
            .map(|(_, _, n)| n)
            .sum()
    }
}

/// A stretch whose vector is owed, with the text the encoder is to be given: the stretch as it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwedStretch {
    pub id: i64,
    /// This stretch is a description a model wrote (the describe-documents level), not a piece of the document.
    pub description: bool,
    pub ordinal: u32,
    /// As written: the same bytes the stretch was cut as.
    pub text: String,
}

/// A content with vectors owed: every stretch of it that has none yet and is meant to have one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owed {
    pub content: i64,
    /// What the encoder is told this is (`contents.title`).
    pub title: Option<String>,
    pub variant: String,
    /// In order. All of the content's owed stretches, never some of them.
    pub stretches: Vec<OwedStretch>,
}

/// The vectors that pay one content's debt: one for every stretch it owes, by stretch id. All or nothing.
#[derive(Clone, Debug)]
pub struct NewVectors {
    pub content: i64,
    pub vectors: Vec<(i64, Vec<f32>)>,
}

/// What `Writer::commit_vectors` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VectorsReport {
    pub contents_paid: usize,
    pub vectors_added: usize,
    /// Contents that owed nothing any more when the commit came (purged, or paid before): not written.
    pub contents_gone: usize,
}

// ----- descriptions -------------------------------------------------------------------------------------------------
//
// The "describe documents" level (DECISIONS 16) stores what a language model wrote about a document as one more stretch
// of its content, so that keyword search and meaning search find it as they find any stretch, and it is paid its vector by
// the same meaning stage. No table or column is added (no schema step): a stretch is a description when its `first_line`
// is [`DESCRIPTION_FIRST_LINE`], which no real stretch has (a document's pieces and a PDF's pages count from 1, code
// from line 1), and its `last_line` says what became of the content.

/// The `first_line` of a description stretch.
pub const DESCRIPTION_FIRST_LINE: u32 = 0;
/// `last_line` of a description stretch that holds the model's sentences.
pub const DESCRIPTION_WRITTEN: u32 = 0;
/// `last_line` of a stretch with no text that says "this content has nothing worth describing" (too short, no prose, or
/// the model wrote nothing). It is never found: it has no words and no vector.
pub const DESCRIPTION_NOTHING: u32 = 1;
/// `last_line` of a stretch with no text that says "the model failed on this content" (or the encoder refused what it
/// wrote): tried once more at the next start of the engine (`to_describe` with `retry`), and then final.
pub const DESCRIPTION_GAVE_UP: u32 = 2;
/// `last_line` of a mark for a content the level gave up on twice: not tried again until the content changes (a changed
/// file is a new content).
pub const DESCRIPTION_GAVE_UP_FINAL: u32 = 3;
/// The `meta` key that says which model and prompt wrote the descriptions in this index, and so that some may exist.
pub const DESCRIPTION_META: &str = "descriptions";
/// The most characters of a description (and so of a stretch that holds one).
pub const MAX_DESCRIPTION_CHARS: usize = 600;
/// The most descriptions one `add_descriptions` takes.
pub const MAX_DESCRIPTIONS_PER_COMMIT: usize = 256;

/// Whether a stretch with this first line is a description (or the mark that there is none).
pub fn is_description_line(first_line: u32) -> bool {
    first_line == DESCRIPTION_FIRST_LINE
}

/// What became of a content that was looked at for the level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescriptionOutcome {
    /// The model's sentences (at most [`MAX_DESCRIPTION_CHARS`] characters, with words in them).
    Text(String),
    /// Nothing to describe: not stored as words, so never found, and not looked at again.
    Nothing,
    /// The model failed on it: tried once more at the next start, then not looked at again until the content changes
    /// (a mark that is already a first give-up becomes the final one).
    GaveUp,
}

/// One content's outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDescription {
    pub content: i64,
    pub outcome: DescriptionOutcome,
}

/// A content waiting to be looked at: what it is, and the start of its text as the index holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToDescribe {
    pub content: i64,
    pub title: Option<String>,
    pub variant: String,
    /// The first stretches' text in order, at most `max_chars` characters of each, and at most [`HEAD_STRETCHES`] of them.
    pub head: Vec<String>,
}

/// The most stretches `Writer::to_describe` reads of one content.
pub const HEAD_STRETCHES: usize = 6;

/// What `Writer::add_descriptions` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DescribeReport {
    /// Descriptions with text, now owing their vector.
    pub written: usize,
    /// Marks stored (nothing to describe, or given up).
    pub marked: usize,
    /// Of `marked`, descriptions that were refused one by one (no words, too long, a control character) and became a
    /// give-up mark: the rest of the batch was written.
    pub refused: usize,
    /// Contents that are gone, nobody's, or already have a description or a mark: not written.
    pub skipped: usize,
}

/// How the contents stand for the level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DescriptionCounts {
    pub written: u64,
    pub nothing: u64,
    pub gave_up: u64,
    /// Contents some file points at, of the kinds the level describes, that have none of the above yet.
    pub waiting: u64,
}
