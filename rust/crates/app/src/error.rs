//! What can go wrong in the program, as one type. A full disk, a damaged index and a missing model are told apart,
//! because the person is told three different things and the program does three different things next.

use std::path::PathBuf;

/// Result with this crate's error.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that stops a command or a stretch of work.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A command line that can't be used.
    #[error("{0}")]
    Usage(String),
    /// The index.
    #[error(transparent)]
    Store(#[from] store::Error),
    /// The model's file isn't where it should be.
    #[error("the model isn't there: {}", .0.display())]
    ModelMissing(PathBuf),
    /// The encoder failed.
    #[error("encoder: {0}")]
    Encoder(String),
    /// A file or folder of the program's own (not the person's).
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// What the system said.
        source: std::io::Error,
    },
    /// The settings handed over are not what this program reads.
    #[error("{0}")]
    Settings(String),
}

impl Error {
    /// An I/O error with what was being done.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io {
            context: context.into(),
            source,
        }
    }

    /// The disk is full: the work pauses, nothing is lost.
    pub fn is_disk_full(&self) -> bool {
        match self {
            Error::Store(store::Error::DiskFull) => true,
            Error::Io { source, .. } => matches!(
                source.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            ),
            _ => false,
        }
    }
}

impl From<llama::Error> for Error {
    fn from(e: llama::Error) -> Self {
        Error::Encoder(e.to_string())
    }
}
