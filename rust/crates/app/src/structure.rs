//! The structure level of the enhanced index (ARCHITECTURE.md): the classes and methods of the code folders that ask for
//! it, kept in `symbols.sqlite` beside the code index.
//!
//! ```text
//!   index changed since the last pass? (a mark: highest content id, number of code files, outlines stored)
//!        │ no: nothing is looked at         yes ▼
//!   walk 1, per page: which (hash, language) have no outline? and (first walk of a process, or when something says
//!        there may be dead outlines) the keys still referenced go to the collection's list on disk
//!   collect, a chunk at a time: outlines no file has any more                       ◄── each unit asked of the governor
//!   walk 2, per batch: read the file again, check its hash, outline, one commit
//!        └─► mark written: the index looked like this when the level had caught up
//! ```
//!
//! * **It goes last.** The service runs a pass only when neither side has a file waiting and backfill is on, after the
//!   encoder was let go. Every unit of work (a page of the walk, a chunk of the collection, a batch) is asked of the
//!   governor as backlog work and followed by its cost; between units the pass looks at `stop`, `sync`, backfill and the
//!   two indexes' waiting files, and gives way at once to any of them. A governor that says wait (hours, battery, heat)
//!   ends the pass instead of holding the loop ([`Indexer::ask_structure`]); a rest is slept in short slices.
//! * **It does not look when nothing changed.** The mark of the index is kept in `symbols.mark` when a pass ends
//!   complete. A sync that changed nothing, or a restart of the helper, leaves the mark as it was and the pass is two
//!   small queries.
//! * **The key is the bytes and the language.** The store's variant for a content is the same for `.ts` and `.tsx`
//!   (`code:lines:src`), which outline differently, so a content here is `(hash, language)`, taken from the file's name
//!   ([`key`]). One content that two files read as two languages has two outlines.
//! * **Nothing is believed from the index alone.** The text is read from the file again, with the guarded reader the
//!   indexer uses, and an outline is made only when its hash is the one the index has: a file that changed since is left
//!   for the next sync.
//! * **The file is bounded.** Outlines of contents no file has are taken out ([`Structure::contents_removed`], and a
//!   look at the first walk of every process). The list of contents still referenced lives on disk and holds up to
//!   `symbols::MAX_KEEP_KEYS` (2,000,000). A code index with more live contents than that cannot be collected, so the
//!   level stops adding outlines when it holds that many (said once): setting the file aside and rebuilding it would
//!   only reach the same size again, and keeping the outlines made is the one choice that neither loses what is there
//!   nor lets the file grow.
//! * **It can all be made again**, so the level is switched off by deleting its files ([`switch_off`]), and a damaged file
//!   is set aside by `symbols` itself under its lock ([`Structure::fail`] leaves a note, the next open acts on it).

use crate::emit::event;
use crate::encoder::EncoderSource;
use crate::error::Result;
use crate::host::Host;
use crate::indexer::{Asked, Indexer, RunEnd};
use crate::read::{self, Read};
use governor::BatchCost;
use outline::Language;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use symbols::{CollectStep, ContentKey};

/// Files of the index looked at in one page of a walk.
const PAGE_FILES: usize = 1000;
/// Files outlined in one batch, at most (the governor is asked before each batch).
const BATCH_FILES: usize = 64;
/// A batch is closed after this long, so that the governor's rests follow the work closely. An outline takes
/// milliseconds; a single huge one is bounded by `outline`'s own limits (half a second to parse, half to read).
const BATCH_TIME: Duration = Duration::from_millis(250);
/// Symbols a batch may hold before it is written: `symbols` takes 50,000 in one commit, and one outline may add 5,000.
const BATCH_SYMBOLS: usize = symbols::MAX_BATCH_SYMBOLS - outline::MAX_SYMBOLS;
/// Contents remembered as "not to try again": those that timed out in this pass, and those the store would not take
/// (for the rest of the process). Past it a repeat costs one more try; the sets stay this small.
const MOST_REMEMBERED: usize = 10_000;
/// Progress is said at most this often while a pass runs.
const SAY_EVERY: Duration = Duration::from_secs(1);

/// The marker a run-time `Corrupt` leaves for the next open.
const DAMAGED_MARKER: &str = "symbols.damaged";
/// Where the index looked as it was when the level last caught up.
const MARK_FILE: &str = "symbols.mark";
/// What a set-aside folder of `symbols` is called (its name starts with this).
const ASIDE_PREFIX: &str = "symbols-set-aside-";
/// The folder an earlier build of this program moved a damaged file into.
const OLD_ASIDE_FOLDER: &str = "symbols-damaged";

/// What `symbols` is opened with: the outline version of the `outline` crate this program was built with.
pub fn symbols_config() -> symbols::Config {
    symbols::Config {
        outline_version: outline::VERSION,
    }
}

/// How a language is written in a key. Fixed strings: renaming one makes every outline of it be made again.
pub fn language_tag(language: Language) -> &'static str {
    match language {
        Language::CSharp => "csharp",
        Language::TypeScript => "typescript",
        Language::Tsx => "tsx",
        Language::JavaScript => "javascript",
        Language::Jsx => "jsx",
        Language::Python => "python",
        Language::Rust => "rust",
    }
}

/// The key of a content read as `language`.
pub fn key(hash: [u8; 32], language: Language) -> ContentKey {
    ContentKey {
        hash,
        variant: language_tag(language).to_owned(),
    }
}

/// The language of the file at `path`, when `outline` reads it.
pub fn language_of(path: &str) -> Option<Language> {
    Language::of(path.rsplit('/').next().unwrap_or(path))
}

pub(crate) fn is_inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder.trim_end_matches('/'))
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether the folder that holds `path` (the deepest chosen one, as the crawl gives a file to exactly one) has the
/// structure level on.
pub(crate) fn switched_on(roots: &[(String, bool)], path: &str) -> bool {
    roots
        .iter()
        .filter(|(root, _)| is_inside(path, root))
        .max_by_key(|(root, _)| root.trim_end_matches('/').len())
        .is_some_and(|(_, on)| *on)
}

/// The files that make up the level in `dir`: `symbols.sqlite`, its write-ahead log and shared memory, its lock, the
/// list a collection leaves if it is killed, the note of a damaged file and the mark.
fn file_names() -> [String; 7] {
    [
        symbols::DB_FILE.to_owned(),
        format!("{}-wal", symbols::DB_FILE),
        format!("{}-shm", symbols::DB_FILE),
        "symbols.lock".to_owned(),
        "symbols.keep".to_owned(),
        DAMAGED_MARKER.to_owned(),
        MARK_FILE.to_owned(),
    ]
}

/// Deletes everything of the structure level in `dir` (the code index's folder): the files of [`file_names`] and the
/// folders `symbols` set damaged files aside into (each a whole old file), and nothing else (`engine.sqlite` and the
/// vectors are not looked at). Returns how many it deleted, and the first error that was not "not there".
pub fn switch_off(dir: &Path) -> (usize, Option<std::io::Error>) {
    let mut deleted = 0;
    let mut first_error = None;
    let mut note = |result: std::io::Result<()>| match result {
        Ok(()) => deleted += 1,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            first_error.get_or_insert(e);
        }
    };
    for name in file_names() {
        note(std::fs::remove_file(dir.join(&name)));
    }
    note(std::fs::remove_dir_all(dir.join(OLD_ASIDE_FOLDER)));
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(ASIDE_PREFIX) && entry.file_type().is_ok_and(|t| t.is_dir()) {
                note(std::fs::remove_dir_all(entry.path()));
            }
        }
    }
    (deleted, first_error)
}

/// [`switch_off`], saying so: a `structure_off` event when something went, an `error` when something could not.
pub fn switch_off_said(dir: &Path, sink: &Arc<dyn crate::emit::Sink>) {
    let (deleted, error) = switch_off(dir);
    if deleted > 0 {
        sink.emit(&event(
            "structure_off",
            json!({"files": deleted, "code": true}),
        ));
    }
    if let Some(e) = error {
        sink.emit(&event(
            "error",
            json!({"message": format!("couldn't delete the structure files: {e}"), "fatal": false, "code": true}),
        ));
    }
}

/// Leaves a note, for the next open, that `symbols.sqlite` was found damaged while the writer had it in use. A run that
/// is part way through cannot move the file from under its own connection; the next open does, through
/// `symbols::Writer::open_replacing` (under the lock, log files first).
pub fn mark_damaged(dir: &Path, why: &str) {
    let text: String = why.chars().take(500).collect();
    // A note that cannot be written only means the next open does not know; a damaged file still fails its checks then.
    let _ = std::fs::write(dir.join(DAMAGED_MARKER), text);
}

/// What the index and the structure file looked like when a pass ended complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    /// The highest content id of the code index: an edited file has a new content, which has a higher one.
    contents: i64,
    /// Code files with a content: a file added or taken away changes it.
    files: u64,
    /// Outlines in `symbols.sqlite`: a file that was replaced or lost changes it, and the mark of the old one is dropped.
    outlines: u64,
}

/// What the choice of folders and the outline version make of the mark: another choice is another mark.
fn roots_digest(roots: &[(String, bool)]) -> String {
    let mut sorted: Vec<&(String, bool)> = roots.iter().collect();
    sorted.sort();
    let mut hasher = blake3::Hasher::new();
    hasher.update(format!("mark1 outline {}\n", outline::VERSION).as_bytes());
    for (root, on) in sorted {
        hasher.update(root.as_bytes());
        hasher.update(&[0, u8::from(*on), b'\n']);
    }
    hasher.finalize().to_hex().as_str()[..24].to_owned()
}

fn read_mark(dir: &Path, digest: &str) -> Option<Mark> {
    let text = std::fs::read_to_string(dir.join(MARK_FILE)).ok()?;
    let mut parts = text.split_whitespace();
    if parts.next()? != "mark1" || parts.next()? != digest {
        return None;
    }
    let mark = Mark {
        contents: parts.next()?.parse().ok()?,
        files: parts.next()?.parse().ok()?,
        outlines: parts.next()?.parse().ok()?,
    };
    parts.next().is_none().then_some(mark)
}

fn write_mark(dir: &Path, digest: &str, mark: &Mark) {
    let text = format!(
        "mark1 {digest} {} {} {}\n",
        mark.contents, mark.files, mark.outlines
    );
    // A mark that is not written only means the next pass looks again.
    let _ = std::fs::write(dir.join(MARK_FILE), text);
}

/// The structure level of one code index while the service runs.
pub struct Structure {
    dir: PathBuf,
    /// Every chosen code folder with its switch.
    roots: Vec<(String, bool)>,
    digest: String,
    /// `None` until it is open (the writer was busy at the start: tried again at the next pass), and after a failure.
    writer: Option<symbols::Writer>,
    /// A failure rests the level until the next process.
    failed: bool,
    /// Outlines stored, as far as this process knows.
    pub done: u64,
    /// Contents still without an outline, as counted at the start of the last pass; `None` before the first.
    pub waiting: Option<u64>,
    /// What the index looked like when the last complete pass began (from `symbols.mark` at the start of a process).
    seen: Option<Mark>,
    /// This process has made the list of what is still referenced once (and had the chance to collect).
    listed: bool,
    /// The list cannot be made: more contents than `symbols` takes. The level does not grow past what it has.
    too_many: bool,
    /// How many contents the list may hold: `symbols`' own limit unless a caller asks for less (see `limit_keep`).
    keep_cap: usize,
    /// The level holds as many outlines as the cap and stopped adding.
    at_cap: bool,
    /// Contents were removed from the index: outlines of contents no file has may be there.
    collect_due: bool,
    said: bool,
    said_rejected: bool,
    said_full: bool,
    /// Contents this pass has tried and not stored (a timeout, a file that changed): not tried again in the same pass.
    tried: HashSet<ContentKey>,
    /// Contents the store would not take, for the rest of the process.
    rejected: HashSet<ContentKey>,
    /// A content timed out in this pass and has tries left: the pass is not marked complete, so a later one tries again.
    retry_wanted: bool,
    last_said: Option<Duration>,
    /// How many times the index of outlines was asked what is missing (`Reader::needs`): a test reads it to see that a
    /// pass that has nothing to do asks nothing.
    pub needs_asked: u64,
}

impl Structure {
    /// Opens the level for the code index in `dir`, over the config's code folders. With no folder that has it on, the
    /// files of the level are deleted (that is how it is switched off) and there is nothing to run: `None`. A failure to
    /// open is said once, in an `error` event, and rests the level: the index works without it. A writer that is busy
    /// (the helper before this one is still going) is tried again at each pass.
    pub fn open(
        dir: &Path,
        config: &crawl::Config,
        sink: &Arc<dyn crate::emit::Sink>,
    ) -> Option<Structure> {
        let roots: Vec<(String, bool)> = config
            .code
            .iter()
            .map(|folder| {
                (
                    folder.path.to_string_lossy().into_owned(),
                    folder.enhance.structure,
                )
            })
            .collect();
        if !roots.iter().any(|(_, on)| *on) {
            switch_off_said(dir, sink);
            return None;
        }
        let digest = roots_digest(&roots);
        let mut st = Structure {
            dir: dir.to_owned(),
            roots,
            digest,
            writer: None,
            failed: false,
            done: 0,
            waiting: None,
            seen: None,
            listed: false,
            too_many: false,
            keep_cap: symbols::MAX_KEEP_KEYS,
            at_cap: false,
            collect_due: false,
            said: false,
            said_rejected: false,
            said_full: false,
            tried: HashSet::new(),
            rejected: HashSet::new(),
            retry_wanted: false,
            last_said: None,
            needs_asked: 0,
        };
        st.try_open(sink);
        Some(st)
    }

    /// Opens the writer if it is not open: a damaged file noted by an earlier run is set aside by `symbols` under its lock
    /// first. A busy writer leaves things as they are (tried again at the next pass); any other failure rests the level.
    fn try_open(&mut self, sink: &Arc<dyn crate::emit::Sink>) {
        if self.writer.is_some() || self.failed {
            return;
        }
        let replacing = self.dir.join(DAMAGED_MARKER).is_file();
        let opened = if replacing {
            symbols::Writer::open_replacing(&self.dir, symbols_config())
        } else {
            symbols::Writer::open(&self.dir, symbols_config())
        };
        match opened {
            Ok((writer, report)) => {
                if replacing {
                    let _ = std::fs::remove_file(self.dir.join(DAMAGED_MARKER));
                }
                if let Some(aside) = &report.set_aside {
                    sink.emit(&event(
                        "reindex",
                        json!({"from": if replacing { "damaged structure file" } else { "structure file" }, "set_aside": aside.display().to_string(), "code": true}),
                    ));
                }
                self.done = writer.stats().map_or(0, |s| s.outlines);
                // A mark of a file that was set aside, or made new, is of another file; one whose number of outlines
                // is not the file's is not believed either.
                self.seen = if report.created || report.set_aside.is_some() {
                    let _ = std::fs::remove_file(self.dir.join(MARK_FILE));
                    None
                } else {
                    read_mark(&self.dir, &self.digest).filter(|m| m.outlines == self.done)
                };
                if self.seen.is_some() {
                    self.waiting = Some(0);
                }
                self.writer = Some(writer);
            }
            Err(symbols::Error::WriterBusy) => {}
            Err(e) => {
                self.failed = true;
                sink.emit(&event(
                    "error",
                    json!({"message": format!("couldn't open the structure file: {e}; the index works without it"), "fatal": false, "code": true}),
                ));
            }
        }
    }

    /// Makes the list of contents still referenced (and so the level) smaller than `symbols` takes: at most `cap`. For a
    /// test, which cannot make two million contents.
    pub fn limit_keep(&mut self, cap: usize) {
        self.keep_cap = cap.min(symbols::MAX_KEEP_KEYS);
    }

    /// Contents were taken out of the index: the next pass collects outlines no file points at.
    pub fn contents_removed(&mut self) {
        self.collect_due = true;
    }

    /// Whether the level is at work (it rests after a failure).
    pub fn active(&self) -> bool {
        !self.failed
    }

    /// A failure of `symbols` in use. Said once per process, in an `error` event. A damaged file also leaves a note for
    /// the next open to set it aside. The level then rests for the rest of this process; the index works without it.
    pub fn fail(&mut self, sink: &Arc<dyn crate::emit::Sink>, error: &symbols::Error) {
        if error.is_corrupt() {
            mark_damaged(&self.dir, &error.to_string());
        }
        if !std::mem::replace(&mut self.said, true) {
            let next = if error.is_corrupt() {
                "; it is set aside and made again the next time the program starts"
            } else {
                ""
            };
            sink.emit(&event(
                "error",
                json!({"message": format!("{error}{next}. The structure level rests until then"), "fatal": false, "code": true, "kind": "structure"}),
            ));
        }
        self.writer = None;
        self.failed = true;
    }

    /// A content the store would not take (an outline over its limits): left without one, said once.
    fn reject(&mut self, sink: &Arc<dyn crate::emit::Sink>, key: &ContentKey, why: &str) {
        remember(&mut self.rejected, key);
        if !std::mem::replace(&mut self.said_rejected, true) {
            sink.emit(&event(
                "error",
                json!({"message": format!("an outline could not be stored ({why}); that file is left without one"), "fatal": false, "code": true, "kind": "structure"}),
            ));
        }
    }
}

pub(crate) fn remember(set: &mut HashSet<ContentKey>, key: &ContentKey) {
    if set.len() < MOST_REMEMBERED {
        set.insert(key.clone());
    }
}

/// One content to outline (or to describe).
pub(crate) struct Candidate {
    pub(crate) path: String,
    pub(crate) key: ContentKey,
    pub(crate) language: Language,
}

/// What a walk calls for each page.
type PageFn<'a, T> = dyn FnMut(&mut T, &mut Structure, Vec<Candidate>) -> Result<Flow> + 'a;

/// Whether a walk went to its end or was ended.
pub(crate) enum Flow {
    /// The walk went to its end.
    Went,
    /// It was ended, and why.
    Ended(RunEnd),
}

/// What one page of the first walk found.
enum Counted {
    Waiting(u64),
    /// As `Waiting`, and the list of what is still referenced is over what `symbols` takes.
    ListFull(u64),
    Failed(symbols::Error),
}

/// Asks the outlines what they lack among `keys` and, when a collection's list is being made, gives it the keys.
fn count_page(st: &mut Structure, keys: &[ContentKey], listing: bool) -> Counted {
    st.needs_asked += 1;
    let Some(writer) = st.writer.as_mut() else {
        return Counted::Waiting(0);
    };
    let waiting = match writer.needs(keys) {
        Ok(wanted) => wanted.len() as u64,
        Err(e) => return Counted::Failed(e),
    };
    if listing {
        match writer.collect_keep(keys.iter()) {
            Ok(()) => {}
            Err(symbols::Error::Invalid(_)) => return Counted::ListFull(waiting),
            Err(e) => return Counted::Failed(e),
        }
    }
    Counted::Waiting(waiting)
}

/// What a batch ended with.
struct BatchEnd {
    /// It was cut short by a stop or an outline that was cancelled.
    cancelled: bool,
    /// The level failed: the pass is over.
    failed: bool,
}

/// Stores a batch. A batch the store refuses as a whole (`Invalid`: an outline over its limits) is stored one outline
/// at a time, and only the ones it refuses are left without. Any other failure rests the level. `true` when it did.
pub(crate) fn store_batch(
    sink: &Arc<dyn crate::emit::Sink>,
    st: &mut Structure,
    batch: &[(ContentKey, outline::Outline)],
    outlined: &mut u64,
) -> bool {
    let items: Vec<(&ContentKey, &outline::Outline)> = batch.iter().map(|(k, o)| (k, o)).collect();
    let put = match st.writer.as_mut() {
        Some(writer) => writer.put(&items),
        None => return true,
    };
    match put {
        Ok(results) => {
            account(st, batch, &results, outlined);
            false
        }
        Err(symbols::Error::Invalid(_)) => {
            for (key, made) in batch {
                let one = [(key, made)];
                let put = match st.writer.as_mut() {
                    Some(writer) => writer.put(&one),
                    None => return true,
                };
                match put {
                    Ok(results) => {
                        account_one(st, key, results.first(), outlined);
                    }
                    Err(symbols::Error::Invalid(why)) => st.reject(sink, key, &why),
                    Err(e) => {
                        st.fail(sink, &e);
                        return true;
                    }
                }
            }
            false
        }
        Err(e) => {
            st.fail(sink, &e);
            true
        }
    }
}

fn account(
    st: &mut Structure,
    batch: &[(ContentKey, outline::Outline)],
    results: &[symbols::Put],
    outlined: &mut u64,
) {
    for ((key, _), result) in batch.iter().zip(results) {
        account_one(st, key, Some(result), outlined);
    }
}

fn account_one(
    st: &mut Structure,
    key: &ContentKey,
    result: Option<&symbols::Put>,
    outlined: &mut u64,
) {
    match result {
        Some(symbols::Put::Stored) => {
            st.done += 1;
            *outlined += 1;
        }
        Some(symbols::Put::Retry { .. }) => {
            // Not again in this pass (the same bytes in another folder come on another page), and a later pass
            // is wanted: it counts towards giving up.
            remember(&mut st.tried, key);
            st.retry_wanted = true;
        }
        Some(symbols::Put::GaveUp { .. } | symbols::Put::Cancelled) | None => {}
    }
}

/// The candidates of a page that have no outline (and are not given up on, or tried already in this pass).
fn still_needed(
    st: &mut Structure,
    candidates: Vec<Candidate>,
) -> std::result::Result<Vec<Candidate>, symbols::Error> {
    st.needs_asked += 1;
    let Some(writer) = st.writer.as_ref() else {
        return Ok(Vec::new());
    };
    let keys: Vec<ContentKey> = candidates.iter().map(|c| c.key.clone()).collect();
    let wanted = writer.needs(&keys)?;
    let mut wanted = wanted.into_iter().peekable();
    let (tried, rejected) = (&st.tried, &st.rejected);
    Ok(candidates
        .into_iter()
        .enumerate()
        .filter(|(i, c)| {
            let wants = if wanted.peek() == Some(i) {
                wanted.next();
                true
            } else {
                false
            };
            wants && !tried.contains(&c.key) && !rejected.contains(&c.key)
        })
        .map(|(_, c)| c)
        .collect())
}

impl<S: EncoderSource, H: Host> Indexer<S, H> {
    /// Looks at what the pass has to give way to: a stop, backfill switched off, a sync asked for, and a file waiting on
    /// either side (fresh or backlog). `None`: go on.
    pub(crate) fn structure_interrupted(&mut self) -> Result<Option<RunEnd>> {
        if self.shared.stop.is_stopped() {
            return Ok(Some(RunEnd::Stopped));
        }
        if !self.shared.backfill.load(Ordering::SeqCst) {
            return Ok(Some(RunEnd::BackfillOff));
        }
        if self.shared.sync.load(Ordering::SeqCst) || self.has_work()? || self.other_has_work()? {
            return Ok(Some(RunEnd::SyncWanted));
        }
        Ok(None)
    }

    /// One unit of the pass's work, with the governor's leave before it and its cost after it, whatever `f` ends with:
    /// a page of a walk, a chunk of a collection, a batch of outlines. `Err(end)` (inside) when the pass must give way
    /// or the governor said no; `f` was not run then.
    pub(crate) fn governed<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<std::result::Result<T, RunEnd>> {
        match self.ask_structure()? {
            Asked::Go { .. } => {}
            Asked::Restart(_) => return Ok(Err(RunEnd::Restart)),
            Asked::End(end) => return Ok(Err(end)),
        }
        let began = self.host.now();
        let out = f(self);
        let now = self.host.now();
        let wall = now.saturating_sub(began);
        // What the unit cost: the time it took, which is the work of this thread. No tokens: the governor's sizing of
        // encoder batches is left alone.
        let readings = self
            .host
            .readings(self.settings.limits.quiet_when_person_active);
        self.governor.after_batch(
            BatchCost {
                wall,
                process_time: wall,
                tokens: 0,
            },
            &readings,
            now,
        );
        out.map(Ok)
    }

    /// Calls `each` with the candidates of each page of the code index, in path order. The page is fetched as one governed
    /// unit.
    fn structure_walk(&mut self, st: &mut Structure, each: &mut PageFn<'_, Self>) -> Result<Flow> {
        let roots = st.roots.clone();
        self.walk_pages(&roots, st, each)
    }

    /// [`Indexer::structure_walk`] over the folders `roots` says are switched on (any level's: the purpose level has its
    /// own list), passing `state` to `each` along with the candidates. Only files outline reads are candidates; one
    /// content (hash and language) is one candidate per page.
    #[allow(clippy::type_complexity)] // the one callback type of the walk, said once here
    pub(crate) fn walk_pages<T>(
        &mut self,
        roots: &[(String, bool)],
        state: &mut T,
        each: &mut dyn FnMut(&mut Self, &mut T, Vec<Candidate>) -> Result<Flow>,
    ) -> Result<Flow> {
        let mut after = String::new();
        loop {
            let page = match self.governed(|me| me.view.code_files_after(&after, PAGE_FILES))? {
                Ok(page) => page,
                Err(end) => return Ok(Flow::Ended(end)),
            };
            let Some(last) = page.last.clone() else {
                return Ok(Flow::Went);
            };
            after = last;
            // `full` was counted before any row with a bad hash was dropped: such a row must not end the walk.
            let full = page.full;
            let mut seen = HashSet::new();
            let mut candidates = Vec::new();
            for (path, hash) in page.files {
                let Some(language) = language_of(&path) else {
                    continue;
                };
                if !switched_on(roots, &path) {
                    continue;
                }
                let key = key(hash, language);
                if seen.insert(key.clone()) {
                    candidates.push(Candidate {
                        path,
                        key,
                        language,
                    });
                }
            }
            if let Flow::Ended(end) = each(self, state, candidates)? {
                return Ok(Flow::Ended(end));
            }
            if !full {
                return Ok(Flow::Went);
            }
        }
    }

    /// The outline of one candidate, read from the file as it is now; `None` when the file is not the bytes the index
    /// has (it changed since: the next sync deals with it), or can't be read.
    fn structure_outline(&self, c: &Candidate) -> Option<outline::Outline> {
        let limit = self.settings.crawl_limits.max_code_bytes;
        match read::read_file(Path::new(&c.path), limit) {
            Read::Bytes { data, hash, .. } if hash == c.key.hash => {
                let text = engine::cut::decode(&data).ok()?;
                drop(data);
                Some(outline::outline(
                    c.language,
                    &text,
                    &outline::Limits::default(),
                    Some(self.shared.stop.flag()),
                ))
            }
            _ => None,
        }
    }

    fn say_structure(
        &mut self,
        st: &mut Structure,
        finished: bool,
        outlined: u64,
        began: Duration,
    ) {
        let now = self.host.now();
        if !finished
            && st
                .last_said
                .is_some_and(|at| now.saturating_sub(at) < SAY_EVERY)
        {
            return;
        }
        st.last_said = Some(now);
        let ms = u64::try_from(now.saturating_sub(began).as_millis()).unwrap_or(u64::MAX);
        self.sink.emit(&event(
            "structure",
            json!({"done": st.done, "waiting": st.waiting, "outlined": outlined, "complete": finished, "ms": ms, "code": true}),
        ));
    }

    /// One pass of the structure level over the code index. Gives back `Done` when every content has its outline (or was
    /// tried and given up on) or when there was nothing to do, and otherwise the reason it was ended: a stop, a sync or a
    /// file waiting (`SyncWanted`), backfill off, or what the governor said (`Restart`, `GovernorStop`). A governor that
    /// says wait ends it with `Done` and the work left for a later pass.
    ///
    /// The caller has made the code index the active one and let the encoder go. A pass that finds the index as the last
    /// complete one left it is over after two small queries.
    pub fn structure_pass(&mut self, st: &mut Structure) -> Result<RunEnd> {
        st.try_open(&self.sink);
        let Some(stats) = st.writer.as_ref().map(|w| w.stats()) else {
            return Ok(RunEnd::Done);
        };
        let began = self.host.now();
        match stats {
            Ok(stats) => st.done = stats.outlines,
            Err(e) => {
                st.fail(&self.sink, &e);
                return Ok(RunEnd::Done);
            }
        }
        // Has anything changed? The first question, and one governed unit of its own.
        let (contents, files) = match self.governed(|me| me.view.code_mark())? {
            Ok(mark) => mark,
            Err(end) => return Ok(end),
        };
        let start = Mark {
            contents,
            files,
            outlines: st.done,
        };
        if !st.collect_due && st.seen == Some(start) {
            return Ok(RunEnd::Done);
        }
        st.tried.clear();
        st.retry_wanted = false;
        // Whether this pass makes the list of what is still referenced: the first walk of a process (the removal that
        // made dead outlines may have been in a process that ended before it), and whenever something says there are.
        let stale = st
            .writer
            .as_ref()
            .and_then(|w| w.stats().ok())
            .map_or(0, |s| s.stale_outlines);
        let mut listing = !st.too_many && (!st.listed || st.collect_due || stale > 0);
        if listing {
            let cap = st.keep_cap;
            let begun = st.writer.as_mut().map(|w| w.collect_begin_with_limit(cap));
            if let Some(Err(e)) = begun {
                st.fail(&self.sink, &e);
                return Ok(RunEnd::Done);
            }
        }
        // First a count that reads no file: how many contents wait, and (when listing) which are still referenced.
        let mut waiting = 0u64;
        let counted = self.structure_walk(st, &mut |me, st, candidates| {
            let keys: Vec<ContentKey> = candidates.iter().map(|c| c.key.clone()).collect();
            let counted = match me.governed(|_| Ok(count_page(st, &keys, listing)))? {
                Ok(counted) => counted,
                Err(end) => return Ok(Flow::Ended(end)),
            };
            match counted {
                Counted::Waiting(n) => waiting += n,
                Counted::ListFull(n) => {
                    waiting += n;
                    // `symbols` ended the collection itself. Nothing is deleted, and this process does not try again.
                    listing = false;
                    st.too_many = true;
                }
                Counted::Failed(e) => {
                    st.fail(&me.sink, &e);
                    return Ok(Flow::Ended(RunEnd::Done));
                }
            }
            Ok(Flow::Went)
        })?;
        if let Flow::Ended(end) = counted {
            if let Some(writer) = st.writer.as_mut() {
                writer.collect_abandon();
            }
            return Ok(end);
        }
        st.waiting = Some(waiting);
        if listing && let Some(end) = self.structure_collect(st, stale)? {
            return Ok(end);
        }
        if st.too_many && !st.said_full {
            st.said_full = true;
            self.sink.emit(&event(
                "error",
                json!({"message": format!("more than {} contents are searched for classes and methods; what is kept is kept and no more is added", st.keep_cap), "fatal": false, "code": true, "kind": "structure"}),
            ));
        }
        // The level does not grow past what a collection can hold (more than one batch past it: a batch is not cut).
        let mut outlined = 0u64;
        st.at_cap = false;
        if !(st.too_many && st.done >= st.keep_cap as u64) {
            // Then the work, a page at a time.
            let worked = self.structure_walk(st, &mut |me, st, candidates| {
                let todo = match me.governed(|_| Ok(still_needed(st, candidates)))? {
                    Ok(Ok(todo)) => todo,
                    Ok(Err(e)) => {
                        st.fail(&me.sink, &e);
                        return Ok(Flow::Ended(RunEnd::Done));
                    }
                    Err(end) => return Ok(Flow::Ended(end)),
                };
                me.structure_batches(st, todo, &mut outlined, began)
            })?;
            if let Flow::Ended(end) = worked
                && !st.at_cap
            {
                self.say_structure(st, false, outlined, began);
                return Ok(end);
            }
        } else {
            st.at_cap = true;
        }
        if !st.active() {
            return Ok(RunEnd::Done);
        }
        // Every content has been tried: what was skipped (a file that changed since) is for the next sync.
        st.waiting = Some(if st.at_cap { waiting } else { 0 });
        if let Some(Ok(stats)) = st.writer.as_ref().map(|w| w.stats()) {
            st.done = stats.outlines;
        }
        if !st.retry_wanted {
            let mark = Mark {
                outlines: st.done,
                ..start
            };
            write_mark(&st.dir, &st.digest, &mark);
            st.seen = Some(mark);
        }
        self.say_structure(st, true, outlined, began);
        Ok(RunEnd::Done)
    }

    /// Outlines `todo` in batches, each one governed unit, and stores each batch in one commit.
    fn structure_batches(
        &mut self,
        st: &mut Structure,
        todo: Vec<Candidate>,
        outlined: &mut u64,
        pass_began: Duration,
    ) -> Result<Flow> {
        let mut at = 0;
        while at < todo.len() {
            if st.too_many && st.done >= st.keep_cap as u64 {
                st.at_cap = true;
                return Ok(Flow::Ended(RunEnd::Done));
            }
            let before = at;
            let end = match self.governed(|me| me.structure_batch(st, &todo, &mut at, outlined))? {
                Ok(end) => end,
                Err(end) => return Ok(Flow::Ended(end)),
            };
            let tried = (at - before) as u64;
            st.waiting = st.waiting.map(|w| w.saturating_sub(tried));
            self.say_structure(st, false, *outlined, pass_began);
            if end.failed {
                return Ok(Flow::Ended(RunEnd::Done));
            }
            if end.cancelled {
                return Ok(Flow::Ended(if self.shared.stop.is_stopped() {
                    RunEnd::Stopped
                } else {
                    RunEnd::SyncWanted
                }));
            }
        }
        Ok(Flow::Went)
    }

    /// One batch: reads and outlines files from `todo[*at..]` until one of the batch's limits, then stores them in one
    /// commit. The stop flag is looked at between two reads.
    fn structure_batch(
        &mut self,
        st: &mut Structure,
        todo: &[Candidate],
        at: &mut usize,
        outlined: &mut u64,
    ) -> Result<BatchEnd> {
        let began = self.host.now();
        let mut batch: Vec<(ContentKey, outline::Outline)> = Vec::new();
        let mut symbols_in_batch = 0usize;
        let mut cancelled = false;
        while *at < todo.len()
            && batch.len() < BATCH_FILES
            && symbols_in_batch < BATCH_SYMBOLS
            && self.host.now().saturating_sub(began) < BATCH_TIME
        {
            if self.shared.stop.flag().load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            let candidate = &todo[*at];
            *at += 1;
            let Some(made) = self.structure_outline(candidate) else {
                remember(&mut st.tried, &candidate.key);
                continue;
            };
            // The governor counts finished files to tell a restart that makes progress from one that doesn't.
            self.governor.file_finished();
            symbols_in_batch += made.symbols.len();
            cancelled = made.why == Some(outline::Incomplete::Cancelled);
            batch.push((candidate.key.clone(), made));
            if cancelled {
                break;
            }
        }
        let failed = !batch.is_empty() && store_batch(&self.sink, st, &batch, outlined);
        Ok(BatchEnd { cancelled, failed })
    }

    /// Takes out the outlines of contents no file in a switched-on folder has any more (and of older outline versions),
    /// when something says there may be some: contents were removed, an outline version is old, or there are more
    /// outlines than contents referenced. The list of what to keep was made by the count that came before; the
    /// collection runs a chunk at a time, each one governed, and gives way between chunks (what was taken stays taken).
    /// `Some(end)` when the pass is over.
    fn structure_collect(&mut self, st: &mut Structure, stale: u64) -> Result<Option<RunEnd>> {
        st.listed = true;
        let Some(writer) = st.writer.as_mut() else {
            return Ok(Some(RunEnd::Done));
        };
        let listed = writer.collect_listed().unwrap_or(0);
        let due = st.collect_due || stale > 0 || st.done > listed;
        if !due {
            writer.collect_abandon();
            return Ok(None);
        }
        loop {
            let step = match self
                .governed(|_| Ok(st.writer.as_mut().map(symbols::Writer::collect_step)))?
            {
                Ok(step) => step,
                Err(end) => {
                    if let Some(writer) = st.writer.as_mut() {
                        writer.collect_abandon();
                    }
                    return Ok(Some(end));
                }
            };
            match step {
                Some(Ok(CollectStep::More)) => {}
                Some(Ok(CollectStep::Done(report))) => {
                    st.collect_due = false;
                    if let Some(Ok(stats)) = st.writer.as_ref().map(|w| w.stats()) {
                        st.done = stats.outlines;
                    }
                    if report.outlines + report.failures > 0 {
                        self.sink.emit(&event(
                            "structure_collected",
                            json!({"outlines": report.outlines, "symbols": report.symbols, "code": true}),
                        ));
                    }
                    return Ok(None);
                }
                Some(Err(e)) => {
                    if let Some(writer) = st.writer.as_mut() {
                        writer.collect_abandon();
                    }
                    st.fail(&self.sink, &e);
                    return Ok(Some(RunEnd::Done));
                }
                None => return Ok(Some(RunEnd::Done)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report
    use super::*;
    use crate::emit::{Recorder, Sink};
    use outline::{Incomplete, Kind, Outline, Symbol};

    fn open(dir: &Path) -> (Structure, Arc<Recorder>, Arc<dyn Sink>) {
        let mut config = crawl::Config::default();
        let mut folder = crawl::CodeFolder::new(dir.join("code"));
        folder.enhance.structure = true;
        config.code.push(folder);
        let recorder = Arc::new(Recorder::default());
        let sink: Arc<dyn Sink> = recorder.clone();
        let st = Structure::open(&dir.join("index"), &config, &sink).unwrap();
        (st, recorder, sink)
    }

    fn key_of(n: u8) -> ContentKey {
        key([n; 32], Language::Rust)
    }

    fn candidate(n: u8) -> Candidate {
        Candidate {
            path: format!("/code/{n}.rs"),
            key: key_of(n),
            language: Language::Rust,
        }
    }

    fn timed_out() -> Outline {
        Outline {
            why: Some(Incomplete::ParseTimeout),
            lines: 10,
            ..Outline::default()
        }
    }

    fn whole(name: &str) -> Outline {
        Outline {
            symbols: vec![Symbol {
                kind: Kind::Class,
                name: name.into(),
                qualified_name: name.into(),
                parent: None,
                signature: format!("class {name}"),
                bases: vec![],
                attributes: vec![],
                modifiers: vec![],
                doc: String::new(),
                first_line: 1,
                last_line: 3,
                body_first_line: None,
            }],
            complete: true,
            lines: 3,
            ..Outline::default()
        }
    }

    #[test]
    fn a_timeout_is_not_tried_twice_in_one_pass_and_is_given_up_on_at_the_third_try() {
        let dir = tempfile::tempdir().unwrap();
        let (mut st, _recorder, sink) = open(dir.path());
        let batch = vec![(key_of(1), timed_out())];
        let mut outlined = 0;
        for tries in 1..=symbols::MAX_TRIES {
            st.tried.clear();
            st.retry_wanted = false;
            let wanted = still_needed(&mut st, vec![candidate(1)]).unwrap();
            assert_eq!(wanted.len(), 1, "a pass asks for it (try {tries})");
            assert!(!store_batch(&sink, &mut st, &batch, &mut outlined));
            if tries < symbols::MAX_TRIES {
                assert!(st.retry_wanted, "a later pass is wanted (try {tries})");
                // The same bytes on another page of the same pass are not tried again.
                let again = still_needed(&mut st, vec![candidate(1)]).unwrap();
                assert!(again.is_empty(), "not twice in a pass (try {tries})");
            } else {
                assert!(!st.retry_wanted, "given up on at the third try");
                st.tried.clear();
                assert!(
                    still_needed(&mut st, vec![candidate(1)])
                        .unwrap()
                        .is_empty(),
                    "given up on: not asked for again"
                );
            }
        }
        assert_eq!(outlined, 0);
    }

    #[test]
    fn a_batch_the_store_refuses_as_a_whole_is_stored_without_the_one_it_refuses_and_said_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut st, recorder, sink) = open(dir.path());
        let mut bad = whole("Bad");
        // More import text than the store takes: `symbols` refuses the whole batch for it.
        bad.imports = vec!["x".repeat(190); symbols::MAX_IMPORT_BYTES / 190 + 10];
        let batch = vec![
            (key_of(1), whole("One")),
            (key_of(2), bad),
            (key_of(3), whole("Three")),
        ];
        let mut outlined = 0;
        assert!(!store_batch(&sink, &mut st, &batch, &mut outlined));
        assert_eq!(outlined, 2, "the others were stored");
        assert!(st.active());
        assert!(st.rejected.contains(&key_of(2)));
        let errors = recorder.named("error");
        assert_eq!(errors.len(), 1, "{errors:?}");
        st.reject(&sink, &key_of(2), "again");
        assert_eq!(recorder.named("error").len(), 1, "said once");
        assert!(
            still_needed(&mut st, vec![candidate(2)])
                .unwrap()
                .is_empty(),
            "not asked for again"
        );
    }
}
