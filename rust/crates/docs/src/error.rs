//! What can go wrong reading a document, worded as the Swift engine's `ExtractError` words it, because the indexer
//! stores these strings and the settings screen counts them.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocError {
    /// `unreadable: <why>`: damaged, truncated, not what its extension says, or past a limit.
    Unreadable(String),
    /// `password-protected`: an Office file that is an OLE compound file holding the encrypted package.
    Locked,
    /// Not a type this crate reads. Swift has no such error (it reads anything else as plain text), so this one has no
    /// Swift string.
    Unsupported(String),
}

impl DocError {
    pub(crate) fn unreadable(why: impl Into<String>) -> Self {
        Self::Unreadable(why.into())
    }
}

impl fmt::Display for DocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(why) => write!(f, "unreadable: {why}"),
            Self::Locked => f.write_str("password-protected"),
            Self::Unsupported(ext) => write!(f, "unsupported type: {ext}"),
        }
    }
}

impl std::error::Error for DocError {}
