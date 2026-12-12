//! What can go wrong, as a type. Not `thiserror`: this crate's only dependencies are SQLite and `outline`.

use std::fmt;
use std::path::PathBuf;

/// The result of every call that can fail.
pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong. A full disk, a folder that can't be written and a damaged file are different things to tell a person.
#[derive(Debug)]
pub enum Error {
    /// Nothing more can be written. What was committed before is whole.
    DiskFull,
    /// The folder or the file can't be written to.
    ReadOnly(String),
    /// The file is damaged. A [`crate::Writer`] sets it aside and starts a new one by itself (see
    /// [`crate::OpenReport::set_aside`]); a reader never moves anything and says so with this.
    Corrupt(String),
    /// Another process is writing.
    WriterBusy,
    /// SQLite stayed locked for the whole busy timeout.
    Busy,
    /// Made by a newer version of this program: left alone.
    NewerVersion {
        /// The file's schema.
        found: i64,
        /// The one this program knows.
        known: i64,
    },
    /// Of an older schema. A reader can't use it; a writer sets it aside and starts again (the data can be made again).
    OlderVersion {
        /// The file's schema.
        found: i64,
        /// The one this program knows.
        known: i64,
    },
    /// There is no `summaries.sqlite` here (for a reader).
    NotFound(PathBuf),
    /// The caller gave something the store can't hold: too many in a batch, a limit passed, a bad parent.
    Invalid(String),
    /// Another writer has taken over the lock file (it was deleted while this one was open).
    LockLost,
    /// Anything else SQLite said.
    Sqlite(rusqlite::Error),
    /// A file system call failed; `context` says what was being done.
    Io {
        /// What was being done.
        context: String,
        /// What the system said.
        source: std::io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DiskFull => write!(f, "the disk is full"),
            Error::ReadOnly(why) => write!(f, "the summaries file can't be written to: {why}"),
            Error::Corrupt(why) => write!(f, "the summaries file is damaged: {why}"),
            Error::WriterBusy => write!(f, "another process is writing the summaries file"),
            Error::Busy => write!(f, "the summaries file is busy"),
            Error::NewerVersion { found, known } => write!(
                f,
                "the summaries file was made by a newer version (schema {found}, this one knows {known})"
            ),
            Error::OlderVersion { found, known } => write!(
                f,
                "the summaries file is of an older version (schema {found}, this one is {known})"
            ),
            Error::NotFound(dir) => write!(f, "there is no summaries file in {}", dir.display()),
            Error::Invalid(why) => write!(f, "{why}"),
            Error::LockLost => write!(
                f,
                "the writer's lock file was replaced; another writer may be at work"
            ),
            Error::Sqlite(e) => write!(f, "database: {e}"),
            Error::Io { context, source } => write!(f, "{context}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Sqlite(e) => Some(e),
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode as C;
        if let rusqlite::Error::SqliteFailure(failure, message) = &e {
            let detail = message.clone().unwrap_or_else(|| failure.to_string());
            match failure.code {
                C::DiskFull => return Error::DiskFull,
                C::ReadOnly | C::PermissionDenied => return Error::ReadOnly(detail),
                C::DatabaseCorrupt | C::NotADatabase => return Error::Corrupt(detail),
                C::DatabaseBusy | C::DatabaseLocked => return Error::Busy,
                _ => {}
            }
        }
        Error::Sqlite(e)
    }
}

impl Error {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        let context: String = context.into();
        match source.kind() {
            K::StorageFull | K::QuotaExceeded => Error::DiskFull,
            K::PermissionDenied | K::ReadOnlyFilesystem => {
                Error::ReadOnly(format!("{context}: {source}"))
            }
            _ => Error::Io { context, source },
        }
    }

    /// True when the file itself is bad (as opposed to the disk, the folder or the caller).
    pub fn is_corrupt(&self) -> bool {
        matches!(self, Error::Corrupt(_))
    }
}
