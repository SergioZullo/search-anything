//! What goes in and comes out.

pub use symbols::ContentKey;

/// How a file is opened. Rows are keyed by all of it: another model, another prompt, another outline version or another
/// vector size is another set of rows, and the old ones are taken out by a collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The version of `outline`'s output the line numbers come from.
    pub outline_version: u32,
    /// The SHA-256 of the model file that wrote the summaries, as 64 lowercase hex digits.
    pub model: String,
    /// The version of the words that ask for a summary (the system text and the shape of the user text). A new wording
    /// is a new number.
    pub prompt: u32,
    /// Numbers in a vector. A vector is stored as float16, two bytes each, little-endian.
    pub dim: usize,
}

/// What opening a writer did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    /// A new file was made: there was none, or it was set aside.
    pub created: bool,
    /// The old file, moved into this folder together with its log files, because it was damaged or of an older schema.
    pub set_aside: Option<std::path::PathBuf>,
    /// Older set-aside folders that could not be deleted (the move itself was done).
    pub old_folders_not_deleted: u32,
    /// Entries of the folder that could not be read while looking for set-aside folders.
    pub entries_unreadable: u32,
}

/// One summary to store: the method it is of (its place among the outline's symbols and its lines) and the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSummary {
    /// The method's place in the outline's list of symbols.
    pub ordinal: u32,
    /// The method's first line, from 1.
    pub first_line: u32,
    /// The method's last line.
    pub last_line: u32,
    /// What the model wrote.
    pub text: String,
    /// The title it is embedded under: the file's place in its repository.
    pub title: String,
}

/// Whether a [`crate::Writer::put`] finishes the content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// More of the content's methods follow.
    More,
    /// Every method of the content has its summary (or was left out for being short): the content is done, in the same
    /// commit.
    Done {
        /// Methods the outline has.
        methods: u32,
        /// Of them, left out for being under three lines.
        short: u32,
    },
}

/// What became of a content that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    /// Counted; the content is tried again later. This was the `tries`th time.
    Retry {
        /// Tries so far, counting this one.
        tries: u32,
    },
    /// The third try. From now on [`crate::Reader::needs`] no longer lists the content, until the model, the prompt or
    /// the outline version changes.
    GaveUp,
}

/// A summary waiting for its vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The row, for [`crate::Writer::set_vectors`].
    pub id: i64,
    /// The text to embed.
    pub text: String,
    /// The title to embed it under.
    pub title: String,
}

/// What a collection took out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollectReport {
    /// Summaries taken out.
    pub summaries: u64,
    /// Contents' marks and counts of tries taken out.
    pub contents: u64,
    /// Distinct contents the list held.
    pub kept_listed: u64,
}

/// What the file holds, for this configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Summaries stored.
    pub summaries: u64,
    /// Of them, with a vector.
    pub embedded: u64,
    /// Contents done.
    pub contents_done: u64,
    /// Contents given up on.
    pub given_up: u64,
    /// Methods left out for being under three lines, over the contents done.
    pub short: u64,
}
