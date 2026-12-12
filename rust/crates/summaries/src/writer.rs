//! The one writer: opening (and setting a damaged file aside), `put`, `failed`, vectors and collection.
//!
//! Every change is one SQLite transaction (`BEGIN IMMEDIATE`, WAL, `synchronous = NORMAL`): a kill at any moment leaves
//! the file as it was before or after it, never half, and what a power cut can lose is the last commits, which are made
//! again by the model.

use crate::error::{Error, Result};
use crate::limits::*;
use crate::lock::Lock;
use crate::reader::{EMPTY, Reader, check_config, open_connection, user_version};
use crate::schema::{self, SCHEMA_VERSION};
use crate::types::{
    CollectReport, Config, ContentKey, Finish, NewSummary, OpenReport, Put, Waiting,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::borrow::Borrow;
use std::path::{Path, PathBuf};

const KEEP_FILE: &str = "summaries.keep";

/// The only writer of `summaries.sqlite`; everything a [`Reader`] does, it does too (it dereferences to one).
pub struct Writer {
    reader: Reader,
    lock: Lock,
    dir: PathBuf,
    /// A collection that is being made step by step ([`Writer::collect_begin`]).
    collecting: Option<Collecting>,
}

struct Collecting {
    max_keys: usize,
    listed: usize,
    report: CollectReport,
    phase: Phase,
    /// The id the walk of the current table went up to.
    after: i64,
    free: i64,
    rounds: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Summaries,
    Contents,
    Pages,
}

/// What one [`Writer::collect_step`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectStep {
    /// There is more; call again (after looking at stop, and asking the governor).
    More,
    /// Done: the list is gone, free pages were given back.
    Done(CollectReport),
}

impl std::ops::Deref for Writer {
    type Target = Reader;
    fn deref(&self) -> &Reader {
        &self.reader
    }
}

enum Existing {
    Whole(Connection),
    /// Never got its tables: made and killed in the same moment.
    Empty(Connection),
}

fn begin(conn: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

/// The first `MAX_TEXT_CHARS` characters, never half of one.
fn capped(text: &str) -> &str {
    match text.char_indices().nth(MAX_TEXT_CHARS) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

impl Writer {
    /// Opens `summaries.sqlite` in `dir` for writing, making it if it isn't there, and becomes its only writer
    /// ([`Error::WriterBusy`] if another process is). A file that is damaged (checked in full with `quick_check` when the
    /// last stop was not a clean one), does not give pages back or is of an older schema is moved into a folder of its
    /// own and a new one is made at once; the report says so. A file of a newer schema is left as it is
    /// ([`Error::NewerVersion`]).
    pub fn open(dir: &Path, config: Config) -> Result<(Writer, OpenReport)> {
        Self::open_with(dir, config, false)
    }

    /// [`Writer::open`] for a file the caller knows is damaged (it failed while it was in use, which a check at open may
    /// not see): the file is moved aside, under the lock, and a new one is made.
    pub fn open_replacing(dir: &Path, config: Config) -> Result<(Writer, OpenReport)> {
        Self::open_with(dir, config, true)
    }

    fn open_with(dir: &Path, config: Config, replace: bool) -> Result<(Writer, OpenReport)> {
        check_config(&config)?;
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::io(format!("making {}", dir.display()), e))?;
        let lock = Lock::take(dir)?;
        let path = dir.join(crate::DB_FILE);
        let mut report = OpenReport::default();
        let unclean = std::fs::metadata(dir.join(format!("{}-wal", crate::DB_FILE)))
            .is_ok_and(|m| m.len() > 0);
        let mut conn = None;
        if replace && path.exists() {
            report.set_aside = Some(set_aside(dir, "damaged", &lock, &mut report)?);
        }
        for attempt in 0..2 {
            match open_or_make(&path, unclean) {
                Ok((c, created)) => {
                    report.created = created;
                    conn = Some(c);
                    break;
                }
                Err(Error::Corrupt(_)) if attempt == 0 => {
                    report.set_aside = Some(set_aside(dir, "damaged", &lock, &mut report)?);
                }
                Err(Error::OlderVersion { .. }) if attempt == 0 => {
                    report.set_aside = Some(set_aside(dir, "older", &lock, &mut report)?);
                }
                Err(other) => return Err(other),
            }
        }
        let conn = conn.ok_or_else(|| Error::Invalid("the file could not be made".into()))?;
        Ok((
            Writer {
                reader: Reader { conn, config },
                lock,
                dir: dir.to_owned(),
                collecting: None,
            },
            report,
        ))
    }

    /// Stores summaries of `key`'s methods, all in one commit, and with [`Finish::Done`] marks the content done in the
    /// same one. A method that already has a summary keeps the first. At most [`MAX_BATCH_SUMMARIES`]; each text is cut
    /// at [`MAX_TEXT_CHARS`] characters; a method's lines must be from 1 and in order, and an ordinal twice in one call
    /// is refused: over any of these nothing is written.
    pub fn put(&mut self, key: &ContentKey, items: &[NewSummary], finish: Finish) -> Result<()> {
        if items.len() > MAX_BATCH_SUMMARIES {
            return Err(Error::Invalid(format!(
                "{} summaries in one batch; at most {MAX_BATCH_SUMMARIES}",
                items.len()
            )));
        }
        let mut seen = std::collections::HashSet::new();
        for item in items {
            if item.first_line == 0 || item.last_line < item.first_line {
                return Err(Error::Invalid(format!(
                    "lines {}-{} are not a stretch of lines",
                    item.first_line, item.last_line
                )));
            }
            if !seen.insert(item.ordinal) {
                return Err(Error::Invalid(format!(
                    "method {} twice in one batch",
                    item.ordinal
                )));
            }
        }
        self.lock.check()?;
        let c = &self.reader.config;
        let (version, prompt) = (self.reader.version(), self.reader.prompt());
        let tx = begin(&self.reader.conn)?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR IGNORE INTO summaries(hash, variant, version, model, prompt, ordinal, first_line, last_line, text, title)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for item in items {
                insert.execute(params![
                    &key.hash[..],
                    key.variant,
                    version,
                    c.model,
                    prompt,
                    i64::from(item.ordinal),
                    i64::from(item.first_line),
                    i64::from(item.last_line),
                    capped(&item.text),
                    capped(&item.title)
                ])?;
            }
        }
        if let Finish::Done { methods, short } = finish {
            tx.prepare_cached(
                "INSERT INTO contents(hash, variant, version, model, prompt, tries, state, methods, short)
                 VALUES(?1, ?2, ?3, ?4, ?5, 0, 1, ?6, ?7)
                 ON CONFLICT(hash, variant, version, model, prompt)
                 DO UPDATE SET state = 1, methods = ?6, short = ?7",
            )?
            .execute(params![
                &key.hash[..],
                key.variant,
                version,
                c.model,
                prompt,
                i64::from(methods),
                i64::from(short)
            ])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Counts a try that failed for `key`: [`Put::Retry`] or, at [`MAX_TRIES`], [`Put::GaveUp`]. A content that is done
    /// is left as it is.
    pub fn failed(&mut self, key: &ContentKey) -> Result<Put> {
        self.lock.check()?;
        let c = &self.reader.config;
        let (version, prompt) = (self.reader.version(), self.reader.prompt());
        let tx = begin(&self.reader.conn)?;
        let args = params![&key.hash[..], key.variant, version, c.model, prompt];
        tx.prepare_cached(
            "INSERT INTO contents(hash, variant, version, model, prompt, tries, state, methods, short)
             VALUES(?1, ?2, ?3, ?4, ?5, 0, 0, 0, 0)
             ON CONFLICT(hash, variant, version, model, prompt) DO NOTHING",
        )?
        .execute(args)?;
        tx.prepare_cached(
            "UPDATE contents SET tries = tries + 1
             WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5 AND state = 0",
        )?
        .execute(args)?;
        let (tries, state): (i64, i64) = tx
            .prepare_cached(
                "SELECT tries, state FROM contents
                 WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5",
            )?
            .query_row(args, |r| Ok((r.get(0)?, r.get(1)?)))?;
        let tries = u32::try_from(tries).unwrap_or(MAX_TRIES);
        let put = if state == 2 || (state == 0 && tries >= MAX_TRIES) {
            tx.prepare_cached(
                "UPDATE contents SET state = 2
                 WHERE hash = ?1 AND variant = ?2 AND version = ?3 AND model = ?4 AND prompt = ?5 AND state = 0",
            )?
            .execute(args)?;
            Put::GaveUp
        } else {
            Put::Retry { tries }
        };
        tx.commit()?;
        Ok(put)
    }

    /// The summaries still without a vector, oldest first, at most `limit` (and [`MAX_UNEMBEDDED`]).
    pub fn unembedded(&self, limit: usize) -> Result<Vec<Waiting>> {
        self.unembedded_after(0, limit)
    }

    /// [`Writer::unembedded`] for the rows after row `after` (by id): a caller that cannot embed some rows goes past them
    /// instead of asking for the same ones again.
    pub fn unembedded_after(&self, after: i64, limit: usize) -> Result<Vec<Waiting>> {
        let limit = limit.min(MAX_UNEMBEDDED) as i64;
        let c = &self.reader.config;
        let mut stmt = self.reader.conn.prepare_cached(
            "SELECT id, text, title FROM summaries
             WHERE vector IS NULL AND version = ?1 AND model = ?2 AND prompt = ?3 AND id > ?5
             ORDER BY id LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                self.reader.version(),
                c.model,
                self.reader.prompt(),
                limit,
                after
            ],
            |r| {
                Ok(Waiting {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    title: r.get(2)?,
                })
            },
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Gives summaries their vectors (float16, little-endian, exactly `dim` numbers), all in one commit. A vector of
    /// another size, or more than [`MAX_BATCH_VECTORS`], is refused and nothing is written.
    pub fn set_vectors(&mut self, items: &[(i64, &[u8])]) -> Result<()> {
        if items.len() > MAX_BATCH_VECTORS {
            return Err(Error::Invalid(format!(
                "{} vectors in one batch; at most {MAX_BATCH_VECTORS}",
                items.len()
            )));
        }
        let want = self.reader.config.dim * 2;
        if let Some((_, bad)) = items.iter().find(|(_, v)| v.len() != want) {
            return Err(Error::Invalid(format!(
                "a vector of {} bytes where {want} are stored",
                bad.len()
            )));
        }
        self.lock.check()?;
        let tx = begin(&self.reader.conn)?;
        {
            let mut set = tx.prepare_cached("UPDATE summaries SET vector = ?2 WHERE id = ?1")?;
            for (id, vector) in items {
                set.execute(params![id, vector])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Starts a collection that is made in steps, so that a caller can look at a stop (and ask a governor) between them:
    /// [`Writer::collect_begin`], then [`Writer::collect_keep`] for every content still referenced, then
    /// [`Writer::collect_step`] until it says [`CollectStep::Done`]. A collection takes out the summaries and marks of
    /// contents not in the list, and of every other model, prompt and (older) outline version; rows of a newer outline
    /// version are left alone. Nothing is deleted before the first step, and a list over [`MAX_KEEP_KEYS`] ends the
    /// collection with nothing deleted. One collection at a time: beginning one drops the one before.
    pub fn collect_begin(&mut self) -> Result<()> {
        self.begin_collecting(MAX_KEEP_KEYS)
    }

    /// [`Writer::collect_begin`] with a list that may hold fewer keys than [`MAX_KEEP_KEYS`].
    pub fn collect_begin_with_limit(&mut self, max_keys: usize) -> Result<()> {
        self.begin_collecting(max_keys.min(MAX_KEEP_KEYS))
    }

    /// The whole collection in one call, for a caller that doesn't need to rest between steps.
    pub fn collect<K: Borrow<ContentKey>>(
        &mut self,
        keep: impl IntoIterator<Item = K>,
    ) -> Result<CollectReport> {
        self.begin_collecting(MAX_KEEP_KEYS)?;
        let result = (|| {
            self.collect_keep(keep)?;
            loop {
                if let CollectStep::Done(report) = self.collect_step()? {
                    return Ok(report);
                }
            }
        })();
        if result.is_err() {
            self.collect_abandon();
        }
        result
    }

    fn begin_collecting(&mut self, max_keys: usize) -> Result<()> {
        self.collect_abandon();
        self.lock.check()?;
        let conn = &self.reader.conn;
        // The list goes in a file of its own, not into SQLite's temporary storage (the system's temporary folder, and
        // memory). No journal: if it is lost, the collection starts again.
        let keep_path = self.dir.join(KEEP_FILE);
        let _ = std::fs::remove_file(&keep_path);
        let attach = keep_path
            .to_str()
            .ok_or_else(|| Error::Invalid("the folder's name is not text".into()))?;
        conn.execute("ATTACH DATABASE ?1 AS keep_db", [attach])?;
        self.collecting = Some(Collecting {
            max_keys,
            listed: 0,
            report: CollectReport::default(),
            phase: Phase::Contents,
            after: 0,
            free: -1,
            rounds: 0,
        });
        let made = conn.execute_batch(
            "PRAGMA keep_db.journal_mode = OFF; PRAGMA keep_db.synchronous = OFF;
             CREATE TABLE keep_db.keep(hash BLOB NOT NULL, variant TEXT NOT NULL, PRIMARY KEY(hash, variant)) WITHOUT ROWID;",
        );
        if let Err(e) = made {
            self.collect_abandon();
            return Err(e.into());
        }
        Ok(())
    }

    /// Adds contents still referenced to the list of the collection begun, in commits of [`KEEP_BATCH`] keys. Over the
    /// limit the collection is ended and nothing is deleted.
    pub fn collect_keep<K: Borrow<ContentKey>>(
        &mut self,
        keys: impl IntoIterator<Item = K>,
    ) -> Result<()> {
        let Some(collecting) = self.collecting.as_ref() else {
            return Err(Error::Invalid("no collection was begun".into()));
        };
        if collecting.phase != Phase::Contents || collecting.after != 0 {
            return Err(Error::Invalid(
                "keys are added before the first step".into(),
            ));
        }
        let mut keys = keys.into_iter();
        loop {
            self.lock.check()?;
            let conn = &self.reader.conn;
            let tx = begin(conn)?;
            let mut added = 0usize;
            let mut fresh = 0u64;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT OR IGNORE INTO keep_db.keep(hash, variant) VALUES(?1, ?2)",
                )?;
                for key in keys.by_ref().take(KEEP_BATCH) {
                    let key = key.borrow();
                    fresh += insert.execute(params![&key.hash[..], key.variant])? as u64;
                    added += 1;
                }
            }
            tx.commit()?;
            let max_keys = {
                let Some(collecting) = self.collecting.as_mut() else {
                    return Err(Error::Invalid("no collection was begun".into()));
                };
                collecting.report.kept_listed += fresh;
                collecting.listed += added;
                collecting.max_keys
            };
            if self
                .collecting
                .as_ref()
                .is_some_and(|c| c.listed > max_keys)
            {
                self.collect_abandon();
                return Err(Error::Invalid(format!(
                    "more than {max_keys} contents to keep in one call; nothing was deleted"
                )));
            }
            if added < KEEP_BATCH {
                return Ok(());
            }
        }
    }

    /// Contents listed so far (distinct) in the collection being made.
    pub fn collect_listed(&self) -> Option<u64> {
        self.collecting.as_ref().map(|c| c.report.kept_listed)
    }

    /// One bounded piece of the collection: at most [`COLLECT_CHUNK`] summaries (one commit), or as many marks, or one
    /// round of giving 2,000 free pages back, or the end.
    pub fn collect_step(&mut self) -> Result<CollectStep> {
        self.lock.check()?;
        let (version, model, prompt) = (
            self.reader.version(),
            self.reader.config.model.clone(),
            self.reader.prompt(),
        );
        let conn = &self.reader.conn;
        let Some(c) = self.collecting.as_mut() else {
            return Err(Error::Invalid("no collection was begun".into()));
        };
        // A row is wanted when it is this configuration's and its content is listed, or when it is of a newer outline
        // version (another binary's). Everything else goes.
        let unwanted = |table: &str| {
            format!(
                "SELECT t.id FROM {table} t
                 WHERE t.id > ?5
                   AND t.version <= ?1
                   AND (t.version < ?1 OR t.model <> ?2 OR t.prompt <> ?3
                        OR NOT EXISTS (SELECT 1 FROM keep_db.keep k WHERE k.hash = t.hash AND k.variant = t.variant))
                 ORDER BY t.id LIMIT ?4"
            )
        };
        match c.phase {
            Phase::Summaries | Phase::Contents => {
                let summaries = c.phase == Phase::Summaries;
                let table = if summaries { "summaries" } else { "contents" };
                let tx = begin(conn)?;
                let ids: Vec<i64> = tx
                    .prepare_cached(&unwanted(table))?
                    .query_map(
                        params![version, model, prompt, COLLECT_CHUNK as i64, c.after],
                        |r| r.get(0),
                    )?
                    .collect::<std::result::Result<_, _>>()?;
                let Some(&last) = ids.last() else {
                    drop(tx);
                    // Contents go before their summaries: a stop between the two leaves summaries without a content row
                    // (made again as needed), never a content marked done with nothing under it.
                    c.phase = if summaries {
                        Phase::Pages
                    } else {
                        Phase::Summaries
                    };
                    c.after = 0;
                    return Ok(CollectStep::More);
                };
                {
                    let mut delete =
                        tx.prepare_cached(&format!("DELETE FROM {table} WHERE id = ?1"))?;
                    for id in &ids {
                        delete.execute([id])?;
                    }
                }
                tx.commit()?;
                if summaries {
                    c.report.summaries += ids.len() as u64;
                } else {
                    c.report.contents += ids.len() as u64;
                }
                c.after = last;
                Ok(CollectStep::More)
            }
            Phase::Pages => {
                if vacuum_round(conn, &mut c.free, &mut c.rounds)? {
                    return Ok(CollectStep::More);
                }
                // A reader holding the log makes this a partial checkpoint, not an error.
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
                let report = c.report;
                let detached = conn.execute_batch("DETACH DATABASE keep_db");
                self.collecting = None;
                let _ = std::fs::remove_file(self.dir.join(KEEP_FILE));
                detached?;
                Ok(CollectStep::Done(report))
            }
        }
    }

    /// Ends the collection being made, if any, without finishing it, and deletes its list. Safe to call at any time.
    pub fn collect_abandon(&mut self) {
        if self.collecting.take().is_some() {
            let _ = self.reader.conn.execute_batch("DETACH DATABASE keep_db");
        }
        let _ = std::fs::remove_file(self.dir.join(KEEP_FILE));
    }
}

/// One round of handing free pages back to the system, 2,000 pages (8 MB). `true` when there may be more to give: it
/// stops when a round frees nothing and after [`MAX_VACUUM_ROUNDS`] rounds.
fn vacuum_round(conn: &Connection, free: &mut i64, rounds: &mut usize) -> Result<bool> {
    let now: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    let progressed = *free < 0 || now < *free;
    if now > 0 && progressed && *rounds < MAX_VACUUM_ROUNDS {
        *free = now;
        *rounds += 1;
        conn.execute_batch("PRAGMA incremental_vacuum(2000)")?;
        return Ok(true);
    }
    Ok(false)
}

/// A file at the current schema, or a new one. `Corrupt` for anything that is not usable as it is.
fn open_or_make(path: &Path, unclean: bool) -> Result<(Connection, bool)> {
    if path.exists() {
        match open_existing(path, unclean)? {
            Existing::Whole(conn) => return Ok((conn, false)),
            Existing::Empty(conn) => {
                conn.pragma_update(None, "auto_vacuum", 2)?;
                schema::create(&conn)?;
                check_incremental(&conn)?;
                return Ok((conn, true));
            }
        }
    }
    let conn = open_connection(path, true, WRITER_CACHE_KIB)?;
    schema::create(&conn)?;
    check_incremental(&conn)?;
    Ok((conn, true))
}

fn check_incremental(conn: &Connection) -> Result<()> {
    let mode: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if mode != 2 {
        return Err(Error::Corrupt(format!(
            "the file's auto_vacuum is {mode}, not incremental"
        )));
    }
    Ok(())
}

fn open_existing(path: &Path, unclean: bool) -> Result<Existing> {
    let conn = open_connection(path, true, WRITER_CACHE_KIB)?;
    let found = user_version(&conn)?;
    if found == EMPTY {
        let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))?;
        if tables != 0 {
            return Err(Error::Corrupt("tables without a version".into()));
        }
        return Ok(Existing::Empty(conn));
    }
    if found > SCHEMA_VERSION {
        return Err(Error::NewerVersion {
            found,
            known: SCHEMA_VERSION,
        });
    }
    if found < SCHEMA_VERSION {
        return Err(Error::OlderVersion {
            found,
            known: SCHEMA_VERSION,
        });
    }
    check_incremental(&conn)?;
    if unclean {
        let first: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if first != "ok" {
            return Err(Error::Corrupt(first));
        }
    }
    Ok(Existing::Whole(conn))
}

fn set_aside(dir: &Path, why: &str, lock: &Lock, report: &mut OpenReport) -> Result<PathBuf> {
    lock.check()?;
    const PREFIX: &str = "summaries-set-aside-";
    let mut existing: Vec<(u64, PathBuf)> = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let Ok(entry) = entry else {
                    report.entries_unreadable += 1;
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(rest) = name.strip_prefix(PREFIX) else {
                    continue;
                };
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                if let Some(n) = rest.split('-').next().and_then(|n| n.parse::<u64>().ok()) {
                    existing.push((n, entry.path()));
                }
            }
        }
        Err(_) => report.entries_unreadable += 1,
    }
    let next = existing
        .iter()
        .map(|e| e.0)
        .max()
        .map_or(1, |n| n.saturating_add(1));
    let target = dir.join(format!("{PREFIX}{next:012}-{why}"));
    std::fs::create_dir(&target)
        .map_err(|e| Error::io(format!("making {}", target.display()), e))?;
    for name in [
        format!("{}-wal", crate::DB_FILE),
        format!("{}-shm", crate::DB_FILE),
        crate::DB_FILE.to_owned(),
    ] {
        let from = dir.join(&name);
        if from.exists() {
            std::fs::rename(&from, target.join(&name))
                .map_err(|e| Error::io(format!("moving {name} aside"), e))?;
        }
    }
    existing.push((next, target.clone()));
    existing.sort();
    while existing.len() > MAX_SET_ASIDE {
        let (_, oldest) = existing.remove(0);
        if std::fs::remove_dir_all(&oldest).is_err() {
            report.old_folders_not_deleted += 1;
        }
    }
    Ok(target)
}
