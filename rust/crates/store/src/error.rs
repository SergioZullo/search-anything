//! What can go wrong, as a type. A full disk, a folder that can't be written and a damaged database are three different
//! errors: the caller tells the person three different things and does three different things next.

use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Nothing more can be written. What was committed before is whole; the same call can be tried again when there is room.
    #[error("the disk is full")]
    DiskFull,
    /// The index folder or one of its files can't be written to.
    #[error("the index folder can't be written to: {0}")]
    ReadOnly(String),
    /// The database or the vector file is damaged. A writer has already renamed the index to `set_aside`; opening again
    /// starts an empty one. A reader never moves anything, so for it `set_aside` is `None`.
    #[error("the index is damaged: {detail}")]
    Corrupt {
        detail: String,
        set_aside: Option<PathBuf>,
    },
    /// Another process is writing to this index.
    #[error("another process is writing to this index")]
    WriterBusy,
    /// SQLite stayed locked for the whole busy timeout.
    #[error("the index is busy")]
    Busy,
    /// A reader's index was made for another model or cutter. Only a writer starts it again.
    #[error("the index was made for \"{found}\", not \"{expected}\"")]
    FingerprintMismatch { found: String, expected: String },
    /// Made by a newer version of this program: left alone.
    #[error("the index was made by a newer version (schema {found}, this one knows {known})")]
    NewerVersion { found: i64, known: i64 },
    /// An index of an older schema, which only a writer can bring up to date.
    #[error("the index is of an older version (schema {found}); a writer has to open it first")]
    NeedsUpgrade { found: i64, known: i64 },
    #[error("there is no index in {0}")]
    NotFound(PathBuf),
    /// The caller gave something the index can't hold (a vector of zeros, too many stretches in one batch).
    #[error("{0}")]
    Invalid(String),
    /// A commit's outcome was unknown and the writer could not find out what the database holds. It refuses everything
    /// from then on; open the index again.
    #[error("the writer lost track of the index and refuses to go on; open it again")]
    Poisoned,
    /// Another writer has taken over the lock file (it was deleted while this one was open).
    #[error("the writer's lock file was replaced; another writer may be at work")]
    LockLost,
    /// The index this reader opened has been set aside or replaced by a new one. Open the index again.
    #[error("the index was replaced since it was opened; open it again")]
    Replaced,
    /// A step stopped on purpose by a test.
    #[cfg(feature = "test-hooks")]
    #[error("stopped on purpose at {0}")]
    Injected(&'static str),
    #[error("database: {0}")]
    Sqlite(rusqlite::Error),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode as C;
        if let rusqlite::Error::SqliteFailure(failure, message) = &e {
            let detail = message.clone().unwrap_or_else(|| failure.to_string());
            match failure.code {
                C::DiskFull => return Error::DiskFull,
                C::ReadOnly | C::PermissionDenied => return Error::ReadOnly(detail),
                C::DatabaseCorrupt | C::NotADatabase => {
                    return Error::Corrupt {
                        detail,
                        set_aside: None,
                    };
                }
                C::DatabaseBusy | C::DatabaseLocked => return Error::Busy,
                _ => {}
            }
        }
        Error::Sqlite(e)
    }
}

impl Error {
    /// An I/O error with what was being done when it happened.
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

    /// True for the errors that say the files themselves are bad (as opposed to the disk, the folder or the caller).
    pub fn is_corrupt(&self) -> bool {
        matches!(self, Error::Corrupt { .. })
    }
}
