//! The one writer: opening (and setting a damaged file aside), `put`, `failed` and `collect`.
//!
//! Every change is one SQLite transaction (`BEGIN IMMEDIATE`, WAL, `synchronous = NORMAL`): a kill at any moment leaves
//! the file as it was before or after it, never half, and what a power cut can lose is the last commits, which are made
//! again from the files. A symbol's row and its keyword row are written in the same transaction, always.

use crate::codec::{encode_list, is_clock_bound, kind_code, why_code, why_from};
use crate::error::{Error, Result};
use crate::limits::*;
use crate::lock::Lock;
use crate::reader::{EMPTY, Reader, open_connection, user_version};
use crate::schema::{self, SCHEMA_VERSION};

const KEEP_FILE: &str = "symbols.keep";
use crate::types::{CollectReport, Config, ContentKey, OpenReport, Put};
use crate::words::split_words;
use outline::{Incomplete, Outline};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::borrow::Borrow;
use std::path::{Path, PathBuf};

/// The only writer of `symbols.sqlite`; everything a [`Reader`] does, it does too (it dereferences to one).
pub struct Writer {
    reader: Reader,
    lock: Lock,
    dir: PathBuf,
    /// A collection that is being made step by step ([`Writer::collect_begin`]).
    collecting: Option<Collecting>,
}

/// Where a step-by-step collection is.
struct Collecting {
    max_keys: usize,
    /// Keys given so far (duplicates included, as the limit counts them).
    listed: usize,
    report: CollectReport,
    phase: Phase,
    /// The id the walk of the current table went up to.
    after: i64,
    /// Free pages at the last round of giving them back.
    free: i64,
    rounds: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Outlines,
    Failures,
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

impl Writer {
    /// Opens `symbols.sqlite` in `dir` for writing, making it if it isn't there, and becomes its only writer
    /// ([`Error::WriterBusy`] if another process is). A file that is damaged (the whole file is checked, with SQLite's
    /// `quick_check`, when the last stop was not a clean one: a log was left behind), that does not give pages back
    /// (`auto_vacuum` not incremental) or is of an older schema is moved into a folder of its own and a new one is made at once; the report
    /// says so. A file of a newer schema is left as it is ([`Error::NewerVersion`]). Nothing but `symbols.sqlite` and its
    /// log files is ever opened, moved or deleted (and set-aside folders this crate made, past [`MAX_SET_ASIDE`]).
    pub fn open(dir: &Path, config: Config) -> Result<(Writer, OpenReport)> {
        Self::open_with(dir, config, false)
    }

    /// [`Writer::open`] for a file the caller knows is damaged (it failed while it was in use, which a check at open may
    /// not see): the file is moved aside, under the lock and with its log files first, and a new one is made. The report
    /// says where it went.
    pub fn open_replacing(dir: &Path, config: Config) -> Result<(Writer, OpenReport)> {
        Self::open_with(dir, config, true)
    }

    fn open_with(dir: &Path, config: Config, replace: bool) -> Result<(Writer, OpenReport)> {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::io(format!("making {}", dir.display()), e))?;
        let lock = Lock::take(dir)?;
        let path = dir.join(crate::DB_FILE);
        let mut report = OpenReport::default();
        // A log with something in it is what a stop that was not clean leaves (a clean close of the last connection
        // checkpoints and deletes it). Only then is the whole file read to check it: a clean open of a 72 MB file went from
        // 283 ms to a few, measured 2026-12-11.
        let unclean = std::fs::metadata(dir.join(format!("{}-wal", crate::DB_FILE)))
            .is_ok_and(|m| m.len() > 0);
        // (With `replace` the file is moved first, so its log is not looked at.)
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
                // Once: what could not be used is moved aside and a new file is made.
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
        let writer = Writer {
            reader: Reader {
                conn,
                outline_version: i64::from(config.outline_version),
            },
            lock,
            dir: dir.to_owned(),
            collecting: None,
        };
        Ok((writer, report))
    }

    /// Stores outlines, all in one commit. For each, in order, the result says what became of it:
    ///
    /// * a complete outline, or one that stopped for a reason that does not depend on the clock (`TextTooLong`,
    ///   `TooManySymbols`, `TooDeep`, `NoParser`): replaces what the content had, whatever its outline version,
    ///   and ends its tries: [`Put::Stored`];
    /// * `ParseTimeout` or `WalkTimeout`: **not stored**, a try is counted: [`Put::Retry`], and [`Put::GaveUp`] at
    ///   [`MAX_TRIES`];
    /// * `Cancelled`: nothing at all: [`Put::Cancelled`].
    ///
    /// At most [`MAX_BATCH_OUTLINES`] outlines and [`MAX_BATCH_SYMBOLS`] symbols, and each outline within `outline`'s own
    /// limits ([`MAX_SYMBOL_BYTES`] a symbol): over any of them nothing is written and the error says which.
    pub fn put(&mut self, items: &[(&ContentKey, &Outline)]) -> Result<Vec<Put>> {
        validate(items)?;
        self.lock.check()?;
        let version = self.reader.outline_version;
        let tx = begin(&self.reader.conn)?;
        let mut results = Vec::with_capacity(items.len());
        for (key, outline) in items {
            results.push(match outline.why {
                Some(Incomplete::Cancelled) => Put::Cancelled,
                Some(why) if is_clock_bound(why) => record_try(&tx, key, why, version)?,
                _ => {
                    store(&tx, key, outline, version)?;
                    Put::Stored
                }
            });
        }
        tx.commit()?;
        Ok(results)
    }

    /// Counts a try that failed for `why`, for a content whose outline could not be had: `Put::Retry` or, at
    /// [`MAX_TRIES`], `Put::GaveUp`. `Cancelled` counts nothing. One commit.
    pub fn failed(&mut self, key: &ContentKey, why: Incomplete) -> Result<Put> {
        if why == Incomplete::Cancelled {
            return Ok(Put::Cancelled);
        }
        self.lock.check()?;
        let tx = begin(&self.reader.conn)?;
        let put = record_try(&tx, key, why, self.reader.outline_version)?;
        tx.commit()?;
        Ok(put)
    }

    /// Takes out what no content in `keep` has: outlines (with their symbols and keyword rows), tries and
    /// give-ups; and everything of an older outline version. Rows of a newer one (another binary's) are left alone. `keep` is read once, as it comes, into a list in a file of its own in
    /// the folder (`symbols.keep`, commits of [`KEEP_BATCH`] keys, at most [`MAX_KEEP_KEYS`] keys: over it nothing is deleted), and the rest goes in commits of at most [`COLLECT_CHUNK`] outlines: memory
    /// stays the size of a batch whatever the number of contents. Free pages are then given back to the system.
    ///
    /// **A list that leaves out a content that is still referenced loses its outline**; it is made again at the next
    /// [`Reader::needs`], so the harm is time. Nothing is held locked while `keep` is being read, but an outline `put`
    /// by another path in the meantime is not in the list: there is one writer, and it is this one.
    pub fn collect<K: Borrow<ContentKey>>(
        &mut self,
        keep: impl IntoIterator<Item = K>,
    ) -> Result<CollectReport> {
        self.collect_limited(keep, MAX_KEEP_KEYS)
    }

    /// [`Writer::collect`] with the number of keys it takes given (a test uses a small one).
    pub(crate) fn collect_limited<K: Borrow<ContentKey>>(
        &mut self,
        keep: impl IntoIterator<Item = K>,
        max_keys: usize,
    ) -> Result<CollectReport> {
        self.begin_collecting(max_keys)?;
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

    /// Starts a collection that is made in steps, so that a caller can look at a stop (and ask a governor) between them:
    /// [`Writer::collect_begin`], then [`Writer::collect_keep`] for every content still referenced (as many calls as it
    /// likes), then [`Writer::collect_step`] until it says [`CollectStep::Done`]. Nothing is deleted before the first
    /// step, and a list over [`MAX_KEEP_KEYS`] ends the collection with nothing deleted. [`Writer::collect_abandon`]
    /// ends one at any point (what was deleted stays deleted; what was not stays). One collection at a time: beginning
    /// one drops the one before. The same rule as [`Writer::collect`]: a list that leaves out a content that is still
    /// referenced loses its outline.
    pub fn collect_begin(&mut self) -> Result<()> {
        self.begin_collecting(MAX_KEEP_KEYS)
    }

    /// [`Writer::collect_begin`] with a list that may hold fewer keys than [`MAX_KEEP_KEYS`] (a caller that wants its own,
    /// smaller bound, or a test). More than `MAX_KEEP_KEYS` is not given: the smaller of the two is used.
    pub fn collect_begin_with_limit(&mut self, max_keys: usize) -> Result<()> {
        self.begin_collecting(max_keys.min(MAX_KEEP_KEYS))
    }

    fn begin_collecting(&mut self, max_keys: usize) -> Result<()> {
        self.collect_abandon();
        self.lock.check()?;
        let conn = &self.reader.conn;
        // The list of what to keep goes in a file of its own in the folder, not into SQLite's temporary storage, which is
        // in the system's temporary folder and in memory. No journal: if it is lost, the collection starts again.
        let keep_path = self.dir.join(KEEP_FILE);
        let _ = std::fs::remove_file(&keep_path);
        let attach = keep_path
            .to_str()
            .ok_or_else(|| Error::Invalid("the folder's name is not text".into()))?;
        conn.execute("ATTACH DATABASE ?1 AS keep_db", [attach])?;
        // Started before the tables are made, so that a failure here is dropped like any other.
        self.collecting = Some(Collecting {
            max_keys,
            listed: 0,
            report: CollectReport::default(),
            phase: Phase::Outlines,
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

    /// Adds contents still referenced to the list of the collection begun ([`Writer::collect_begin`]), in commits of
    /// [`KEEP_BATCH`] keys. Over [`MAX_KEEP_KEYS`] in all the collection is ended and nothing is deleted.
    pub fn collect_keep<K: Borrow<ContentKey>>(
        &mut self,
        keys: impl IntoIterator<Item = K>,
    ) -> Result<()> {
        let Some(collecting) = self.collecting.as_mut() else {
            return Err(Error::Invalid("no collection was begun".into()));
        };
        if collecting.phase != Phase::Outlines || collecting.after != 0 {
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

    /// One bounded piece of the collection: at most [`COLLECT_CHUNK`] outlines (one commit), or [`COLLECT_CHUNK`] times
    /// ten tries, or one round of giving 2,000 free pages back, or the end.
    pub fn collect_step(&mut self) -> Result<CollectStep> {
        self.lock.check()?;
        let version = self.reader.outline_version;
        let conn = &self.reader.conn;
        let Some(c) = self.collecting.as_mut() else {
            return Err(Error::Invalid("no collection was begun".into()));
        };
        // Both walks go by id, from where the last chunk ended: a scan from the front for every chunk would read all the
        // kept rows again each time (quadratic; 80,000 outlines took 5 s where 20,000 took 0.5 s).
        match c.phase {
            Phase::Outlines => {
                let tx = begin(conn)?;
                let ids: Vec<i64> = tx
                    .prepare_cached(
                        "SELECT o.id FROM outlines o
                         WHERE o.id > ?3
                           AND (o.version < ?1
                                OR (o.version = ?1
                                    AND NOT EXISTS (SELECT 1 FROM keep_db.keep k WHERE k.hash = o.hash AND k.variant = o.variant)))
                         ORDER BY o.id LIMIT ?2",
                    )?
                    .query_map(params![version, COLLECT_CHUNK as i64, c.after], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                let Some(&last) = ids.last() else {
                    drop(tx);
                    c.phase = Phase::Failures;
                    c.after = 0;
                    return Ok(CollectStep::More);
                };
                for id in &ids {
                    let symbols: i64 = tx
                        .prepare_cached("SELECT COUNT(*) FROM symbols WHERE outline = ?1")?
                        .query_row([id], |r| r.get(0))?;
                    tx.prepare_cached(
                        "DELETE FROM symbol_fts WHERE rowid IN (SELECT id FROM symbols WHERE outline = ?1)",
                    )?
                    .execute([id])?;
                    tx.prepare_cached("DELETE FROM outlines WHERE id = ?1")?
                        .execute([id])?;
                    c.report.outlines += 1;
                    c.report.symbols += symbols.max(0) as u64;
                }
                tx.commit()?;
                c.after = last;
                Ok(CollectStep::More)
            }
            Phase::Failures => {
                let tx = begin(conn)?;
                let ids: Vec<i64> = tx
                    .prepare_cached(
                        "SELECT f.id FROM failures f
                         WHERE f.id > ?3
                           AND (f.version < ?1
                                OR (f.version = ?1
                                    AND NOT EXISTS (SELECT 1 FROM keep_db.keep k WHERE k.hash = f.hash AND k.variant = f.variant)))
                         ORDER BY f.id LIMIT ?2",
                    )?
                    .query_map(params![version, COLLECT_CHUNK as i64 * 10, c.after], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                let Some(&last) = ids.last() else {
                    drop(tx);
                    c.phase = Phase::Pages;
                    return Ok(CollectStep::More);
                };
                for id in &ids {
                    tx.prepare_cached("DELETE FROM failures WHERE id = ?1")?
                        .execute([id])?;
                }
                tx.commit()?;
                c.report.failures += ids.len() as u64;
                c.after = last;
                Ok(CollectStep::More)
            }
            Phase::Pages => {
                if vacuum_round(conn, &mut c.free, &mut c.rounds)? {
                    return Ok(CollectStep::More);
                }
                // A reader holding the log makes this a partial checkpoint, not an error: the log is cut at the next one.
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

    /// Ends the collection being made, if any, without finishing it, and deletes its list. Safe to call at any time and
    /// when there is none.
    pub fn collect_abandon(&mut self) {
        if self.collecting.take().is_some() {
            // The list goes whether or not the collection finished.
            let _ = self.reader.conn.execute_batch("DETACH DATABASE keep_db");
        }
        let _ = std::fs::remove_file(self.dir.join(KEEP_FILE));
    }
}

fn begin(conn: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

/// Everything about a batch that can be told before anything is written.
fn validate(items: &[(&ContentKey, &Outline)]) -> Result<()> {
    if items.len() > MAX_BATCH_OUTLINES {
        return Err(Error::Invalid(format!(
            "{} outlines in one batch; at most {MAX_BATCH_OUTLINES}",
            items.len()
        )));
    }
    let mut total_symbols = 0usize;
    for (i, (_, o)) in items.iter().enumerate() {
        if o.why.is_some_and(is_clock_bound) {
            continue; // nothing of it is kept
        }
        let bad = |why: String| Error::Invalid(format!("outline {i} of the batch: {why}"));
        if o.symbols.len() > outline::MAX_SYMBOLS {
            return Err(bad(format!(
                "{} symbols; at most {}",
                o.symbols.len(),
                outline::MAX_SYMBOLS
            )));
        }
        total_symbols += o.symbols.len();
        if o.imports.len() > outline::MAX_IMPORTS
            || o.imports.iter().map(|s| s.len() + 4).sum::<usize>() > MAX_IMPORT_BYTES
        {
            return Err(bad(format!(
                "more than {} imports or {MAX_IMPORT_BYTES} bytes of them",
                outline::MAX_IMPORTS
            )));
        }
        for (n, s) in o.symbols.iter().enumerate() {
            let bytes = s.name.len()
                + s.qualified_name.len()
                + s.signature.len()
                + s.doc.len()
                + [&s.bases, &s.attributes, &s.modifiers]
                    .iter()
                    .flat_map(|list| list.iter())
                    .map(|t| t.len() + 4)
                    .sum::<usize>();
            if bytes > MAX_SYMBOL_BYTES {
                return Err(bad(format!(
                    "symbol {n} has {bytes} bytes of text; at most {MAX_SYMBOL_BYTES}"
                )));
            }
            if s.parent.is_some_and(|p| p as usize >= n) {
                return Err(bad(format!(
                    "symbol {n} has a parent that does not come before it"
                )));
            }
        }
    }
    if total_symbols > MAX_BATCH_SYMBOLS {
        return Err(Error::Invalid(format!(
            "{total_symbols} symbols in one batch; at most {MAX_BATCH_SYMBOLS}"
        )));
    }
    Ok(())
}

/// Removes what is stored for a content at this outline version and older ones (never a newer one: another binary
/// that uses it would be erased by this one, and the two would take turns): keyword rows first (they are found through the
/// symbols), then the outline, whose symbols go with it.
fn delete_key(tx: &Transaction<'_>, key: &ContentKey, version: i64) -> Result<()> {
    let args = params![&key.hash[..], key.variant, version];
    tx.prepare_cached(
        "DELETE FROM symbol_fts WHERE rowid IN
           (SELECT s.id FROM outlines o JOIN symbols s ON s.outline = o.id WHERE o.hash = ?1 AND o.variant = ?2 AND o.version <= ?3)",
    )?
    .execute(args)?;
    tx.prepare_cached("DELETE FROM outlines WHERE hash = ?1 AND variant = ?2 AND version <= ?3")?
        .execute(args)?;
    Ok(())
}

fn store(tx: &Transaction<'_>, key: &ContentKey, o: &Outline, version: i64) -> Result<()> {
    delete_key(tx, key, version)?;
    tx.prepare_cached(
        "INSERT INTO outlines(hash, variant, version, complete, why, errors, error_bytes, lines, imports)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        &key.hash[..],
        key.variant,
        version,
        o.complete,
        o.why.map(why_code),
        o.errors,
        o.error_bytes,
        o.lines,
        encode_list(&o.imports),
    ])?;
    let outline_id = tx.last_insert_rowid();
    let mut add_symbol = tx.prepare_cached(
        "INSERT INTO symbols(outline, ordinal, kind, name, qualified, parent, signature, bases, attributes, modifiers,
                             doc, first_line, last_line, body_first_line)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?;
    let mut add_words = tx.prepare_cached(&format!(
        "INSERT INTO symbol_fts(rowid, {}) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        schema::FTS_COLUMNS
    ))?;
    for (ordinal, s) in o.symbols.iter().enumerate() {
        add_symbol.execute(params![
            outline_id,
            ordinal as i64,
            kind_code(s.kind),
            s.name,
            s.qualified_name,
            s.parent,
            s.signature,
            encode_list(&s.bases),
            encode_list(&s.attributes),
            encode_list(&s.modifiers),
            s.doc,
            s.first_line,
            s.last_line,
            s.body_first_line,
        ])?;
        let id = tx.last_insert_rowid();
        // Words as `lookup::identifier` has them (the name whole, lowercased by the tokenizer) and, in addition, the
        // camelCase split. The qualified name has both forms too, so a method is found by the words of its type.
        add_words.execute(params![
            id,
            s.name,
            split_words(&s.name),
            format!("{} {}", s.qualified_name, split_words(&s.qualified_name)),
            s.kind.name(),
            s.signature,
            s.bases.join(" "),
            s.attributes.join(" "),
            s.doc,
        ])?;
    }
    // An outline ends the tries of its content, at this version and older ones; a newer binary's are its own.
    tx.prepare_cached("DELETE FROM failures WHERE hash = ?1 AND variant = ?2 AND version <= ?3")?
        .execute(params![&key.hash[..], key.variant, version])?;
    Ok(())
}

fn record_try(
    tx: &Transaction<'_>,
    key: &ContentKey,
    why: Incomplete,
    version: i64,
) -> Result<Put> {
    let args = params![&key.hash[..], key.variant, version];
    tx.prepare_cached(
        "INSERT INTO failures(hash, variant, version, tries, reason, given_up) VALUES(?1, ?2, ?3, 1, ?4, 0)
         ON CONFLICT(hash, variant, version) DO UPDATE SET tries = MIN(tries + 1, ?5), reason = excluded.reason",
    )?
    .execute(params![
        &key.hash[..],
        key.variant,
        version,
        why_code(why),
        MAX_TRIES
    ])?;
    let tries: i64 = tx
        .prepare_cached(
            "SELECT tries FROM failures WHERE hash = ?1 AND variant = ?2 AND version = ?3",
        )?
        .query_row(args, |r| r.get(0))?;
    let tries = u32::try_from(tries).unwrap_or(MAX_TRIES);
    if tries >= MAX_TRIES {
        tx.prepare_cached(
            "UPDATE failures SET given_up = 1 WHERE hash = ?1 AND variant = ?2 AND version = ?3",
        )?
        .execute(args)?;
        let reason: i64 = tx
            .prepare_cached(
                "SELECT reason FROM failures WHERE hash = ?1 AND variant = ?2 AND version = ?3",
            )?
            .query_row(args, |r| r.get(0))?;
        return Ok(Put::GaveUp {
            reason: why_from(reason)?,
        });
    }
    Ok(Put::Retry { tries })
}

/// One round of handing free pages back to the system (the file was made with `auto_vacuum = incremental`), 2,000 pages
/// (8 MB). `true` when there may be more to give: it stops when a round frees nothing (a file that does not give pages
/// back would otherwise be asked for ever) and after [`MAX_VACUUM_ROUNDS`] rounds. `free` and `rounds` are the caller's
/// memory of the rounds before (`free` starts at -1).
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

/// Every round, at once, then the log cut (what `collect` does a step at a time).
#[cfg(test)]
fn give_back_free_pages(conn: &Connection) -> Result<()> {
    let (mut free, mut rounds) = (-1i64, 0usize);
    while vacuum_round(conn, &mut free, &mut rounds)? {}
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

/// A file at the current schema, or a new one. `Corrupt` for anything that is not usable as it is.
fn open_or_make(path: &Path, unclean: bool) -> Result<(Connection, bool)> {
    if path.exists() {
        match open_existing(path, unclean)? {
            Existing::Whole(conn) => return Ok((conn, false)),
            Existing::Empty(conn) => {
                // No table yet, so this is still in time to choose how pages are given back (a file that was there empty
                // chose it in `open_connection`); the check after tells whether it took.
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

/// `collect` hands pages back only in a file made with `auto_vacuum = incremental`; any other is made again.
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
        // The whole file, for damage that no query would run into until it mattered. Reads every page.
        let first: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if first != "ok" {
            return Err(Error::Corrupt(first));
        }
    }
    Ok(Existing::Whole(conn))
}

/// Moves `symbols.sqlite` and its log files into a folder of its own inside `dir` and says where; then deletes the
/// oldest folders of this kind past [`MAX_SET_ASIDE`]. The folder is `symbols-set-aside-<n>-<why>`, apart from the store's
/// `set-aside-*`, with `n` one more than the highest number there is: the clock is not used, so one that was set back
/// can't make a new folder look old and be the one deleted. The log files move first: a stop between the moves must not
/// leave an old log beside the database of the next open.
fn set_aside(dir: &Path, why: &str, lock: &Lock, report: &mut OpenReport) -> Result<PathBuf> {
    lock.check()?;
    const PREFIX: &str = "symbols-set-aside-";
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
        // The file is already moved; an old folder that stays is counted, not an error.
        if std::fs::remove_dir_all(&oldest).is_err() {
            report.old_folders_not_deleted += 1;
        }
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn giving_pages_back_stops_when_it_cannot_make_progress() {
        let dir = std::env::temp_dir().join(format!("symbols-vac-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join("x.sqlite")).unwrap();
        // auto_vacuum off: `incremental_vacuum` frees nothing and the free list never empties.
        conn.execute_batch(
            "PRAGMA auto_vacuum = 0; CREATE TABLE t(a BLOB);
             WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 500)
             INSERT INTO t SELECT zeroblob(4000) FROM c;
             DELETE FROM t;",
        )
        .unwrap();
        let free: i64 = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert!(free > 100, "{free}");
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(give_back_free_pages(&conn).is_ok());
        });
        let finished = wait.recv_timeout(std::time::Duration::from_secs(20));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(finished.is_ok(), "give_back_free_pages never returned");
    }

    use outline::{Kind, Symbol};

    fn key(n: u64) -> ContentKey {
        let mut hash = [0u8; 32];
        hash[..8].copy_from_slice(&n.to_le_bytes());
        ContentKey {
            hash,
            variant: "cs".into(),
        }
    }

    /// One symbol whose doc says "common" and a word of its own.
    fn common(n: u64) -> Outline {
        Outline {
            symbols: vec![Symbol {
                kind: Kind::Method,
                name: format!("M{n}"),
                qualified_name: format!("M{n}"),
                parent: None,
                signature: String::new(),
                bases: vec![],
                attributes: vec![],
                modifiers: vec![],
                doc: format!("common word{n}"),
                first_line: 1,
                last_line: 2,
                body_first_line: None,
            }],
            complete: true,
            lines: 2,
            ..Outline::default()
        }
    }

    fn put_common(w: &mut Writer, numbers: std::ops::Range<u64>) {
        let keys: Vec<ContentKey> = numbers.clone().map(key).collect();
        let outlines: Vec<Outline> = numbers.map(common).collect();
        let items: Vec<(&ContentKey, &Outline)> = keys.iter().zip(&outlines).collect();
        w.put(&items).unwrap();
    }

    #[test]
    fn a_search_ranks_at_most_the_cap_and_says_when_it_cut() {
        let dir = tempfile::tempdir().unwrap();
        let (mut w, _) = Writer::open(dir.path(), Config { outline_version: 1 }).unwrap();
        put_common(&mut w, 0..30);
        let few = w.search_ranking(&["common"], 5, 10).unwrap();
        assert!(few.capped);
        assert_eq!(few.hits.len(), 5);
        let all = w.search_ranking(&["common"], 5, 100).unwrap();
        assert!(!all.capped);
        // A word that few symbols have is found whatever the cap.
        let rare = w.search_ranking(&["word29"], 5, 10).unwrap();
        assert_eq!(rare.hits.len(), 1);
        assert!(!rare.capped);
    }

    #[test]
    fn matches_of_another_version_do_not_use_up_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        {
            let (mut w, _) = Writer::open(dir.path(), Config { outline_version: 1 }).unwrap();
            put_common(&mut w, 0..30);
        }
        let (mut w, _) = Writer::open(dir.path(), Config { outline_version: 2 }).unwrap();
        put_common(&mut w, 100..103);
        let found = w.search_ranking(&["common"], 10, 5).unwrap();
        assert!(!found.capped);
        assert_eq!(found.hits.len(), 3);
    }

    #[test]
    fn a_keep_list_over_the_limit_deletes_nothing_and_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (mut w, _) = Writer::open(dir.path(), Config { outline_version: 1 }).unwrap();
        put_common(&mut w, 0..20);
        let r = w.collect_limited((0..10).map(key), 5);
        assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
        assert_eq!(w.stats().unwrap().outlines, 20);
        assert!(!dir.path().join(KEEP_FILE).exists());
        w.collect_limited((0..10).map(key), 10).unwrap();
        assert_eq!(w.stats().unwrap().outlines, 10);
        assert!(!dir.path().join(KEEP_FILE).exists());
    }

    #[test]
    fn a_collection_in_steps_deletes_one_chunk_a_step_and_can_be_abandoned_between_two() {
        let dir = tempfile::tempdir().unwrap();
        let (mut w, _) = Writer::open(dir.path(), Config { outline_version: 1 }).unwrap();
        put_common(&mut w, 0..250);
        w.collect_begin().unwrap();
        w.collect_keep((0..50).map(key)).unwrap();
        assert_eq!(w.collect_listed(), Some(50));
        assert_eq!(
            w.stats().unwrap().outlines,
            250,
            "nothing before the first step"
        );
        assert_eq!(w.collect_step().unwrap(), CollectStep::More);
        assert_eq!(
            w.stats().unwrap().outlines,
            150,
            "a step is one chunk of {COLLECT_CHUNK}"
        );
        // Given up half way: what was taken stays, what was not stays, and no list is left.
        w.collect_abandon();
        assert!(!dir.path().join(KEEP_FILE).exists());
        assert_eq!(w.stats().unwrap().outlines, 150);
        assert!(matches!(w.collect_step(), Err(Error::Invalid(_))));
        // A whole one, step by step.
        w.collect_begin().unwrap();
        w.collect_keep((0..50).map(key)).unwrap();
        let mut steps = 0;
        let report = loop {
            steps += 1;
            assert!(steps < 100, "it must end");
            if let CollectStep::Done(report) = w.collect_step().unwrap() {
                break report;
            }
        };
        assert!(steps >= 3, "{steps}");
        assert_eq!(report.outlines, 100);
        assert_eq!(w.stats().unwrap().outlines, 50);
        assert!(!dir.path().join(KEEP_FILE).exists());
    }
}
