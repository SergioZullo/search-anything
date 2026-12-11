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

/// A run of whole lines. `text` is as written; the vector is the encoder's 768 numbers, or none for text that is for
/// keyword search only. A vector of zeros, or with a number that isn't finite, is refused.
#[derive(Clone, Debug)]
pub struct NewStretch {
    pub first_line: u32,
    pub last_line: u32,
    pub text: String,
    pub vector: Option<Vec<f32>>,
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
