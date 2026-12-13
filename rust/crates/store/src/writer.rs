//! The one writer of an index.
//!
//! ## Why a lock file and not only `BEGIN IMMEDIATE`
//!
//! A commit appends to the vector file before its SQLite transaction starts, and a recovery cuts the file's tail. Neither
//! is covered by a database lock, so two writers could cut each other's rows off. `writer.lock` is held with an exclusive
//! advisory lock for as long as the `Writer` lives; the system lets go of it when the process ends, however it ends (a
//! `kill -9` included), so there is never a stale lock to clean up. `BEGIN IMMEDIATE` is still used for every
//! transaction, so a second connection that gets past the lock by mistake fails at the first write instead of racing.
//!
//! ## Order of a commit, and why a kill at any point leaves the index whole
//!
//! 1. The vectors of the batch are written to the vector file *at the offset the committed row count gives*, not at the
//!    end of the file. After a failed commit the file is longer than SQLite believes; writing at the end would move
//!    every later row.
//! 2. The vector file is synced.
//! 3. One SQLite transaction adds the contents, stretches, keyword rows and file links, and moves `vec_rows` (the count
//!    of committed rows) and `next_row` (the counter of keyword rowids) forward.
//!
//! A kill before 3 commits leaves rows past `vec_rows`: nothing refers to them, and the next writer cuts them off when it
//! opens the index. A kill during 3 rolls back with the transaction (SQLite's own guarantee). A kill after 3 has a
//! complete commit. There is no point at which a stretch refers to a row that isn't on disk, because 2 comes before 3.
//!
//! ## What "synced" means on a Mac, and what a power cut can do
//!
//! A kill of the process loses nothing the system has already accepted, so everything above holds for it whatever the
//! disk does. A power cut is stricter, and on macOS `fsync` doesn't ask the drive to empty its cache; only
//! `F_FULLFSYNC` does.
//!
//! * The vector file is synced with `File::sync_all`, which Rust makes `F_FULLFSYNC` on macOS. So when step 3 starts,
//!   its rows are on the platter, not in the drive's cache.
//! * An ordinary commit in SQLite's WAL mode with `synchronous=NORMAL` is *not* synced at all; the log is synced when
//!   it is checkpointed (`checkpoint_fullfsync=ON` here, so that is a full flush too). After a power cut the database
//!   can therefore come back as of an earlier commit (the log's valid prefix; its frames are checksummed), never as a
//!   mixture. An earlier commit means a smaller `vec_rows`: the later rows are a tail, cut on the next open (and the
//!   tail is as long as the lost commits together, which is not bounded by one commit: several unsynced commits can go
//!   at once while the synced vector file keeps all their rows). So the tail is cut whatever its length, but only when
//!   the state agrees with itself: the checksum of the position is right, every row up to `vec_rows` belongs to a
//!   stretch or is dead, and the header matches. When those disagree nothing is cut: the index is set aside whole.
//!   A stretch never refers to a row that isn't on disk, because the vector file was flushed before its commit was
//!   even written.
//! * A compaction is the one step that destroys something (the old vector file). So its switch commit is made durable
//!   first (`synchronous=FULL` and `fullfsync=ON` for that one transaction), and the old file is deleted only after a
//!   checkpoint has copied the switch into the database file (`checkpoint_fullfsync=ON`). A reader holding a snapshot
//!   from before the switch keeps the checkpoint from finishing; then the old file stays, and is removed by a later
//!   compaction, purge or open, when a checkpoint can pass.
//! * Two things that are not in step by design: the file's name in the directory (synced with the directory), and the
//!   database file's own pages, which are only as safe as SQLite's checkpoint makes them.
//!
//! ## When a commit's outcome is unknown
//!
//! `COMMIT` can report an error after it took effect (the disk failed after the log was written). The writer then does
//! not trust its own numbers: it reads the position back from the database and carries on from that. If it can't, it is
//! poisoned: every later call returns `Error::Poisoned`, and the next `Writer::open` starts from what the database says.

use crate::db::{self, DB_FILE, FILE_COLUMNS, Position};
use crate::error::{Error, Result};
use crate::lock::Lock;
use crate::scan::encode_row;
use crate::schema;
use crate::types::{
    Batch, CommitReport, ContentKey, Counts, DESCRIPTION_FIRST_LINE, DESCRIPTION_GAVE_UP,
    DESCRIPTION_GAVE_UP_FINAL, DESCRIPTION_NOTHING, DESCRIPTION_WRITTEN, DescribeReport,
    DescriptionCounts, DescriptionOutcome, FileInfo, FileOutcome, FileSeen, HEAD_STRETCHES,
    MAX_DESCRIPTION_CHARS, MAX_DESCRIPTIONS_PER_COMMIT, NewDescription, NewVectors, Outcome, Owed,
    OwedStretch, Seen, State, ToDescribe, VectorsReport,
};
use crate::vecfile::{self, DIM, ROW_BYTES};
use rusqlite::{Connection, OptionalExtension, params};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The most stretches one `commit` takes. 4,096 vectors are 6 MB to hold and to write.
pub const MAX_BATCH_STRETCHES: usize = 4096;
/// The most files one `commit` takes.
pub const MAX_BATCH_FILES: usize = 10_000;
/// Files `see_files`, `mark_gone` and `prune_outside` change per transaction.
pub const FILES_PER_TRANSACTION: usize = 1000;
/// How many `set-aside-*` folders are kept of each kind (each is a whole old index: damaged ones, and those made for another
/// model, counted apart so that changing model never pushes out the evidence of a damage). The oldest go when a new one is made, as the structure and description levels' do (`symbols`, `summaries`): what is in
/// them can be made again from the person's files, and without a bound a model changed often fills the disk.
pub const MAX_SET_ASIDE: usize = 2;
/// The most contents `purge_unreferenced` deletes in one call.
pub const MAX_PURGE: usize = 1000;
/// A compaction is worth it when this share of the vector file is rows nobody uses (and at least `MIN_DEAD_ROWS`).
pub const DEFAULT_COMPACT_SHARE: f64 = 0.25;
pub const MIN_DEAD_ROWS: u64 = 1024;
/// Rows a compaction reads at a time, and bytes it writes at a time.
const COPY_WINDOW_ROWS: usize = 256;
const COPY_WRITE_BYTES: usize = 1 << 20;

/// Contents a commit deletes by itself from those no file points at, so that a file that changes doesn't leave its old
/// content behind for ever.
pub const AUTO_PURGE: usize = 32;
/// Old vector files that may wait for a checkpoint at once. A third compaction waits until one is gone.
const MAX_RETIRED: usize = 2;
/// A commit looks again for a checkpoint that could delete an old vector file this often, after one was refused.
const SWEEP_EVERY_COMMITS: u32 = 50;
/// Contents `known()` remembers so the automatic purge leaves them alone until the next commit.
const MAX_PROTECTED: usize = 10_000;
const RESERVED_META: &[&str] = &[
    "fingerprint",
    "vec_generation",
    "vec_rows",
    "next_row",
    "state_check",
];

/// What the index is for. Everything that changes the stretches or their vectors is in `fingerprint`: the model, its
/// vector version, the cutter's version. A different fingerprint sets the index aside and starts a new one.
#[derive(Clone, Debug)]
pub struct Config {
    pub fingerprint: String,
    /// The home folder, taken off the front of a file's folders before they become keywords ("Source Invoices", not
    /// "Users sergio Source Invoices").
    pub home: Option<String>,
}

/// Why an index was moved out of the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetAsideReason {
    /// Made for another model or cutter.
    Fingerprint,
    Corrupt,
}

#[derive(Clone, Debug, Default)]
pub struct OpenReport {
    /// A new, empty index was made.
    pub created: bool,
    /// The old index, renamed, with the reason; `created` is true as well when the reason was the fingerprint.
    pub set_aside: Option<(PathBuf, SetAsideReason)>,
    /// Old set-aside folders this open deleted to keep to [`MAX_SET_ASIDE`] of each kind, oldest first.
    pub set_aside_removed: Vec<PathBuf>,
    /// Bytes cut off the end of the vector file: rows a killed commit had written and never committed.
    pub tail_cut_bytes: u64,
    /// Vector files of other generations that were deleted (a killed compaction's new file, or an old one).
    pub stale_files_removed: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub contents: usize,
    pub stretches: usize,
    pub rows_freed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactReport {
    pub rows_before: u64,
    pub rows_after: u64,
    pub generation: u64,
    /// The switch is committed but the pragmas of the writer's connection could not all be put back (retried at the next commit).
    pub pragmas_not_restored: bool,
    /// The switch is committed but the old vector file could not be swept yet (a later step will).
    pub sweep_failed: bool,
}

/// What `delete_vector_file` did.
enum Removal {
    Deleted,
    /// Could not be removed now (Windows: mapped); try again later.
    Kept,
    /// The database names this file: not touched.
    Refused,
}

pub struct Writer {
    dir: PathBuf,
    conn: Connection,
    config: Config,
    lock: Lock,
    vec: File,
    generation: u64,
    /// Rows SQLite has committed: where the next row goes.
    rows: u64,
    next_row: i64,
    /// Set when the writer can no longer say what the database holds.
    poisoned: Cell<bool>,
    /// Old vector files waiting for a checkpoint that covers the compaction that replaced them.
    retired: Vec<PathBuf>,
    /// The last checkpoint that was asked to cover the log was refused (a reader holds an older snapshot).
    sweep_refused: bool,
    commits_since_sweep: u32,
    /// A compaction could not put the connection's pragmas back; the next commit tries again.
    pragmas_dirty: bool,
    /// Contents `known()` said yes to since the last commit: the automatic purge leaves them, so the file that is
    /// about to link to one doesn't find it gone.
    protected: std::cell::RefCell<std::collections::HashSet<i64>>,
    #[cfg(feature = "test-hooks")]
    fault: Fault,
}

#[cfg(feature = "test-hooks")]
#[derive(Default)]
struct Fault {
    /// Fail once when this step is reached.
    step: Cell<Option<&'static str>>,
    /// Fail every write to the vector file as a full disk does.
    disk_full: Cell<bool>,
    /// The next `resync` fails.
    poison: Cell<bool>,
}

enum Existing {
    /// The file is there but no schema was ever committed (killed while it was made).
    Empty,
    Ready(Box<Ready>),
    OtherFingerprint,
}

struct Ready {
    conn: Connection,
    position: Position,
    vec: File,
    tail_cut: u64,
}

impl Writer {
    /// Opens the index in `dir`, making it if it isn't there, and becomes its only writer.
    pub fn open(dir: &Path, config: Config) -> Result<(Writer, OpenReport)> {
        if config.fingerprint.len() > vecfile::MAX_FINGERPRINT {
            return Err(Error::Invalid(format!(
                "the fingerprint is {} bytes; at most {} fit",
                config.fingerprint.len(),
                vecfile::MAX_FINGERPRINT
            )));
        }
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::io(format!("making {}", dir.display()), e))?;
        let lock = Lock::take(dir)?;
        let mut report = OpenReport::default();
        let db_path = dir.join(DB_FILE);

        let mut existing = None;
        if db_path.exists() {
            match open_existing(dir, &db_path, &config, &lock) {
                Ok(Existing::OtherFingerprint) => {
                    let moved = set_aside(dir, "other-model", &lock)?;
                    report.set_aside = Some((moved, SetAsideReason::Fingerprint));
                }
                Ok(other) => existing = Some(other),
                Err(Error::Corrupt { detail, .. }) => {
                    let moved = set_aside(dir, "damaged", &lock)?;
                    return Err(Error::Corrupt {
                        detail,
                        set_aside: Some(moved),
                    });
                }
                Err(other) => return Err(other),
            }
        }

        let mut writer = match existing {
            Some(Existing::Ready(r)) => {
                report.tail_cut_bytes = r.tail_cut;
                Writer {
                    dir: dir.to_owned(),
                    conn: r.conn,
                    config,
                    lock,
                    vec: r.vec,
                    generation: r.position.generation,
                    rows: r.position.rows,
                    next_row: r.position.next_row,
                    poisoned: Cell::new(false),
                    retired: Vec::new(),
                    sweep_refused: false,
                    commits_since_sweep: 0,
                    pragmas_dirty: false,
                    protected: Default::default(),
                    #[cfg(feature = "test-hooks")]
                    fault: Fault::default(),
                }
            }
            other => {
                // A new index. If vector files with rows in them are lying here without a database (it was deleted, or
                // damaged to nothing), they are somebody's vectors: they are put aside with whatever is left of the
                // database, not deleted. A vector file with only its header is what a killed first start leaves.
                drop(other);
                if vector_files_hold_data(dir)? {
                    let moved = set_aside(dir, "no-database", &lock)?;
                    report.set_aside = Some((moved, SetAsideReason::Corrupt));
                } else {
                    lock.check()?;
                    remove_vector_files(dir, None)?;
                }
                let conn = db::open(&db_path, true)?;
                let vec = vecfile::create(&vecfile::path_of(dir, 1), 1, &config.fingerprint)?;
                vecfile::sync_dir(dir)?;
                let tx = conn.unchecked_transaction()?;
                schema::create(&tx, &config.fingerprint, 1)?;
                schema::ensure_description_index(&tx)?;
                tx.commit()?;
                report.created = true;
                Writer {
                    dir: dir.to_owned(),
                    conn,
                    config,
                    lock,
                    vec,
                    generation: 1,
                    rows: 0,
                    next_row: 1,
                    poisoned: Cell::new(false),
                    retired: Vec::new(),
                    sweep_refused: false,
                    commits_since_sweep: 0,
                    pragmas_dirty: false,
                    protected: Default::default(),
                    #[cfg(feature = "test-hooks")]
                    fault: Fault::default(),
                }
            }
        };
        writer
            .conn
            .pragma_update(None, "checkpoint_fullfsync", true)?;
        report.stale_files_removed = writer.remove_stale()?;
        // Old set-aside copies past the limit go now, once an index is open (a failed open leaves them for the next).
        report.set_aside_removed = drop_old_set_asides(dir);
        Ok((writer, report))
    }

    /// Deletes vector files that aren't the current generation's. A later generation is a compaction that never
    /// switched: nothing refers to it. An earlier one is the file a compaction replaced: it is deleted only when a
    /// checkpoint has made the switch durable (otherwise a power cut could bring back a database that names it).
    fn remove_stale(&mut self) -> Result<usize> {
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.dir)
            .map_err(|e| Error::io(format!("reading {}", self.dir.display()), e))?
            .flatten()
        {
            let Some(g) = vecfile::generation_of_name(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            if g > self.generation {
                if matches!(self.delete_vector_file(&entry.path())?, Removal::Deleted) {
                    removed += 1;
                }
            } else if g < self.generation && !self.retired.contains(&entry.path()) {
                if self.retired.len() >= MAX_RETIRED {
                    // Left on disk; a later open or sweep sees it again.
                    continue;
                }
                self.retired.push(entry.path());
            }
        }
        removed += self.sweep_retired()?;
        Ok(removed)
    }

    /// The one way a vector file is deleted. Before anything goes: this writer still holds the lock, and the database
    /// is read to see which file it names now; that one is never deleted, whatever the caller believes.
    fn delete_vector_file(&self, path: &Path) -> Result<Removal> {
        self.lock.check()?;
        let named = db::read_position(&self.conn)?.generation;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if name.as_deref().and_then(vecfile::generation_of_name) == Some(named) {
            return Ok(Removal::Refused);
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(Removal::Deleted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Removal::Deleted),
            // Windows, still mapped: tried again later.
            Err(_) => Ok(Removal::Kept),
        }
    }

    /// Deletes the retired vector files if a checkpoint can now copy the whole log into the database file; otherwise
    /// leaves them for the next time. Returns how many files were deleted.
    fn sweep_retired(&mut self) -> Result<usize> {
        self.commits_since_sweep = 0;
        if self.retired.is_empty() {
            self.sweep_refused = false;
            return Ok(0);
        }
        let (busy, log, done): (i64, i64, i64) =
            self.conn
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
        // Everything in the log is in the database file when log and done are equal.
        if busy != 0 || log != done {
            self.sweep_refused = true;
            return Ok(0);
        }
        self.sweep_refused = false;
        let mut removed = 0;
        for path in std::mem::take(&mut self.retired) {
            match self.delete_vector_file(&path) {
                Ok(Removal::Deleted) => removed += 1,
                Ok(Removal::Refused) => {}
                Ok(Removal::Kept) | Err(_) => self.retired.push(path),
            }
        }
        vecfile::sync_dir(&self.dir)?;
        Ok(removed)
    }

    /// Puts the connection's pragmas back to what ordinary commits use.
    fn restore_pragmas(&self) -> Result<()> {
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        self.conn.pragma_update(None, "fullfsync", false)?;
        Ok(())
    }

    /// Every call starts here: a writer that lost track of the database does nothing more.
    fn guard(&self) -> Result<()> {
        if self.poisoned.get() {
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// After an error from a COMMIT, whose outcome is unknown: read back where the database says things stand.
    fn resync(&mut self) {
        let outcome = (|| -> Result<()> {
            #[cfg(feature = "test-hooks")]
            if self.fault.poison.replace(false) {
                return Err(Error::Poisoned);
            }
            let position = db::read_position(&self.conn)?;
            if position.generation != self.generation {
                if position.generation > self.generation && self.retired.len() < MAX_RETIRED + 1 {
                    self.retired
                        .push(vecfile::path_of(&self.dir, self.generation));
                }
                let path = vecfile::path_of(&self.dir, position.generation);
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
                self.vec = file;
            }
            self.generation = position.generation;
            self.rows = position.rows;
            self.next_row = position.next_row;
            Ok(())
        })();
        if outcome.is_err() {
            self.poisoned.set(true);
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The vector file's generation: 1, then one more after each compaction.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Rows committed to the vector file, dead ones included.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn counts(&self) -> Result<Counts> {
        self.guard()?;
        db::counts(&self.conn)
    }

    /// Rows of the keyword index (one per file and per stretch). Reads the whole table.
    pub fn keyword_rows(&self) -> Result<u64> {
        self.guard()?;
        db::keyword_rows(&self.conn)
    }

    /// `["ok"]`, or what SQLite found wrong. Reads the whole database.
    pub fn integrity_check(&self) -> Result<Vec<String>> {
        self.guard()?;
        db::integrity_check(&self.conn)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.guard()?;
        db::meta(&self.conn, key)
    }

    /// Keeps a note of the caller's in the index (`vector_source`, say). The store's own keys can't be written.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.guard()?;
        if RESERVED_META.contains(&key) {
            return Err(Error::Invalid(format!("\"{key}\" belongs to the store")));
        }
        db::set_meta(&self.conn, key, value)
    }

    // ----- files ------------------------------------------------------------------------------------------------

    /// Records what the crawler saw. A new path is added as pending; a path whose size, date, device, inode or kind
    /// changed lets go of its content and is pending again; the rest is left as it is. Answers one `Seen` per file.
    pub fn see_files(&mut self, files: &[FileSeen]) -> Result<Vec<Seen>> {
        self.guard()?;
        self.lock.check()?;
        let mut out = Vec::with_capacity(files.len());
        for chunk in files.chunks(FILES_PER_TRANSACTION) {
            let tx = db::begin(&self.conn)?;
            let mut next_row = self.next_row;
            {
                let mut find = tx.prepare_cached(
                    "SELECT id, root, size, mtime_ns, device, inode, kind, content FROM files WHERE path = ?1",
                )?;
                let mut insert = tx.prepare_cached(
                    "INSERT INTO files(path, root, size, mtime_ns, device, inode, kind, kind_rank, name_row)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )?;
                let mut insert_name =
                    tx.prepare_cached("INSERT INTO fts(rowid, name, body) VALUES(?1, ?2, ?3)")?;
                let mut changed = tx.prepare_cached(
                    "UPDATE files SET root = ?2, size = ?3, mtime_ns = ?4, device = ?5, inode = ?6, kind = ?7,
                         kind_rank = ?8, content = NULL, state = 'pending', detail = NULL, indexed_at = NULL
                     WHERE id = ?1",
                )?;
                let mut set_root = tx.prepare_cached("UPDATE files SET root = ?2 WHERE id = ?1")?;
                for f in chunk {
                    let found = find
                        .query_row([f.path.as_str()], |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, i64>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, Option<i64>>(7)?,
                            ))
                        })
                        .optional()?;
                    let (size, device, inode) = (f.size as i64, f.device as i64, f.inode as i64);
                    match found {
                        None => {
                            let (name, body) =
                                schema::name_row_text(&f.path, self.config.home.as_deref());
                            insert.execute(params![
                                f.path,
                                f.root,
                                size,
                                f.mtime_ns,
                                device,
                                inode,
                                f.kind,
                                schema::kind_rank(&f.kind),
                                next_row
                            ])?;
                            insert_name.execute(params![next_row, name, body])?;
                            next_row += 1;
                            out.push(Seen::New);
                        }
                        Some((id, root, s, m, d, i, k, _))
                            if s == size
                                && m == f.mtime_ns
                                && d == device
                                && i == inode
                                && k == f.kind =>
                        {
                            if root != f.root {
                                set_root.execute(params![id, f.root])?;
                            }
                            out.push(Seen::Unchanged);
                        }
                        Some((id, _, _, _, _, _, _, old_content)) => {
                            changed.execute(params![
                                id,
                                f.root,
                                size,
                                f.mtime_ns,
                                device,
                                inode,
                                f.kind,
                                schema::kind_rank(&f.kind)
                            ])?;
                            note_unlinked(&tx, old_content)?;
                            out.push(Seen::Changed);
                        }
                    }
                }
            }
            if next_row != self.next_row {
                db::write_position(
                    &tx,
                    &Position {
                        generation: self.generation,
                        rows: self.rows,
                        next_row,
                    },
                )?;
            }
            if let Err(e) = tx.commit() {
                self.resync();
                return Err(e.into());
            }
            self.next_row = next_row;
        }
        Ok(out)
    }

    /// The files at these paths are gone from disk: their rows go, name entry included. A content that no file points
    /// at any more stays until `purge_unreferenced` takes it. Returns how many were in the index.
    pub fn mark_gone(&mut self, paths: &[String]) -> Result<usize> {
        self.guard()?;
        self.lock.check()?;
        let mut gone = 0;
        for chunk in paths.chunks(FILES_PER_TRANSACTION) {
            let tx = db::begin(&self.conn)?;
            {
                let mut find =
                    tx.prepare_cached("SELECT id, name_row FROM files WHERE path = ?1")?;
                for path in chunk {
                    let found: Option<(i64, i64)> = find
                        .query_row([path.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    if let Some((id, name_row)) = found {
                        delete_file(&tx, id, name_row)?;
                        gone += 1;
                    }
                }
            }
            tx.commit()?;
        }
        Ok(gone)
    }

    /// Takes out up to `limit` files that are not inside any of the folders `keep` (a folder the person removed). Call
    /// again until it returns 0. `keep` can't be empty: that would be every file.
    ///
    /// By where a file is, not by the folder it was filed under: a folder chosen inside a kept one, and taken away now,
    /// leaves its files where they are (the Swift engine's prune is by path as well). The next sync files them under the
    /// folder that has them.
    pub fn prune_outside(&mut self, keep: &[String], limit: usize) -> Result<usize> {
        self.guard()?;
        self.lock.check()?;
        if keep.is_empty() {
            return Err(Error::Invalid(
                "prune_outside needs at least one folder to keep".into(),
            ));
        }
        let limit = limit.clamp(1, FILES_PER_TRANSACTION);
        let tx = db::begin(&self.conn)?;
        // Each kept folder is a range of paths: from `folder/` up to what no path of a folder can reach.
        let ranges: Vec<String> = keep
            .iter()
            .flat_map(|folder| {
                let mut from = folder.clone();
                if !from.ends_with(['/', std::path::MAIN_SEPARATOR]) {
                    from.push(std::path::MAIN_SEPARATOR);
                }
                let to = format!("{from}\u{10FFFF}");
                [from, to]
            })
            .collect();
        let inside = vec!["(path >= ? AND path < ?)"; keep.len()].join(" OR ");
        let victims: Vec<(i64, i64)> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, name_row FROM files WHERE NOT ({inside}) LIMIT {limit}"
            ))?;
            stmt.query_map(rusqlite::params_from_iter(&ranges), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        for &(id, name_row) in &victims {
            delete_file(&tx, id, name_row)?;
        }
        tx.commit()?;
        Ok(victims.len())
    }

    /// Same file at a new path (a move or rename): the row and its name entry change; nothing is read again.
    /// Returns false when nothing is at `from`.
    pub fn move_file(&mut self, from: &str, to: &str, root: &str) -> Result<bool> {
        self.guard()?;
        self.lock.check()?;
        let tx = db::begin(&self.conn)?;
        let found: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, name_row FROM files WHERE path = ?1",
                [from],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, name_row)) = found else {
            return Ok(false);
        };
        // Something else at the new path was replaced by this file (a rename over an existing name): its row goes.
        let taken: Option<(i64, i64)> = tx
            .query_row(
                "SELECT id, name_row FROM files WHERE path = ?1 AND id != ?2",
                params![to, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((taken_id, taken_name_row)) = taken {
            delete_file(&tx, taken_id, taken_name_row)?;
        }
        tx.execute(
            "UPDATE files SET path = ?2, root = ?3 WHERE id = ?1",
            params![id, to, root],
        )?;
        let (name, body) = schema::name_row_text(to, self.config.home.as_deref());
        tx.execute(
            "UPDATE fts SET name = ?2, body = ?3 WHERE rowid = ?1",
            params![name_row, name, body],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Up to `limit` files waiting to be read, in the order the Swift engine reads them: by kind (screenshots first, then
    /// pictures, PDFs, documents, audio, video, the rest), newest first, the id as the last word so the order is the
    /// same every time. `roots`: only files found under these folders (the ones connected right now). Files that are
    /// done, skipped or failed leave the list, so asking again gives the next ones.
    pub fn pending(&self, limit: usize, roots: Option<&[String]>) -> Result<Vec<FileInfo>> {
        self.guard()?;
        let (filter, values) = roots_filter(roots);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FILE_COLUMNS} FROM files WHERE state = 'pending'{filter}
             ORDER BY kind_rank, mtime_ns DESC, id LIMIT {}",
            limit.min(i64::MAX as usize)
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(db::file_from_row(r)?);
        }
        Ok(out)
    }

    pub fn pending_count(&self, roots: Option<&[String]>) -> Result<u64> {
        self.guard()?;
        let (filter, values) = roots_filter(roots);
        let n: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM files WHERE state = 'pending'{filter}"),
            rusqlite::params_from_iter(values),
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn file(&self, path: &str) -> Result<Option<FileInfo>> {
        self.guard()?;
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {FILE_COLUMNS} FROM files WHERE path = ?1"))?;
        let mut rows = stmt.query([path])?;
        match rows.next()? {
            Some(r) => Ok(Some(db::file_from_row(r)?)),
            None => Ok(None),
        }
    }

    // ----- contents ---------------------------------------------------------------------------------------------

    /// The content with this hash and variant, if it was read before: the file that has it needs no trip through the
    /// encoder, only a row (`commit` with `Outcome::Content`).
    pub fn known(&self, key: &ContentKey) -> Result<Option<i64>> {
        self.guard()?;
        let id = known(&self.conn, key)?;
        if let Some(id) = id {
            let mut keep = self.protected.borrow_mut();
            if keep.len() < MAX_PROTECTED {
                keep.insert(id);
            }
        }
        Ok(id)
    }

    /// Writes a batch: new contents with their stretches and vectors, and where each file ends up. See the module's
    /// notes for the order. A failure (`DiskFull`, say) leaves the index as it was; the same batch can be tried again.
    pub fn commit(&mut self, batch: &Batch) -> Result<CommitReport> {
        self.commit_expecting(batch, &Default::default())
    }

    /// `commit`, for files that were read some time ago: `read` gives, by path, the size and `mtime_ns` the reader saw.
    /// A file whose row says something else changed in the meantime (`see_files` made it pending again): it is left
    /// pending, whatever the outcome says, and counted in `CommitReport::files_changed`. A path not in `read` is not
    /// checked. A file whose content is neither in the batch nor in the index any more is left pending too, and counted
    /// in `files_content_gone`.
    pub fn commit_expecting(
        &mut self,
        batch: &Batch,
        read: &std::collections::HashMap<String, (u64, i64)>,
    ) -> Result<CommitReport> {
        self.guard()?;
        self.lock.check()?;
        if self.pragmas_dirty && self.restore_pragmas().is_ok() {
            self.pragmas_dirty = false;
        }
        let stretches: usize = batch.contents.iter().map(|c| c.stretches.len()).sum();
        if stretches > MAX_BATCH_STRETCHES {
            return Err(Error::Invalid(format!(
                "a batch has at most {MAX_BATCH_STRETCHES} stretches, this one {stretches}"
            )));
        }
        if batch.files.len() > MAX_BATCH_FILES {
            return Err(Error::Invalid(format!(
                "a batch has at most {MAX_BATCH_FILES} files, this one {}",
                batch.files.len()
            )));
        }
        let mut report = CommitReport::default();
        // Which contents need storing, and their vectors as bytes.
        let mut seen_keys = std::collections::HashSet::new();
        let mut fresh = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        for c in &batch.contents {
            if !seen_keys.insert(&c.key) {
                return Err(Error::Invalid(
                    "a batch holds the same content twice".into(),
                ));
            }
            for s in &c.stretches {
                if let Some(v) = &s.vector {
                    check_vector(v)?;
                    if s.owed {
                        return Err(Error::Invalid(
                            "a stretch has a vector and is also said to owe one".into(),
                        ));
                    }
                }
            }
            if known(&self.conn, &c.key)?.is_some() {
                report.contents_known += 1;
                continue;
            }
            for s in &c.stretches {
                if let Some(v) = &s.vector {
                    encode_row(v, &mut bytes);
                    report.vectors_added += 1;
                }
            }
            report.contents_added += 1;
            report.stretches_added += c.stretches.len();
            report.stretches_owed += c.stretches.iter().filter(|s| s.owed).count();
            fresh.push(c);
        }

        // 1 and 2: the vectors, at the committed offset, then on disk.
        if !bytes.is_empty() {
            #[cfg(feature = "test-hooks")]
            if self.fault.disk_full.get() {
                return Err(Error::DiskFull);
            }
            vecfile::write_all_at(&self.vec, &bytes, vecfile::bytes_for(self.rows))
                .map_err(|e| Error::io("writing the vector file", e))?;
            self.fault("after-vector-write")?;
            self.vec
                .sync_all()
                .map_err(|e| Error::io("syncing the vector file", e))?;
        }
        self.fault("after-vector-sync")?;

        // 3: the transaction.
        let tx = db::begin(&self.conn)?;
        let mut row = self.rows;
        let mut next_row = self.next_row;
        {
            let mut add_content =
                tx.prepare_cached("INSERT INTO contents(hash, variant, title) VALUES(?1, ?2, ?3)")?;
            let mut add_stretch = tx.prepare_cached(
                "INSERT INTO stretches(id, content, ordinal, first_line, last_line, vec_row)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut add_words = tx.prepare_cached(
                "INSERT INTO fts(rowid, name, body, original) VALUES(?1, '', ?2, ?3)",
            )?;
            let mut add_owed =
                tx.prepare_cached("INSERT INTO owed(content, ordinal) VALUES(?1, ?2)")?;
            for c in &fresh {
                add_content.execute(params![&c.key.hash[..], c.key.variant, c.title])?;
                let content_id = tx.last_insert_rowid();
                for (ordinal, s) in c.stretches.iter().enumerate() {
                    let vec_row = s.vector.as_ref().map(|_| {
                        let r = row;
                        row += 1;
                        // Rows are far below 2^32 (`db::MAX_ROWS`), checked where the position is read.
                        i64::try_from(r).unwrap_or(i64::MAX)
                    });
                    add_stretch.execute(params![
                        next_row,
                        content_id,
                        ordinal as i64,
                        s.first_line,
                        s.last_line,
                        vec_row
                    ])?;
                    let (body, original) = schema::stretch_row_text(&s.text);
                    add_words.execute(params![next_row, body, original])?;
                    if s.owed {
                        add_owed.execute(params![content_id, ordinal as i64])?;
                    }
                    next_row += 1;
                }
            }

            let now = now_secs();
            let mut find_file =
                tx.prepare_cached("SELECT id, size, mtime_ns FROM files WHERE path = ?1")?;
            let mut find_content =
                tx.prepare_cached("SELECT id FROM contents WHERE hash = ?1 AND variant = ?2")?;
            let mut old_content = tx.prepare_cached("SELECT content FROM files WHERE id = ?1")?;
            let mut finish = tx.prepare_cached(
                "UPDATE files SET content = ?2, state = ?3, detail = ?4, indexed_at = ?5 WHERE id = ?1",
            )?;
            for FileOutcome { path, outcome } in &batch.files {
                let found: Option<(i64, i64, i64)> = find_file
                    .query_row([path.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?;
                let Some((id, size, mtime_ns)) = found else {
                    report.files_missing += 1;
                    continue;
                };
                if let Some(&(read_size, read_mtime)) = read.get(path)
                    && (read_size as i64 != size || read_mtime != mtime_ns)
                {
                    report.files_changed += 1;
                    continue;
                }
                match outcome {
                    Outcome::Content(key) => {
                        let content: Option<i64> = find_content
                            .query_row(params![&key.hash[..], key.variant], |r| r.get(0))
                            .optional()?;
                        // Neither in the batch nor in the index (one that was `known` may have been purged since): the
                        // file stays pending, to be read again, and the batch goes on.
                        let Some(content) = content else {
                            report.files_content_gone += 1;
                            continue;
                        };
                        let before: Option<i64> = old_content.query_row([id], |r| r.get(0))?;
                        finish.execute(params![id, content, "done", None::<String>, now])?;
                        tx.execute("DELETE FROM orphans WHERE content = ?1", [content])?;
                        if before != Some(content) {
                            note_unlinked(&tx, before)?;
                        }
                    }
                    Outcome::Mark { state, detail } => {
                        let before: Option<i64> = old_content.query_row([id], |r| r.get(0))?;
                        finish.execute(params![
                            id,
                            None::<i64>,
                            state.as_str(),
                            detail.as_deref(),
                            now
                        ])?;
                        note_unlinked(&tx, before)?;
                    }
                }
            }
        }
        // A content that came in with no file at all is nobody's from the start.
        for c in &fresh {
            if let Some(id) = known(&tx, &c.key)? {
                note_unlinked(&tx, Some(id))?;
            }
        }
        // A few of the contents nobody has any more go with every commit, so a file that changes doesn't leave the old
        // one behind for ever. The rest wait for `purge_unreferenced`.
        purge_in(&tx, AUTO_PURGE, &self.protected.borrow())?;
        if row != self.rows || next_row != self.next_row {
            db::write_position(
                &tx,
                &Position {
                    generation: self.generation,
                    rows: row,
                    next_row,
                },
            )?;
        }
        self.fault("before-commit")?;
        // An error from COMMIT doesn't say whether it took effect. Either way the next step reads the position back.
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.rows = row;
        self.next_row = next_row;
        self.protected.borrow_mut().clear();
        // Old vector files: look again for a checkpoint every so often, or at once if the last one wasn't refused.
        self.commits_since_sweep += 1;
        if !self.retired.is_empty()
            && (!self.sweep_refused || self.commits_since_sweep >= SWEEP_EVERY_COMMITS)
        {
            let _ = self.sweep_retired();
        }
        self.fault("after-commit")?;
        Ok(report)
    }

    // ----- vectors that come after the words --------------------------------------------------------------------

    /// Whether any content that a file points at owes a vector.
    pub fn has_owed(&self) -> Result<bool> {
        self.guard()?;
        if !db::has_owed_table(&self.conn)? {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {})", db::OWING_ROWS),
            [],
            |r| r.get(0),
        )?)
    }

    /// Whether this content owes a vector and some file points at it.
    pub fn owes(&self, content: i64) -> Result<bool> {
        self.guard()?;
        if !db::has_owed_table(&self.conn)? {
            return Ok(false);
        }
        Ok(self.conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {} AND o.content = ?1)",
                db::OWING_ROWS
            ),
            [content],
            |r| r.get(0),
        )?)
    }

    /// How many contents owe a vector (those some file points at).
    pub fn owed_count(&self) -> Result<u64> {
        self.guard()?;
        db::owed_contents(&self.conn)
    }

    /// The contents that owe vectors, oldest first (the order their words were written in), as many as `max_contents`
    /// and until `max_stretches` stretches are listed (the first content is listed whatever its size: at most
    /// `MAX_BATCH_STRETCHES`). Contents no file points at are not listed.
    pub fn owed_contents(&self, max_contents: usize, max_stretches: usize) -> Result<Vec<Owed>> {
        self.guard()?;
        if !db::has_owed_table(&self.conn)? {
            return Ok(Vec::new());
        }
        // Walks the debts in order of content, one seek each: a list that asks only for the first few must not read them
        // all (a listing of every debt first took 92 ms with 300,000 stretches owed).
        let mut next = self.conn.prepare_cached(
            "SELECT content FROM owed WHERE content > ?1 ORDER BY content LIMIT 1",
        )?;
        let mut out = Vec::new();
        let mut stretches = 0usize;
        let mut after = i64::MIN;
        while out.len() < max_contents && (out.is_empty() || stretches < max_stretches) {
            let Some(id) = next.query_row([after], |r| r.get::<_, i64>(0)).optional()? else {
                break;
            };
            after = id;
            // A row that names nothing owed (the content is nobody's, or its stretches have their vectors) is passed by.
            if let Some(owed) = load_owed(&self.conn, id)? {
                stretches += owed.stretches.len();
                out.push(owed);
            }
        }
        Ok(out)
    }

    /// What these contents owe, in the order given: the ones that owe nothing now (paid, purged, or nobody's) are left
    /// out. For the files a person just changed, whose contents are paid first. Stops once `max_stretches` stretches
    /// are listed (the first content is listed whatever its size). Returns what is owed and how many of `contents`
    /// were looked at; the rest were not and are for the caller to ask about again.
    pub fn owed_among(&self, contents: &[i64], max_stretches: usize) -> Result<(Vec<Owed>, usize)> {
        self.guard()?;
        if !db::has_owed_table(&self.conn)? {
            return Ok((Vec::new(), contents.len()));
        }
        let mut out = Vec::new();
        let mut stretches = 0usize;
        let mut looked = 0usize;
        for &id in contents {
            if !out.is_empty() && stretches >= max_stretches {
                break;
            }
            looked += 1;
            if let Some(owed) = load_owed(&self.conn, id)? {
                stretches += owed.stretches.len();
                out.push(owed);
            }
        }
        Ok((out, looked))
    }

    /// Pays the debts of these contents with the vectors the encoder made: each content's vectors go to the vector file
    /// and are synced, then one transaction gives its stretches their rows and takes it off the list of what is owed.
    /// A content is paid whole or not at all (`vectors` must be exactly its owed stretches), and a kill at any point
    /// leaves the index as `commit` does (see the notes at the top). A content that owes nothing any more (purged, or
    /// nobody's now) is left out and counted.
    pub fn commit_vectors(&mut self, items: &[NewVectors]) -> Result<VectorsReport> {
        self.guard()?;
        self.lock.check()?;
        if self.pragmas_dirty && self.restore_pragmas().is_ok() {
            self.pragmas_dirty = false;
        }
        let total: usize = items.iter().map(|i| i.vectors.len()).sum();
        if total > MAX_BATCH_STRETCHES {
            return Err(Error::Invalid(format!(
                "a batch has at most {MAX_BATCH_STRETCHES} stretches, this one {total}"
            )));
        }
        let mut report = VectorsReport::default();
        let mut seen = std::collections::HashSet::new();
        let mut apply: Vec<&NewVectors> = Vec::new();
        for item in items {
            if !seen.insert(item.content) {
                return Err(Error::Invalid("a batch pays the same content twice".into()));
            }
            for (_, v) in &item.vectors {
                check_vector(v)?;
            }
            let Some(wanted) = owed_ids(&self.conn, item.content)? else {
                report.contents_gone += 1;
                continue;
            };
            let given: std::collections::BTreeSet<i64> =
                item.vectors.iter().map(|(id, _)| *id).collect();
            if given.len() != item.vectors.len() || given != wanted {
                return Err(Error::Invalid(format!(
                    "the vectors for content {} are not exactly the stretches it owes",
                    item.content
                )));
            }
            apply.push(item);
        }
        if apply.is_empty() {
            return Ok(report);
        }
        let mut bytes: Vec<u8> = Vec::new();
        for item in &apply {
            for (_, v) in &item.vectors {
                encode_row(v, &mut bytes);
            }
        }
        #[cfg(feature = "test-hooks")]
        if self.fault.disk_full.get() {
            return Err(Error::DiskFull);
        }
        vecfile::write_all_at(&self.vec, &bytes, vecfile::bytes_for(self.rows))
            .map_err(|e| Error::io("writing the vector file", e))?;
        self.fault("after-vector-write")?;
        self.vec
            .sync_all()
            .map_err(|e| Error::io("syncing the vector file", e))?;
        self.fault("after-vector-sync")?;

        let tx = db::begin(&self.conn)?;
        let mut row = self.rows;
        {
            let mut give_row = tx.prepare_cached(
                "UPDATE stretches SET vec_row = ?2 WHERE id = ?1 AND vec_row IS NULL",
            )?;
            let mut paid = tx.prepare_cached("DELETE FROM owed WHERE content = ?1")?;
            for item in &apply {
                for (id, _) in &item.vectors {
                    let r = i64::try_from(row).unwrap_or(i64::MAX);
                    if give_row.execute(params![id, r])? != 1 {
                        return Err(Error::Corrupt {
                            detail: format!("stretch {id} owed a vector and has one, or is gone"),
                            set_aside: None,
                        });
                    }
                    row += 1;
                }
                paid.execute([item.content])?;
                report.contents_paid += 1;
                report.vectors_added += item.vectors.len();
            }
        }
        if row != self.rows {
            db::write_position(
                &tx,
                &Position {
                    generation: self.generation,
                    rows: row,
                    next_row: self.next_row,
                },
            )?;
        }
        self.fault("before-commit")?;
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.rows = row;
        self.commits_since_sweep += 1;
        if !self.retired.is_empty()
            && (!self.sweep_refused || self.commits_since_sweep >= SWEEP_EVERY_COMMITS)
        {
            let _ = self.sweep_retired();
        }
        self.fault("after-commit")?;
        Ok(report)
    }

    /// A content whose vectors can't be made (the encoder refused a stretch of it): its files fail with `why`, and the
    /// content, words and all, leaves the index, as it did when words and vectors were written together. Returns the
    /// paths of the files that failed.
    pub fn give_up_vectors(&mut self, content: i64, why: &str) -> Result<Vec<String>> {
        self.guard()?;
        self.lock.check()?;
        let tx = db::begin(&self.conn)?;
        let paths: Vec<String> = {
            let mut stmt =
                tx.prepare_cached("SELECT path FROM files WHERE content = ?1 ORDER BY path")?;
            let rows = stmt.query_map([content], |r| r.get(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        tx.execute(
            "UPDATE files SET content = NULL, state = ?2, detail = ?3, indexed_at = ?4 WHERE content = ?1",
            params![content, State::Failed.as_str(), why, now_secs()],
        )?;
        // The content goes whole, words included: a copy of the same bytes that comes later must be read again and meet
        // the encoder's refusal again, as it did when words and vectors were written together.
        tx.execute("DELETE FROM orphans WHERE content = ?1", [content])?;
        delete_content_rows(&tx, content, &mut PurgeReport::default())?;
        self.fault("before-commit")?;
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.fault("after-commit")?;
        Ok(paths)
    }

    // ----- descriptions -----------------------------------------------------------------------------------------

    /// Documents (files of kind `doc` or `pdf`) that some file points at and that have no description and no mark yet,
    /// with ids after `after`, in id order, at most `limit`. Each comes with the start of its text as the index holds it:
    /// its first [`HEAD_STRETCHES`] stretches, each cut to `max_chars` characters, so that nothing the size of a PDF page
    /// is held. The text is the index's, as the meaning stage reads it, not the file's: the file is not read again.
    ///
    /// With `retry`, the contents the level gave up on once (a [`DESCRIPTION_GAVE_UP`] mark) are listed too: the caller
    /// asks for them at the start of a run and, going on with `after` from where it was, never meets one twice in a run.
    pub fn to_describe(
        &self,
        after: i64,
        limit: usize,
        max_chars: usize,
        retry: bool,
    ) -> Result<Vec<ToDescribe>> {
        self.guard()?;
        let limit = i64::try_from(limit.min(1000)).unwrap_or(1000);
        let max_chars = i64::try_from(max_chars.clamp(1, 100_000)).unwrap_or(100_000);
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT c.id, c.title, c.variant FROM contents c
             WHERE c.id > ?1 AND ({WAITING_FOR_DESCRIPTION} OR (?3 AND {RETRYING_DESCRIPTION}))
             ORDER BY c.id LIMIT ?2"
        ))?;
        let heads: Vec<(i64, Option<String>, String)> = stmt
            .query_map(params![after, limit, retry], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut text = self.conn.prepare_cached(
            "SELECT substr(coalesce(f.original, f.body), 1, ?2)
             FROM stretches s JOIN fts f ON f.rowid = s.id
             WHERE s.content = ?1 AND s.first_line <> ?3 ORDER BY s.ordinal LIMIT ?4",
        )?;
        let mut out = Vec::with_capacity(heads.len());
        for (content, title, variant) in heads {
            let head: Vec<String> = text
                .query_map(
                    params![
                        content,
                        max_chars,
                        DESCRIPTION_FIRST_LINE,
                        HEAD_STRETCHES as i64
                    ],
                    |r| r.get(0),
                )?
                .collect::<std::result::Result<_, _>>()?;
            out.push(ToDescribe {
                content,
                title,
                variant,
                head,
            });
        }
        Ok(out)
    }

    /// Stores what became of up to [`MAX_DESCRIPTIONS_PER_COMMIT`] contents, in one transaction: a description becomes
    /// the content's last stretch (`first_line` 0), with its words in the keyword index at once and a row in `owed` (the
    /// meaning stage gives it a vector as it does any stretch); a mark is a stretch with no words and no debt. A content
    /// that is gone, that nobody points at, or that already has either is left alone and counted. A text that is not words (empty, no
    /// letters, over [`MAX_DESCRIPTION_CHARS`] characters, a control character) is stored as a give-up mark instead, and the
    /// rest of the batch is written: what the encoder would refuse is kept out of the index here. A first give-up mark is
    /// replaced by this outcome (a second one is final).
    pub fn add_descriptions(&mut self, items: &[NewDescription]) -> Result<DescribeReport> {
        self.guard()?;
        self.lock.check()?;
        if self.pragmas_dirty && self.restore_pragmas().is_ok() {
            self.pragmas_dirty = false;
        }
        if items.len() > MAX_DESCRIPTIONS_PER_COMMIT {
            return Err(Error::Invalid(format!(
                "a batch has at most {MAX_DESCRIPTIONS_PER_COMMIT} descriptions, this one {}",
                items.len()
            )));
        }
        let mut seen = std::collections::HashSet::new();
        for item in items {
            if !seen.insert(item.content) {
                return Err(Error::Invalid(
                    "a batch describes the same content twice".into(),
                ));
            }
        }
        let tx = db::begin(&self.conn)?;
        let mut next_row = self.next_row;
        let mut report = DescribeReport::default();
        {
            // Whether the content can be given a description (not an orphan, some file points at it), and the stretch it
            // already has on the description line: its id and `last_line`.
            let mut open = tx.prepare_cached(
                "SELECT NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = c.id)
                        AND EXISTS (SELECT 1 FROM files f WHERE f.content = c.id),
                        (SELECT s.id FROM stretches s WHERE s.content = c.id AND s.first_line = ?2),
                        (SELECT s.last_line FROM stretches s WHERE s.content = c.id AND s.first_line = ?2)
                 FROM contents c WHERE c.id = ?1",
            )?;
            let mut last = tx.prepare_cached(
                "SELECT COALESCE(MAX(ordinal), -1) + 1 FROM stretches WHERE content = ?1",
            )?;
            let mut add_stretch = tx.prepare_cached(
                "INSERT INTO stretches(id, content, ordinal, first_line, last_line, vec_row)
                 VALUES(?1, ?2, ?3, ?4, ?5, NULL)",
            )?;
            let mut add_words = tx.prepare_cached(
                "INSERT INTO fts(rowid, name, body, original) VALUES(?1, '', ?2, ?3)",
            )?;
            let mut add_owed =
                tx.prepare_cached("INSERT INTO owed(content, ordinal) VALUES(?1, ?2)")?;
            for item in items {
                let found: Option<(bool, Option<i64>, Option<u32>)> = open
                    .query_row(params![item.content, DESCRIPTION_FIRST_LINE], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional()?;
                let Some((true, old_id, old_last)) = found else {
                    report.skipped += 1;
                    continue;
                };
                // A first give-up is replaced (the content is being tried once more); anything else there stays.
                let first_give_up = old_last == Some(DESCRIPTION_GAVE_UP);
                if old_id.is_some() && !first_give_up {
                    report.skipped += 1;
                    continue;
                }
                if let Some(old) = old_id {
                    tx.execute("DELETE FROM fts WHERE rowid = ?1", [old])?;
                    tx.execute("DELETE FROM stretches WHERE id = ?1", [old])?;
                }
                // One item that is not words, or too long, is given up on its own: it must not fail the batch.
                let outcome = match &item.outcome {
                    DescriptionOutcome::Text(text) if !is_description_text(text) => {
                        report.refused += 1;
                        &DescriptionOutcome::GaveUp
                    }
                    other => other,
                };
                let ordinal: i64 = last.query_row([item.content], |r| r.get(0))?;
                let (last_line, text) = match outcome {
                    DescriptionOutcome::Text(text) => (DESCRIPTION_WRITTEN, Some(text.trim())),
                    DescriptionOutcome::Nothing => (DESCRIPTION_NOTHING, None),
                    DescriptionOutcome::GaveUp if first_give_up => {
                        (DESCRIPTION_GAVE_UP_FINAL, None)
                    }
                    DescriptionOutcome::GaveUp => (DESCRIPTION_GAVE_UP, None),
                };
                add_stretch.execute(params![
                    next_row,
                    item.content,
                    ordinal,
                    DESCRIPTION_FIRST_LINE,
                    last_line
                ])?;
                match text {
                    Some(text) => {
                        let (body, original) = schema::stretch_row_text(text);
                        add_words.execute(params![next_row, body, original])?;
                        add_owed.execute(params![item.content, ordinal])?;
                        report.written += 1;
                    }
                    None => {
                        add_words.execute(params![next_row, "", None::<String>])?;
                        report.marked += 1;
                    }
                }
                next_row += 1;
            }
        }
        if next_row != self.next_row {
            db::write_position(
                &tx,
                &Position {
                    generation: self.generation,
                    rows: self.rows,
                    next_row,
                },
            )?;
        }
        self.fault("before-commit")?;
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.next_row = next_row;
        self.fault("after-commit")?;
        Ok(report)
    }

    /// The encoder refused a description: it goes (its words and its debt), and a first give-up mark takes its place, so
    /// that the content and its document stretches stay in the index with their vectors. `false` when the content has no
    /// written description.
    pub fn refuse_description(&mut self, content: i64) -> Result<bool> {
        self.guard()?;
        self.lock.check()?;
        let tx = db::begin(&self.conn)?;
        let found: Option<(i64, i64, Option<i64>)> = tx
            .query_row(
                "SELECT id, ordinal, vec_row FROM stretches
                 WHERE content = ?1 AND first_line = ?2 AND last_line = ?3",
                params![content, DESCRIPTION_FIRST_LINE, DESCRIPTION_WRITTEN],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((id, ordinal, vec_row)) = found else {
            return Ok(false);
        };
        if let Some(row) = vec_row {
            tx.execute("INSERT OR IGNORE INTO dead_rows(row) VALUES(?1)", [row])?;
        }
        tx.execute(
            "UPDATE stretches SET last_line = ?2, vec_row = NULL WHERE id = ?1",
            params![id, DESCRIPTION_GAVE_UP],
        )?;
        // The keyword row stays, empty, so that the store's count of keyword rows holds.
        tx.execute("DELETE FROM fts WHERE rowid = ?1", [id])?;
        tx.execute(
            "INSERT INTO fts(rowid, name, body, original) VALUES(?1, '', '', NULL)",
            [id],
        )?;
        tx.execute(
            "DELETE FROM owed WHERE content = ?1 AND ordinal = ?2",
            params![content, ordinal],
        )?;
        self.fault("before-commit")?;
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.fault("after-commit")?;
        Ok(true)
    }

    /// Deletes up to `max` description stretches and marks (any content's): their words, their debts, and their vector
    /// rows, which become dead. Call again until it returns 0. The documents' own stretches are not touched.
    pub fn drop_descriptions(&mut self, max: usize) -> Result<usize> {
        self.guard()?;
        self.lock.check()?;
        let max = i64::try_from(max.clamp(1, MAX_PURGE)).unwrap_or(1000);
        let tx = db::begin(&self.conn)?;
        let rows: Vec<(i64, i64, i64, Option<i64>)> = {
            let mut stmt = tx.prepare_cached(
                // The line is written in the text, not given as a parameter: the planner uses the partial index
                // (`schema::ensure_description_index`) only for a condition it can see is the index's.
                "SELECT id, content, ordinal, vec_row FROM stretches WHERE first_line = 0 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![max], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, content, ordinal, vec_row) in &rows {
            if let Some(row) = vec_row {
                tx.execute("INSERT OR IGNORE INTO dead_rows(row) VALUES(?1)", [row])?;
            }
            tx.execute("DELETE FROM fts WHERE rowid = ?1", [id])?;
            tx.execute(
                "DELETE FROM owed WHERE content = ?1 AND ordinal = ?2",
                params![content, ordinal],
            )?;
            tx.execute("DELETE FROM stretches WHERE id = ?1", [id])?;
        }
        self.fault("before-commit")?;
        let committed = tx
            .commit()
            .map_err(Error::from)
            .and_then(|()| self.fault("commit-reports-error"));
        if let Err(e) = committed {
            self.resync();
            return Err(e);
        }
        self.fault("after-commit")?;
        Ok(rows.len())
    }

    /// How the contents stand for the level. Reads every stretch once: for a status line at the end of a pass, not for a
    /// loop.
    pub fn description_counts(&self) -> Result<DescriptionCounts> {
        self.guard()?;
        let by_last_line = |last: u32| -> Result<u64> {
            let n: i64 = self.conn.query_row(
                // Literal `first_line = 0`: see `drop_descriptions`.
                "SELECT COUNT(*) FROM stretches WHERE first_line = 0 AND last_line = ?1",
                params![last],
                |r| r.get(0),
            )?;
            Ok(u64::try_from(n).unwrap_or(0))
        };
        let waiting: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM contents c WHERE {WAITING_FOR_DESCRIPTION}"),
            [],
            |r| r.get(0),
        )?;
        Ok(DescriptionCounts {
            written: by_last_line(DESCRIPTION_WRITTEN)?,
            nothing: by_last_line(DESCRIPTION_NOTHING)?,
            gave_up: by_last_line(DESCRIPTION_GAVE_UP)? + by_last_line(DESCRIPTION_GAVE_UP_FINAL)?,
            waiting: u64::try_from(waiting).unwrap_or(0),
        })
    }

    /// Deletes up to `max_contents` (at most `MAX_PURGE`) contents that no file points at, with their stretches and
    /// words. Their vector rows become dead. Call again while it returns a full step.
    pub fn purge_unreferenced(&mut self, max_contents: usize) -> Result<PurgeReport> {
        self.guard()?;
        self.lock.check()?;
        let tx = db::begin(&self.conn)?;
        let report = purge_in(&tx, max_contents.clamp(1, MAX_PURGE), &Default::default())?;
        tx.commit()?;
        // A purge is a good moment to delete an old vector file a checkpoint could not cover before.
        let _ = self.sweep_retired();
        Ok(report)
    }

    /// Contents no file points at, waiting for `purge_unreferenced` (their rows are out of every search already).
    pub fn unreferenced_count(&self) -> Result<u64> {
        self.guard()?;
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM orphans", [], |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    // ----- compaction -------------------------------------------------------------------------------------------

    /// The share of the vector file's rows that no stretch uses.
    pub fn dead_share(&self) -> Result<f64> {
        self.guard()?;
        let dead: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM dead_rows", [], |r| r.get(0))?;
        Ok(if self.rows == 0 {
            0.0
        } else {
            dead as f64 / self.rows as f64
        })
    }

    /// Compacts when more than `share` of the rows are dead (and there are at least `MIN_DEAD_ROWS` of them).
    pub fn compact_if_over(&mut self, share: f64) -> Result<Option<CompactReport>> {
        let share_now = self.dead_share()?;
        let dead = (share_now * self.rows as f64).round() as u64;
        if dead >= MIN_DEAD_ROWS && share_now > share {
            return match self.compact() {
                Ok(report) => Ok(Some(report)),
                // Two old vector files still wait for readers: this one waits its turn.
                Err(Error::Busy) => Ok(None),
                Err(e) => Err(e),
            };
        }
        Ok(None)
    }

    /// Writes the live rows to a new vector file (the next generation), then in one transaction points the index at it,
    /// renumbering the rows in the order they had. Readers that have the old file mapped keep reading it: on Unix an
    /// unlinked file stays valid for as long as it is mapped, and a reader that arrives after the switch reads the
    /// generation `meta` names. On Windows the old file can't be deleted while mapped: the delete fails quietly and the
    /// next `Writer::open` removes it.
    pub fn compact(&mut self) -> Result<CompactReport> {
        self.guard()?;
        self.lock.check()?;
        // Old vector files that a checkpoint could not cover earlier may be deletable now. At most two wait at once;
        // with two waiting, a compaction waits its turn (`Error::Busy`).
        let _ = self.sweep_retired();
        if self.retired.len() >= MAX_RETIRED {
            return Err(Error::Busy);
        }
        let new_generation = self.generation + 1;
        let new_path = vecfile::path_of(&self.dir, new_generation);
        let result = self.compact_into(&new_path, new_generation);
        if let Err(_e) = &result {
            // A half-written file that nothing refers to is deleted now, not left for the next open. (A step stopped on
            // purpose by a test stands for the process dying, which can't clean up.)
            #[cfg(feature = "test-hooks")]
            let died = matches!(_e, Error::Injected(_));
            #[cfg(not(feature = "test-hooks"))]
            let died = false;
            if !died && !self.poisoned.get() {
                // Through the one function that reads which file the database names first.
                let _ = self.delete_vector_file(&new_path);
            }
        }
        result
    }

    fn compact_into(&mut self, new_path: &Path, new_generation: u64) -> Result<CompactReport> {
        let rows_before = self.rows;
        let live: i64 = self
            .conn
            .query_row("SELECT COUNT(vec_row) FROM stretches", [], |r| r.get(0))?;
        let live_rows = u64::try_from(live).map_err(|_| Error::Corrupt {
            detail: "a negative count of stretches".into(),
            set_aside: None,
        })?;
        // A new file of that name is a killed compaction's leftover: nothing refers to it.
        if new_path.exists() && !matches!(self.delete_vector_file(new_path)?, Removal::Deleted) {
            return Err(Error::io(
                format!("removing {}", new_path.display()),
                std::io::Error::other("it could not be removed"),
            ));
        }
        let new_file = vecfile::create(new_path, new_generation, &self.config.fingerprint)?;

        // Copy the live rows in the order of their numbers.
        let mut copied: u64 = 0;
        {
            let mut stmt = self.conn.prepare(
                "SELECT vec_row FROM stretches WHERE vec_row IS NOT NULL ORDER BY vec_row",
            )?;
            let mut rows = stmt.query([])?;
            let mut window = vec![0u8; COPY_WINDOW_ROWS * ROW_BYTES];
            let (mut win_start, mut win_len) = (0u64, 0u64);
            let mut out: Vec<u8> = Vec::with_capacity(COPY_WRITE_BYTES + ROW_BYTES);
            let mut out_at = vecfile::bytes_for(0);
            while let Some(r) = rows.next()? {
                let old = db::row_of(r.get::<_, i64>(0)?)? as u64;
                if old >= rows_before {
                    return Err(Error::Corrupt {
                        detail: format!("a stretch has row {old} of {rows_before}"),
                        set_aside: None,
                    });
                }
                if old < win_start || old >= win_start + win_len {
                    win_len = (COPY_WINDOW_ROWS as u64).min(rows_before - old);
                    win_start = old;
                    let n = usize::try_from(win_len).unwrap_or(COPY_WINDOW_ROWS) * ROW_BYTES;
                    vecfile::read_exact_at(&self.vec, &mut window[..n], vecfile::bytes_for(old))
                        .map_err(|e| Error::io("reading the vector file", e))?;
                }
                let at = usize::try_from(old - win_start).unwrap_or(0) * ROW_BYTES;
                out.extend_from_slice(&window[at..at + ROW_BYTES]);
                copied += 1;
                if out.len() >= COPY_WRITE_BYTES {
                    self.write_new(&new_file, &out, out_at)?;
                    out_at += out.len() as u64;
                    out.clear();
                }
            }
            if !out.is_empty() {
                self.write_new(&new_file, &out, out_at)?;
            }
        }
        if copied != live_rows {
            return Err(Error::Corrupt {
                detail: format!("{live} stretches have a row but {copied} rows were read"),
                set_aside: None,
            });
        }
        new_file
            .sync_all()
            .map_err(|e| Error::io("syncing the new vector file", e))?;
        vecfile::sync_dir(&self.dir)?;
        self.fault("compact-after-file")?;
        self.lock.check()?;

        // The switch. For this one commit SQLite flushes for real (`synchronous=FULL`, and `fullfsync` so that on a Mac
        // that means F_FULLFSYNC): the old file is deleted after it, and a power cut must not bring back a database
        // that names a file that is gone.
        self.conn.pragma_update(None, "synchronous", "FULL")?;
        self.conn.pragma_update(None, "fullfsync", true)?;
        let switched = (|| -> Result<()> {
            let tx = db::begin(&self.conn)?;
            let changed = tx.execute(
                "WITH r AS (SELECT id, row_number() OVER (ORDER BY vec_row) - 1 AS nr
                            FROM stretches WHERE vec_row IS NOT NULL)
                 UPDATE stretches SET vec_row = r.nr FROM r WHERE stretches.id = r.id",
                [],
            )?;
            if changed as u64 != live_rows {
                return Err(Error::Corrupt {
                    detail: format!("renumbered {changed} rows, expected {live}"),
                    set_aside: None,
                });
            }
            tx.execute("DELETE FROM dead_rows", [])?;
            db::write_position(
                &tx,
                &Position {
                    generation: new_generation,
                    rows: live_rows,
                    next_row: self.next_row,
                },
            )?;
            self.fault("compact-before-commit")?;
            tx.commit()
                .map_err(Error::from)
                .and_then(|()| self.fault("compact-commit-reports-error"))
        })();
        if let Err(e) = switched {
            // The pragmas are put back whatever happened, then it is read back whether the switch took effect.
            let _ = self.restore_pragmas();
            self.resync();
            return Err(e);
        }

        // The switch is committed: the state is updated first. Everything after this is best effort and can't undo it.
        let old_path = vecfile::path_of(&self.dir, self.generation);
        self.vec = new_file;
        self.generation = new_generation;
        self.rows = live_rows;
        // A test stopping here stands for the process dying right after the switch: the state is already right.
        self.fault("compact-after-commit")?;
        let mut report = CompactReport {
            rows_before,
            rows_after: live_rows,
            generation: new_generation,
            pragmas_not_restored: false,
            sweep_failed: false,
        };
        if self
            .fault("compact-restore")
            .and_then(|()| self.restore_pragmas())
            .is_err()
        {
            self.pragmas_dirty = true;
            report.pragmas_not_restored = true;
        }
        self.retired.push(old_path);
        // The old file goes when a checkpoint has copied the switch into the database file; with a reader's snapshot
        // from before the switch open, that can't finish, and the file is kept for a later compaction, purge, commit
        // or open to remove.
        if self
            .fault("compact-sweep")
            .and_then(|()| self.sweep_retired().map(|_| ()))
            .is_err()
        {
            report.sweep_failed = true;
        }
        Ok(report)
    }

    /// A write to the file a compaction is making.
    fn write_new(&self, file: &File, bytes: &[u8], at: u64) -> Result<()> {
        #[cfg(feature = "test-hooks")]
        if self.fault.disk_full.get() {
            return Err(Error::DiskFull);
        }
        vecfile::write_all_at(file, bytes, at)
            .map_err(|e| Error::io("writing the new vector file", e))
    }

    // ----- test hooks -------------------------------------------------------------------------------------------

    #[cfg(feature = "test-hooks")]
    fn fault(&self, step: &'static str) -> Result<()> {
        if self.fault.step.get() == Some(step) {
            self.fault.step.set(None);
            return Err(Error::Injected(step));
        }
        Ok(())
    }

    #[cfg(not(feature = "test-hooks"))]
    #[inline(always)]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn fault(&self, _step: &'static str) -> Result<()> {
        Ok(())
    }

    /// Makes the next time a step is reached fail, as if the process had died there: "after-vector-write",
    /// "after-vector-sync", "before-commit", "after-commit", "compact-after-file", "compact-before-commit",
    /// "compact-after-commit".
    #[cfg(feature = "test-hooks")]
    pub fn fail_at(&self, step: &'static str) {
        self.fault.step.set(Some(step));
    }

    /// The next time the writer looks in the database to find out where it stands, it fails to.
    #[cfg(feature = "test-hooks")]
    pub fn poison_next_resync(&self) {
        self.fault.poison.set(true);
    }

    /// While set, writes to the vector file fail as a full disk does.
    #[cfg(feature = "test-hooks")]
    pub fn set_disk_full(&self, full: bool) {
        self.fault.disk_full.set(full);
    }

    /// The connection, so a test can set `max_page_count` or look at the tables.
    #[cfg(feature = "test-hooks")]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

/// A content the level has still to look at: some file of kind `doc` or `pdf` points at it, and it has no stretch with the
/// description line (a description or a mark). `c` is the alias of `contents`.
const WAITING_FOR_DESCRIPTION: &str = "NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = c.id)
         AND EXISTS (SELECT 1 FROM files f WHERE f.content = c.id AND f.kind IN ('doc', 'pdf'))
         AND NOT EXISTS (SELECT 1 FROM stretches s WHERE s.content = c.id AND s.first_line = 0)";

/// A content the level gave up on once (a [`DESCRIPTION_GAVE_UP`] mark) and may try again at the next start.
const RETRYING_DESCRIPTION: &str = "NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = c.id)
         AND EXISTS (SELECT 1 FROM files f WHERE f.content = c.id AND f.kind IN ('doc', 'pdf'))
         AND EXISTS (SELECT 1 FROM stretches s WHERE s.content = c.id AND s.first_line = 0 AND s.last_line = 2)";

/// Whether a text is one a description may be: words, not empty, at most [`MAX_DESCRIPTION_CHARS`] characters, and no
/// control character but a tab or a line break (a NUL would end a C string somewhere).
fn is_description_text(text: &str) -> bool {
    !text.trim().is_empty()
        && engine::text::has_words(text)
        && text.chars().count() <= MAX_DESCRIPTION_CHARS
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn known(conn: &Connection, key: &ContentKey) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM contents WHERE hash = ?1 AND variant = ?2")?
        .query_row(params![&key.hash[..], key.variant], |r| r.get(0))
        .optional()?)
}

fn delete_file(tx: &Connection, id: i64, name_row: i64) -> Result<()> {
    let content: Option<i64> =
        tx.query_row("SELECT content FROM files WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    tx.execute("DELETE FROM fts WHERE rowid = ?1", [name_row])?;
    tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
    note_unlinked(tx, content)
}

/// A file let go of `content`: if it was the last one, the content is nobody's, and is out of every search from now.
/// What a content owes: the stretches that have no vector and are meant to have one, with their text as written. `None`
/// when it owes nothing, or nobody points at it.
fn load_owed(conn: &Connection, content: i64) -> Result<Option<Owed>> {
    let head: Option<(Option<String>, String)> = conn
        .prepare_cached(
            "SELECT c.title, c.variant FROM contents c
             WHERE c.id = ?1 AND NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = c.id)",
        )?
        .query_row([content], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((title, variant)) = head else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.ordinal, coalesce(f.original, f.body), s.first_line = 0
         FROM owed o JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal
                     JOIN fts f ON f.rowid = s.id
         WHERE o.content = ?1 AND s.vec_row IS NULL ORDER BY s.ordinal",
    )?;
    let stretches: Vec<OwedStretch> = stmt
        .query_map([content], |r| {
            Ok(OwedStretch {
                id: r.get(0)?,
                ordinal: r.get(1)?,
                text: r.get(2)?,
                description: r.get(3)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    if stretches.is_empty() {
        return Ok(None);
    }
    Ok(Some(Owed {
        content,
        title,
        variant,
        stretches,
    }))
}

/// The ids of the stretches `load_owed` would give for `content`, and only those (no text is read). `None` when it owes
/// nothing, or nobody points at it. `load_owed` also joins `fts` for the text; every stretch has its row there (both are
/// written together and deleted together), so the join never leaves one out and is not repeated here.
fn owed_ids(conn: &Connection, content: i64) -> Result<Option<std::collections::BTreeSet<i64>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.id
         FROM contents c JOIN owed o ON o.content = c.id
                         JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal
         WHERE c.id = ?1 AND s.vec_row IS NULL
           AND NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = c.id)",
    )?;
    let ids: std::collections::BTreeSet<i64> = stmt
        .query_map([content], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(if ids.is_empty() { None } else { Some(ids) })
}

fn note_unlinked(tx: &Connection, content: Option<i64>) -> Result<()> {
    if let Some(content) = content {
        tx.execute(
            "INSERT OR IGNORE INTO orphans(content)
             SELECT id FROM contents c WHERE c.id = ?1 AND NOT EXISTS (SELECT 1 FROM files f WHERE f.content = c.id)",
            [content],
        )?;
    }
    Ok(())
}

fn roots_filter(roots: Option<&[String]>) -> (String, Vec<String>) {
    match roots {
        None => (String::new(), Vec::new()),
        // No folder connected: nothing is waiting.
        Some([]) => (" AND 0".to_owned(), Vec::new()),
        Some(r) => (
            format!(" AND root IN ({})", vec!["?"; r.len()].join(",")),
            r.to_vec(),
        ),
    }
}

/// A vector the encoder made: 768 finite numbers, not all zero (a zero vector matches nothing, silently).
fn check_vector(v: &[f32]) -> Result<()> {
    if v.len() != DIM {
        return Err(Error::Invalid(format!(
            "a vector has {DIM} numbers, this one {}",
            v.len()
        )));
    }
    // What is stored is float16: a number too big for it (past 65,504) becomes infinity there, and a row with one scores
    // as infinity or NaN against every query. So the numbers are checked as they will be stored.
    let mut any = false;
    for &x in v {
        let stored = half::f16::from_f32(x);
        if !x.is_finite() || !stored.is_finite() {
            return Err(Error::Invalid(
                "a vector has a number that isn't finite as float16 (past 65,504, or NaN)".into(),
            ));
        }
        any |= stored.to_f32() != 0.0;
    }
    if !any {
        return Err(Error::Invalid("a vector of zeros".into()));
    }
    Ok(())
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Opens an existing database and checks it against what this program wants. Corrupt, in any way a check can see, comes
/// back as `Error::Corrupt` for the caller to set aside.
fn open_existing(dir: &Path, db_path: &Path, config: &Config, lock: &Lock) -> Result<Existing> {
    let conn = db::open(db_path, true)?;
    let mut version = db::user_version(&conn)?;
    if version == 0 {
        return Ok(Existing::Empty);
    }
    if version > schema::SCHEMA_VERSION {
        return Err(Error::NewerVersion {
            found: version,
            known: schema::SCHEMA_VERSION,
        });
    }
    let corrupt = |detail: String| Error::Corrupt {
        detail,
        set_aside: None,
    };
    // Another model's index is set aside as it is, not migrated first.
    let found = db::meta(&conn, "fingerprint")?
        .ok_or_else(|| corrupt("the index has no fingerprint".into()))?;
    if found != config.fingerprint {
        return Ok(Existing::OtherFingerprint);
    }
    if version == 1 {
        let tx = db::begin(&conn)?;
        schema::migrate_1_to_2(&tx)?;
        tx.commit()?;
        version = 2;
    }
    debug_assert_eq!(version, schema::SCHEMA_VERSION);
    // An index written before vectors could come later owes nothing: it gets an empty table of what is owed.
    schema::ensure_owed(&conn)?;
    schema::ensure_description_index(&conn)?;
    // Debts an older engine left behind (it purged their content without knowing them) are not debts.
    schema::drop_stale_owed(&conn)?;
    let position = db::read_position(&conn)?;
    let (generation, rows) = (position.generation, position.rows);
    let path = vecfile::path_of(dir, generation);
    let vec = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                corrupt(format!("{} is missing", path.display()))
            } else {
                Error::io(format!("opening {}", path.display()), e)
            }
        })?;
    let header = vecfile::read_header(&vec, &path)?
        .ok_or_else(|| corrupt(format!("{} has no valid header", path.display())))?;
    if header.generation != generation || header.fingerprint != config.fingerprint {
        return Err(corrupt(format!(
            "{} is generation {} for \"{}\"; the index says generation {generation} for \"{}\"",
            path.display(),
            header.generation,
            header.fingerprint,
            config.fingerprint
        )));
    }
    let size = vec
        .metadata()
        .map_err(|e| Error::io(format!("reading {}", path.display()), e))?
        .len();
    let wanted = vecfile::bytes_for(rows);
    if size < wanted {
        return Err(corrupt(format!(
            "{} has {size} bytes, the index counts {rows} rows ({wanted} bytes)",
            path.display()
        )));
    }
    // The count must agree with the tables before anything is cut on its word: every row is a stretch's or dead, and none
    // is past the end.
    let count = |sql: &str| -> Result<u64> {
        let n: i64 = conn.query_row(sql, [], |r| r.get(0))?;
        u64::try_from(n).map_err(|_| corrupt(format!("a negative count from {sql}")))
    };
    let used = count("SELECT COUNT(vec_row) FROM stretches")?;
    let dead = count("SELECT COUNT(*) FROM dead_rows")?;
    if used.checked_add(dead) != Some(rows) {
        return Err(corrupt(format!(
            "{rows} rows, of which {used} belong to stretches and {dead} are dead"
        )));
    }
    for sql in [
        "SELECT MAX(vec_row) FROM stretches",
        "SELECT MAX(row) FROM dead_rows",
    ] {
        let top: Option<i64> = conn.query_row(sql, [], |r| r.get(0))?;
        if let Some(top) = top
            && u64::try_from(top).map_or(true, |t| t >= rows)
        {
            return Err(corrupt(format!("a row numbered {top} among {rows}")));
        }
    }
    // Rows past the committed ones: what a killed commit wrote, or what several unsynced commits lost in a power cut
    // while the vector file (synced for real) kept their rows. Whatever its length, it is cut: the checksum of the
    // position is right, every committed row belongs to a stretch or is dead, and the header matches, so nothing
    // committed lies in it. No reader maps past the committed length (see `scan`), so truncating can't pull a map's
    // pages away.
    let tail_cut = size - wanted;
    if tail_cut > 0 {
        lock.check()?;
        vec.set_len(wanted)
            .and_then(|()| vec.sync_all())
            .map_err(|e| Error::io(format!("cutting {}", path.display()), e))?;
    }
    Ok(Existing::Ready(Box::new(Ready {
        conn,
        position,
        vec,
        tail_cut,
    })))
}

/// Moves the whole index (database, its log files, every vector file) into a folder of its own inside `dir` and says
/// where. The folder is `set-aside-<n>-<why>`, `n` one above the highest of ours there is (the clock is not used, so one
/// that was set back can't make a new folder look old); the first is numbered with the time. The oldest of the same
/// kind past [`MAX_SET_ASIDE`] are deleted (`drop_old_set_asides`).
fn set_aside(dir: &Path, why: &str, lock: &Lock) -> Result<PathBuf> {
    lock.check()?;
    let first = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1);
    // Every `set-aside-<n>-…` name counts for the number, whatever is in the folder: an empty one is what a move that
    // stopped halfway left (ours: it is removed), anything else is not ours and only keeps its number to itself.
    let mut next = highest_set_aside_number(dir).map_or(first, |n| n.saturating_add(1));
    let mut tries = 0;
    let target = loop {
        let target = dir.join(format!("set-aside-{next}-{why}"));
        match std::fs::create_dir(&target) {
            Ok(()) => break target,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < MAX_NUMBER_TRIES => {
                tries += 1;
                next = next.saturating_add(1);
            }
            Err(e) => return Err(Error::io(format!("making {}", target.display()), e)),
        }
    };
    let entries =
        std::fs::read_dir(dir).map_err(|e| Error::io(format!("reading {}", dir.display()), e))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = name == DB_FILE
            || name == format!("{DB_FILE}-wal")
            || name == format!("{DB_FILE}-shm")
            || vecfile::generation_of_name(&name).is_some();
        if ours {
            std::fs::rename(entry.path(), target.join(&*name))
                .map_err(|e| Error::io(format!("moving {name} aside"), e))?;
        }
    }
    vecfile::sync_dir(dir)?;
    Ok(target)
}

/// How many other numbers `set_aside` tries when the one it chose is taken.
const MAX_NUMBER_TRIES: usize = 8;

/// The highest `<n>` of any `set-aside-<n>-…` folder in `dir`; empty ones (left by a move that stopped after making its
/// folder) are removed on the way, as a folder with nothing in it is nobody's copy.
fn highest_set_aside_number(dir: &Path) -> Option<u64> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut highest = None;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) = name
            .strip_prefix("set-aside-")
            .and_then(|rest| rest.split_once('-'))
            .and_then(|(n, _)| n.parse::<u64>().ok())
        else {
            continue;
        };
        // `remove_dir` only removes a folder with nothing in it.
        if std::fs::remove_dir(entry.path()).is_ok() {
            continue;
        }
        highest = highest.max(Some(number));
    }
    highest
}

/// Deletes the oldest set-aside folders in `dir` past [`MAX_SET_ASIDE`] of each kind (those made for another model, and the
/// rest: damaged ones), oldest first by their numbers, and says which. Only folders that hold what a set-aside holds (the
/// database or a vector file) are ours; a folder that only has such a name is left alone. One that can't be deleted stays
/// and is tried again at the next open; the index itself is already where it should be, so this is no error.
fn drop_old_set_asides(dir: &Path) -> Vec<PathBuf> {
    let all = set_aside_folders(dir);
    let mut removed = Vec::new();
    for for_model in [true, false] {
        let mut kind: Vec<&AsideFolder> = all
            .iter()
            .filter(|folder| folder.for_model == for_model)
            .collect();
        kind.sort_by_key(|folder| folder.number);
        let excess = kind.len().saturating_sub(MAX_SET_ASIDE);
        for folder in kind.into_iter().take(excess) {
            if std::fs::remove_dir_all(&folder.path).is_ok() {
                removed.push(folder.path.clone());
            }
        }
    }
    removed
}

/// A folder that is one of our set-asides.
struct AsideFolder {
    path: PathBuf,
    /// The number in its name.
    number: u64,
    /// Made for another model (as against damaged).
    for_model: bool,
}

/// The `set-aside-<n>-<why>` folders in `dir` that hold an index: a database or a vector file.
fn set_aside_folders(dir: &Path) -> Vec<AsideFolder> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix("set-aside-")?;
            let (number, why) = rest.split_once('-')?;
            let number = number.parse::<u64>().ok()?;
            let holds_an_index = std::fs::read_dir(entry.path()).ok()?.flatten().any(|file| {
                let file = file.file_name().to_string_lossy().into_owned();
                file == DB_FILE || vecfile::generation_of_name(&file).is_some()
            });
            holds_an_index.then(|| AsideFolder {
                path: entry.path(),
                number,
                for_model: why.starts_with("other-model"),
            })
        })
        .collect()
}

/// Whether any vector file in `dir` holds rows (as opposed to only its header, which is what a first start killed
/// before its database was made leaves behind).
fn vector_files_hold_data(dir: &Path) -> Result<bool> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| Error::io(format!("reading {}", dir.display()), e))?;
    for entry in entries.flatten() {
        if vecfile::generation_of_name(&entry.file_name().to_string_lossy()).is_some()
            && entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX) > vecfile::HEADER_BYTES as u64
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Deletes the vector files in `dir`, except the one of generation `keep`. Returns how many went.
fn remove_vector_files(dir: &Path, keep: Option<u64>) -> Result<usize> {
    let mut removed = 0;
    let entries =
        std::fs::read_dir(dir).map_err(|e| Error::io(format!("reading {}", dir.display()), e))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(generation) = vecfile::generation_of_name(&name.to_string_lossy()) else {
            continue;
        };
        if Some(generation) == keep {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Deletes up to `max` of the contents no file points at: their stretches, words and (as dead rows) vectors.
fn purge_in(
    tx: &Connection,
    max: usize,
    skip: &std::collections::HashSet<i64>,
) -> Result<PurgeReport> {
    let ids: Vec<i64> = {
        let mut stmt =
            tx.prepare_cached("SELECT content FROM orphans ORDER BY content LIMIT ?1")?;
        let take = i64::try_from(max.saturating_add(skip.len())).unwrap_or(i64::MAX);
        let all: Vec<i64> = stmt
            .query_map([take], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        all.into_iter()
            .filter(|id| !skip.contains(id))
            .take(max)
            .collect()
    };
    let mut report = PurgeReport::default();
    for &id in &ids {
        // A file may have been pointed at it since it was listed.
        let wanted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE content = ?1)",
            [id],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM orphans WHERE content = ?1", [id])?;
        if wanted {
            continue;
        }
        delete_content_rows(tx, id, &mut report)?;
    }
    Ok(report)
}

/// Deletes one content that no file points at: its words, stretches and debts, with its vector rows left dead.
fn delete_content_rows(tx: &Connection, id: i64, report: &mut PurgeReport) -> Result<()> {
    report.rows_freed += tx.execute(
        "INSERT INTO dead_rows(row) SELECT vec_row FROM stretches WHERE content = ?1 AND vec_row IS NOT NULL",
        [id],
    )?;
    tx.execute(
        "DELETE FROM fts WHERE rowid IN (SELECT id FROM stretches WHERE content = ?1)",
        [id],
    )?;
    report.stretches += tx.execute("DELETE FROM stretches WHERE content = ?1", [id])?;
    tx.execute("DELETE FROM owed WHERE content = ?1", [id])?;
    tx.execute("DELETE FROM contents WHERE id = ?1", [id])?;
    report.contents += 1;
    Ok(())
}
