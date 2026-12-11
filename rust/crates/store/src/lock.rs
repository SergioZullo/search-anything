//! The writer's lock file, and knowing whether a path still names the file that was opened.
//!
//! A lock is on a file, not on a name. Someone who deletes `writer.lock` while a writer is open lets a second writer
//! lock a new file of the same name, and both would think they hold the index. So the writer keeps the identity
//! (device and inode) of the file it locked and compares it with what the path names now, before every step that could
//! hurt the other one: a commit, a cut of the vector file's tail, a compaction, setting an index aside.

use crate::error::{Error, Result};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

pub type FileId = (u64, u64);

/// Device and inode of the file a path names. `None` where the system has no such notion (Windows: a file that is open
/// can't be deleted or replaced there, so the check isn't needed), or the path names nothing.
pub fn file_id_of(path: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn file_id(file: &File) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata().ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        None
    }
}

pub struct Lock {
    _file: File,
    path: PathBuf,
    id: Option<FileId>,
}

impl Lock {
    /// Locks `dir/writer.lock` exclusively. `WriterBusy` when another process (or writer) has it.
    pub fn take(dir: &Path) -> Result<Lock> {
        let path = dir.join("writer.lock");
        // Between opening and locking, the name may be given to another file: then what is locked is no lock at all.
        for _ in 0..5 {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Err(Error::WriterBusy),
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(Error::io(format!("locking {}", path.display()), e));
                }
            }
            let id = file_id(&file);
            // Where file ids exist, not being able to read one is not being able to tell: no lock.
            if cfg!(unix) && id.is_none() {
                return Err(Error::LockLost);
            }
            if id == file_id_of(&path) {
                return Ok(Lock {
                    _file: file,
                    path,
                    id,
                });
            }
        }
        Err(Error::LockLost)
    }

    /// Fails with `LockLost` if the name no longer belongs to the file that was locked.
    pub fn check(&self) -> Result<()> {
        if self.id.is_some() && file_id_of(&self.path) != self.id {
            return Err(Error::LockLost);
        }
        Ok(())
    }
}
