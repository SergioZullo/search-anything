//! What goes in and comes out.

use outline::{Incomplete, Kind};

/// What identifies a content: the bytes' BLAKE3 hash, and what else changes the outline. Shaped as the store's
/// `ContentKey` (`store/src/types.rs`), which this crate can't depend on.
///
/// **The variant must say which language the bytes are read as** (the extension, say): the same bytes outline
/// differently as `.ts` and as `.tsx`, and this crate keys by the pair and nothing else.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentKey {
    /// BLAKE3 of the bytes.
    pub hash: [u8; 32],
    /// What else changes the outline, such as the language.
    pub variant: String,
}

/// How a file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The version of `outline`'s output. Rows are keyed by it, so a new reader of code (a new grammar, a new field)
    /// makes every content need an outline again, and the old rows are taken out by [`crate::Writer::collect`].
    /// `outline` has no such number yet; the caller keeps one next to its dependency.
    pub outline_version: u32,
}

/// What opening a writer did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    /// A new file was made: there was none, or it was set aside.
    pub created: bool,
    /// The old file, moved into this folder together with its log files, because it was damaged or of an older
    /// schema. Nothing is deleted at once; only the oldest folders past [`crate::MAX_SET_ASIDE`] go.
    pub set_aside: Option<std::path::PathBuf>,
    /// Older set-aside folders that could not be deleted (the move itself was done).
    pub old_folders_not_deleted: u32,
    /// Entries of the folder that could not be read while looking for set-aside folders.
    pub entries_unreadable: u32,
}

/// What became of one outline in [`crate::Writer::put`] or [`crate::Writer::failed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    /// Stored.
    Stored,
    /// Not stored, because it depends on the clock; this was the `tries`th time. The caller may try again later.
    Retry {
        /// Tries so far, counting this one.
        tries: u32,
    },
    /// Not stored; the third try. From now on the content counts as not outlined and [`crate::Reader::needs`] no
    /// longer lists it, until the outline version changes.
    GaveUp {
        /// What the last try said.
        reason: Incomplete,
    },
    /// Not stored and not counted: the caller stopped the work (`Incomplete::Cancelled`), which says nothing about the
    /// content.
    Cancelled,
}

/// What is known about a content at this outline version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing is known: it needs an outline.
    Unknown,
    /// Tried and ran out of time `tries` times (fewer than [`crate::MAX_TRIES`]).
    Trying {
        /// How many times.
        tries: u32,
    },
    /// Given up on. A caller must not try again at this outline version.
    NotOutlined {
        /// The last reason.
        reason: Incomplete,
    },
    /// An outline is stored.
    Outlined,
}

/// The innermost symbol at a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolAt {
    /// Its index in the outline's symbols.
    pub ordinal: u32,
    /// `Acme.Orders.OrderService.Cancel`.
    pub qualified_name: String,
    /// What it is.
    pub kind: Kind,
    /// First line (1-based).
    pub first_line: u32,
    /// Last line.
    pub last_line: u32,
}

/// One result of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// The content the symbol is in.
    pub key: ContentKey,
    /// Its index in that content's outline.
    pub ordinal: u32,
    /// `Acme.Orders.OrderService.Cancel`.
    pub qualified_name: String,
    /// What it is.
    pub kind: Kind,
    /// First line (1-based).
    pub first_line: u32,
    /// Last line.
    pub last_line: u32,
    /// Higher is better: minus what FTS5's `bm25()` gives (which is lower for better), with the weights in
    /// [`crate::BM25_WEIGHTS`]. Only comparable within one search.
    pub score: f64,
}

/// What a search found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Best first; ties by the order the symbols were stored in.
    pub hits: Vec<Hit>,
    /// More than [`crate::MAX_QUERY_WORDS`] words were given: the rest were not used.
    pub cut: bool,
    /// More than [`crate::MAX_RANKED_MATCHES`] symbols matched: only the first ones stored were ranked, so a better
    /// match may be missing. The words were too common to say anything.
    pub capped: bool,
}

/// What [`crate::Writer::collect`] removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollectReport {
    /// Outlines of contents not in the keep list, and outlines of another outline version.
    pub outlines: u64,
    /// Their symbols.
    pub symbols: u64,
    /// Tries and given-up marks.
    pub failures: u64,
    /// Contents in the keep list that were listed.
    pub kept_listed: u64,
}

/// How big it is and what is in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Outlines at this version.
    pub outlines: u64,
    /// Their symbols.
    pub symbols: u64,
    /// Outlines of other versions, waiting to be collected.
    pub stale_outlines: u64,
    /// Contents given up on at this version.
    pub not_outlined: u64,
    /// Contents tried and not yet given up on.
    pub trying: u64,
    /// The database file's size: pages in use and free ones.
    pub file_bytes: u64,
    /// Of which free, taken back by [`crate::Writer::collect`].
    pub free_bytes: u64,
}
