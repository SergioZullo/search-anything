//! Indexing in two stages. The files waiting in the index are read, told apart by hash and cut, and their words are
//! committed: the files are found by what they say. Then the stretches that still owe a vector are encoded, and the
//! vectors are committed.
//!
//! ```text
//!  1. WORDS (no model)
//!  pending files ─► reader thread ─► (2 ready) ─► this thread: known? ─ yes ─► link the file. Done.
//!                   open, check,                                │ no
//!                   read, BLAKE3                                ▼
//!                                              cut ─► commit: contents, stretches (no vector yet), their words
//!                                                           and links, one transaction; the stretches that are
//!                                                           meant to have a vector are listed as owed
//!  2. MEANING (`meaning.rs`)
//!  owed stretches, read back from the index ─► encoder (the governor is asked before EVERY batch)
//!                                                  ─► commit: the vectors of whole contents, one transaction
//! ```
//!
//! Breadth first: the words stage runs over every pending file before the meaning stage starts, and a file that
//! turns up while the meaning stage is at work goes through the words stage first. A fresh file (a person just changed
//! it) goes through both stages ahead of the rest.
//!
//! Files are taken in the order the index lists them (`Writer::pending`), so of two copies the same one is always read
//! first and gives the title. A commit of either stage is made at least every `commit_stretches` stretches or
//! `commit_every`; a file's words are in one commit or in none, and a content's vectors are in one commit or in none: a
//! process killed at any moment leaves an index that the next one carries on from, and that ends up the same as if
//! nothing had happened.
//!
//! The encoder is opened late: the first time the governor says Go to a stretch that needs it, in the meaning stage. A
//! run in which every file is known, empty or left out, or in which only the words stage runs, never loads the model.

use crate::docworker;
use crate::emit::{Sink, event};
use crate::encoder::{Encoder, EncoderSource};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::identity::Side;
use crate::index_view::IndexView;
use crate::meaning::Meaning;
use crate::read::{self, Read};
use crate::stretch::{self, Piece, Prepared};
use crawl::Plan;
use engine::kinds::FileKind;
use governor::{Decision, Governor, Waited, Why, Work};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::time::Duration;
use store::{
    Batch, ContentKey, FileInfo, FileOutcome, NewContent, NewStretch, Outcome, State, Writer,
};

/// Files handed to the reader thread and not yet taken back: the first queue of the picture above (4 waiting, 1 being
/// read, 2 ready).
const IN_FLIGHT: usize = 7;
/// Files read ahead and waiting for this thread (the "2 ready" of ARCHITECTURE.md).
const READY: usize = 2;
/// Files looked up in the index at a time.
const PAGE: usize = 256;
/// Files read and cut between two questions to the governor: the words stage's batch. Small enough that a "not now" is
/// heard within a fraction of a second at the speed files are read.
const WORDS_BATCH_FILES: usize = 64;
/// Files one commit of words takes at most (`store::MAX_BATCH_FILES` is 10,000: this keeps a commit short, so that what
/// has been read is searchable soon after).
const MAX_GROUP_FILES: usize = 1000;
/// Contents whose meaning is wanted first (they came from a fresh file) that are remembered at once.
pub const MAX_MEANING_FRESH: usize = 10_000;
/// How many times a file that keeps changing while it is read is tried.
const TRIES: u32 = 3;
/// Biggest text file read. Past it: left out and said so. (The crawl has no limit for text; a file this big is data.)
pub const HARD_TEXT_LIMIT: u64 = 16 << 20;
/// How often the disk-full pause looks again.
/// A rest the structure level takes is slept in slices this long, so that a sync or a fresh file is seen within it.
const REST_SLICE: Duration = Duration::from_millis(500);
const DISK_FULL_PAUSE: Duration = Duration::from_secs(5);

/// What decides how a run goes.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The governor's limits.
    pub limits: governor::Limits,
    /// Sizes of files.
    pub crawl_limits: crawl::Limits,
    /// How code is cut.
    pub cut: engine::cut::Options,
    /// The person's home folder.
    pub home: String,
    /// A commit is made at least every this many stretches.
    pub commit_stretches: usize,
    /// ... or this often.
    pub commit_every: Duration,
    /// Waiting longer than this with the model loaded ends the process, so a fresh one waits without it.
    pub wait_with_model: Duration,
    /// The process was started by a restart.
    pub restarted: bool,
    /// How a file is read. `read::read_file`, except in a test that needs a file to change under the reader.
    pub reader: fn(&std::path::Path, u64) -> Read,
    /// How a file of a type that has a reader is looked at before its worker reads it: `read::hash_file`, which hashes it
    /// without holding it. A test that needs the file to change between the look and the worker replaces it.
    pub streamer: fn(&std::path::Path, u64) -> Read,
    /// How the document types that have a reader are read: in a worker process of its own (`docworker`).
    pub docs: docworker::Config,
    /// Called with the writer just before each commit of words. Nothing, except in a test that needs the index to change
    /// between the look at what is known and the commit.
    pub before_commit: fn(&mut Writer),
    /// The same just before each commit of vectors: a test that needs the index to change between the encoder's batches
    /// and the commit.
    pub before_vectors: fn(&mut Writer),
}

impl Settings {
    /// The settings of the brief: 1,024 stretches or 5 seconds, 30 seconds of waiting.
    pub fn new(limits: governor::Limits, crawl_limits: crawl::Limits, home: String) -> Settings {
        let cut = engine::cut::Options {
            max_code_bytes: usize::try_from(crawl_limits.max_code_bytes).unwrap_or(usize::MAX),
            ..engine::cut::Options::default()
        };
        Settings {
            limits,
            crawl_limits,
            cut,
            home,
            commit_stretches: 1024,
            commit_every: Duration::from_secs(5),
            wait_with_model: Duration::from_secs(30),
            restarted: false,
            reader: read::read_file,
            streamer: read::hash_file,
            docs: docworker::Config::this_program(),
            before_commit: |_| {},
            before_vectors: |_| {},
        }
    }
}

/// What the process was told while it works.
#[derive(Default)]
pub struct Shared {
    /// Stop as soon as the open file is done.
    pub stop: governor::StopSignal,
    /// Backlog work (files not just changed) may go on.
    pub backfill: AtomicBool,
    /// A sync was asked for.
    pub sync: AtomicBool,
}

/// How a run of indexing ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// Nothing is left to read.
    Done,
    /// Told to stop.
    Stopped,
    /// A sync was asked for: do it, then go on.
    SyncWanted,
    /// Backfill was switched off and only that was left.
    BackfillOff,
    /// Over the memory limit: this process ends and a fresh one goes on.
    Restart,
    /// Waited longer than allowed with the model loaded: this process ends and a fresh one waits without it.
    WaitedLong,
    /// The governor says not to go on and not to start another process either.
    GovernorStop(String),
}

/// What a run cost, for the summary and the one-shot `index`.
#[derive(Debug, Clone, Default)]
pub struct RunStats {
    /// Files finished by state.
    pub states: HashMap<String, usize>,
    /// Files that were copies of a content already read.
    pub duplicates: usize,
    /// Encoder batches.
    pub batches: usize,
    /// Stretches sent through the encoder.
    pub encoded: usize,
    /// Tokens the encoder saw.
    pub tokens: usize,
    /// Time the encoder was working.
    pub busy: Duration,
    /// Whether the model was loaded at all.
    pub model_loaded: bool,
    /// Commits made, of words and of vectors.
    pub commits: usize,
    /// Contents whose vectors were committed (the meaning stage's finished files).
    pub paid: usize,
}

struct PieceState {
    first: u32,
    last: u32,
    text: String,
    /// The stretch is meant to have a vector, which the meaning stage makes.
    owed: bool,
}

/// A content read in this group, to be committed with its words.
struct Slot {
    key: ContentKey,
    title: String,
    pieces: Vec<PieceState>,
}

enum What {
    /// The file reads as this content.
    Link { key: ContentKey },
    /// The file has no content.
    Mark { state: State, detail: String },
}

struct Entry {
    path: String,
    kind: FileKind,
    fresh: bool,
    what: What,
    note: String,
    detail: Option<String>,
    /// Size and modification time as read, for the store to check at the commit.
    stamp: Option<(u64, i64)>,
}

/// What has been read and not yet committed: one commit's worth, at most `Settings::commit_stretches` stretches,
/// `MAX_GROUP_FILES` files and `Settings::commit_every` old.
#[derive(Default)]
pub(crate) struct Group {
    slots: Vec<Slot>,
    keys: HashMap<ContentKey, usize>,
    entries: Vec<Entry>,
    /// Stretches in the slots.
    stretches: usize,
    since: Option<Duration>,
}

impl Group {
    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.slots.is_empty()
    }
}

/// Contents whose meaning goes first because a person just changed the file they came from. At most
/// `MAX_MEANING_FRESH`.
#[derive(Default)]
pub(crate) struct MeaningFresh {
    pub(crate) list: VecDeque<i64>,
    pub(crate) set: HashSet<i64>,
}

/// What of a file is at hand when it is cut: its bytes, or (for a type with a reader) what is known of the file, which a
/// worker reads.
enum Payload {
    Bytes(Vec<u8>),
    File(read::Stamp),
}

/// A file taken back from the reader.
struct Back {
    info: FileInfo,
    read: Read,
}

/// What belongs to one of the two indexes: kept aside while the other is the one being worked on.
pub struct SideState {
    /// Which index.
    pub side: Side,
    /// Its writer.
    pub writer: Writer,
    /// Its read-only view.
    pub view: IndexView,
    /// Its folders.
    pub plan: Plan,
    fresh: Vec<String>,
    fresh_set: HashSet<String>,
    parked: HashSet<String>,
    pass: (usize, usize),
    meaning_fresh: MeaningFresh,
}

/// The indexer. `S` makes the encoder when it is first needed, `H` is the computer.
pub struct Indexer<S: EncoderSource, H: Host> {
    /// The index.
    pub writer: Writer,
    /// A second, read-only look at it.
    pub view: IndexView,
    /// The folders.
    pub plan: Plan,
    /// How it goes.
    pub settings: Settings,
    /// Which index the fields above belong to now.
    pub side: Side,
    /// The other index, when there is one.
    pub spare: Option<SideState>,
    /// When it may work.
    pub governor: Governor,
    /// The computer.
    pub host: H,
    /// Where encoders come from.
    pub source: S,
    pub(crate) encoder: Option<S::Enc>,
    /// Where events go.
    pub sink: Arc<dyn Sink>,
    /// What the process was told.
    pub shared: Arc<Shared>,
    /// Paths to read first (just changed), in order.
    pub fresh: Vec<String>,
    fresh_set: HashSet<String>,
    pub(crate) meaning_fresh: MeaningFresh,
    /// Every file is fresh (`index`: the person asked for all of it, so no list of paths is kept).
    pub all_fresh: bool,
    /// Paths given up on for this run (a document the machine kept the reader from, a file that kept changing): they
    /// stay pending and are tried again after the next sync. At most one per file the index lists, and cleared by
    /// `sync_done`.
    parked: HashSet<String>,
    /// What the runs so far cost.
    pub stats: RunStats,
    /// Files done and files in the pass, across runs (a sync between runs must not start a bar over).
    pub pass: (usize, usize),
    waited_with_model: Duration,
    pub(crate) last_commit: Duration,
    /// The last exact count of contents waiting for their vectors: when it was taken, what it was, and how many contents
    /// had been paid by then (`meaning.rs`). The count reads every debt, so it is not taken after every payment.
    pub(crate) waiting_seen: Option<(Duration, u64, u64)>,
    held_said: Option<Why>,
    /// Files handed out in this run and not finished.
    handed: HashSet<String>,
    /// Set while a file that was read is turned into an entry.
    stamp_now: Option<(u64, i64)>,
    /// Times a file was given back to the reader in this run (it changed, or its content was gone at the commit).
    tries: HashMap<String, u32>,
    /// Paths the store left pending at the last commit: to be read again.
    again: Vec<String>,
}

/// Whether a side has a fresh file that can be read now: one the index still lists as waiting and that was not given up
/// on. A path the index no longer has, or has finished, is taken out of the lists. At most the number of fresh paths
/// (a `changed` is capped at `service::MAX_CHANGED`) are looked up, and the look stops at the first that can run.
fn runnable_fresh(
    writer: &Writer,
    fresh: &mut Vec<String>,
    set: &mut HashSet<String>,
    parked: &HashSet<String>,
) -> Result<bool> {
    let mut gone = Vec::new();
    let mut runnable = false;
    for path in set.iter() {
        if parked.contains(path) {
            continue;
        }
        match writer.file(path)? {
            Some(info) if info.state == State::Pending => {
                runnable = true;
                break;
            }
            _ => gone.push(path.clone()),
        }
    }
    if !gone.is_empty() {
        for path in &gone {
            set.remove(path);
        }
        fresh.retain(|p| set.contains(p));
    }
    Ok(runnable)
}

/// Whether the contents whose meaning goes first still owe it: the ones that don't are dropped from the front of the list.
fn meaning_fresh_pending(writer: &Writer, fresh: &mut MeaningFresh) -> Result<bool> {
    while let Some(&id) = fresh.list.front() {
        if writer.owes(id)? {
            return Ok(true);
        }
        fresh.list.pop_front();
        fresh.set.remove(&id);
    }
    Ok(false)
}

fn kind_of(name: &str) -> Option<FileKind> {
    match name {
        "code" => Some(FileKind::Code),
        "doc" => Some(FileKind::Doc),
        "pdf" => Some(FileKind::Pdf),
        _ => None,
    }
}

impl<S: EncoderSource, H: Host> Indexer<S, H> {
    /// An indexer for an index that is open.
    #[allow(clippy::too_many_arguments)] // the parts of the process, handed over once
    pub fn new(
        writer: Writer,
        view: IndexView,
        plan: Plan,
        settings: Settings,
        mut host: H,
        source: S,
        sink: Arc<dyn Sink>,
        shared: Arc<Shared>,
    ) -> Indexer<S, H> {
        let limits = settings.limits;
        let perf_cores = host.perf_cores();
        let governor = if settings.restarted {
            Governor::restarted_with_perf_cores(limits, perf_cores)
        } else {
            Governor::with_perf_cores(limits, perf_cores)
        };
        Indexer {
            writer,
            view,
            plan,
            side: Side::Main,
            spare: None,
            settings,
            governor,
            host,
            source,
            encoder: None,
            sink,
            shared,
            fresh: Vec::new(),
            fresh_set: HashSet::new(),
            meaning_fresh: MeaningFresh::default(),
            all_fresh: false,
            parked: HashSet::new(),
            stats: RunStats::default(),
            pass: (0, 0),
            waited_with_model: Duration::ZERO,
            last_commit: Duration::ZERO,
            waiting_seen: None,
            held_said: None,
            handed: HashSet::new(),
            stamp_now: None,
            tries: HashMap::new(),
            again: Vec::new(),
        }
    }

    /// Makes `side` the index the indexer works on, putting the other aside. One encoder and one governor serve both.
    pub fn activate(&mut self, side: Side) {
        if self.side == side {
            return;
        }
        let Some(other) = self.spare.as_mut() else {
            return;
        };
        std::mem::swap(&mut self.writer, &mut other.writer);
        std::mem::swap(&mut self.view, &mut other.view);
        std::mem::swap(&mut self.plan, &mut other.plan);
        std::mem::swap(&mut self.fresh, &mut other.fresh);
        std::mem::swap(&mut self.fresh_set, &mut other.fresh_set);
        std::mem::swap(&mut self.parked, &mut other.parked);
        std::mem::swap(&mut self.pass, &mut other.pass);
        std::mem::swap(&mut self.meaning_fresh, &mut other.meaning_fresh);
        std::mem::swap(&mut self.side, &mut other.side);
    }

    /// Adds the second index.
    pub fn add_side(&mut self, side: Side, writer: Writer, view: IndexView, plan: Plan) {
        self.spare = Some(SideState {
            side,
            writer,
            view,
            plan,
            fresh: Vec::new(),
            fresh_set: HashSet::new(),
            parked: HashSet::new(),
            pass: (0, 0),
            meaning_fresh: MeaningFresh::default(),
        });
    }

    /// The sides this indexer has, main first.
    pub fn sides(&self) -> Vec<Side> {
        let mut sides = vec![self.side];
        if let Some(other) = &self.spare {
            sides.push(other.side);
        }
        sides.sort();
        sides
    }

    /// Whether the model is in memory now.
    pub fn model_loaded(&self) -> bool {
        self.encoder.is_some()
    }

    /// Lets go of the model (and the memory it holds).
    pub fn drop_model(&mut self) {
        self.encoder = None;
    }

    /// Paths to read before the rest (a person just changed them).
    /// A sync was made: the files left for the next one are tried again.
    pub fn sync_done(&mut self) {
        self.parked.clear();
    }

    /// Whether this side has files a person just changed that can be read now: waiting, and not given up on in this
    /// sync. Paths that left (deleted, finished) are forgotten on the way.
    pub fn has_fresh_words(&mut self) -> Result<bool> {
        runnable_fresh(
            &self.writer,
            &mut self.fresh,
            &mut self.fresh_set,
            &self.parked,
        )
    }

    /// Whether this side has fresh work of either stage: such a file waiting to be read, or a content from one that
    /// still owes its vectors.
    pub fn has_fresh(&mut self) -> Result<bool> {
        Ok(
            self.has_fresh_words()?
                || meaning_fresh_pending(&self.writer, &mut self.meaning_fresh)?,
        )
    }

    /// Whether the other side has such work. Only fresh files that can run count: a path that will never be read (deleted
    /// or moved before its turn, or given up on) must not make a run give way to a side that has nothing to run.
    pub fn other_has_fresh(&mut self) -> Result<bool> {
        match self.spare.as_mut() {
            Some(other) => {
                Ok(runnable_fresh(
                    &other.writer,
                    &mut other.fresh,
                    &mut other.fresh_set,
                    &other.parked,
                )? || meaning_fresh_pending(&other.writer, &mut other.meaning_fresh)?)
            }
            None => Ok(false),
        }
    }

    /// Whether the other side has anything waiting: a file to be read, fresh or not (not the ones given up on in this
    /// sync), or a content that owes its vectors.
    pub fn other_has_work(&self) -> Result<bool> {
        match self.spare.as_ref() {
            Some(other) => {
                let page = other
                    .writer
                    .pending(other.parked.len().saturating_add(1), None)?;
                Ok(page.iter().any(|f| !other.parked.contains(&f.path))
                    || other.writer.has_owed()?)
            }
            None => Ok(false),
        }
    }

    /// Files that moved: a fresh one is fresh under its new path (the old one is no more).
    pub fn paths_moved(&mut self, moves: &[(String, String)]) {
        let renamed: HashMap<&str, &str> = moves
            .iter()
            .filter(|(from, _)| self.fresh_set.contains(from))
            .map(|(from, to)| (from.as_str(), to.as_str()))
            .collect();
        if renamed.is_empty() {
            return;
        }
        let mut now = HashSet::new();
        let mut list = Vec::with_capacity(self.fresh.len());
        for path in std::mem::take(&mut self.fresh) {
            let path = renamed
                .get(path.as_str())
                .map_or(path, |to| (*to).to_owned());
            if now.insert(path.clone()) {
                list.push(path);
            }
        }
        self.fresh = list;
        self.fresh_set = now;
    }

    fn is_fresh(&self, path: &str) -> bool {
        self.all_fresh || self.fresh_set.contains(path)
    }

    /// Nothing fresh is left pending: forget the list (it only grows otherwise).
    fn forget_fresh(&mut self) {
        self.fresh.clear();
        self.fresh_set.clear();
    }

    /// Paths the next run reads first.
    pub fn mark_fresh(&mut self, paths: impl IntoIterator<Item = String>) {
        for path in paths {
            if self.fresh_set.insert(path.clone()) {
                self.fresh.push(path);
            }
        }
    }

    pub(crate) fn say(&self, name: &str, fields: Value) {
        self.sink.emit(&event(name, fields));
    }

    fn limit_for(&self, kind: FileKind, path: &str) -> u64 {
        let l = &self.settings.crawl_limits;
        match kind {
            FileKind::Code if engine::kinds::extension_of(path) == "ipynb" => l.max_notebook_bytes,
            FileKind::Code => l.max_code_bytes,
            // A file with a reader is not held: a deck of hundreds of MB is read by its worker, up to the reader's own
            // ceiling (`docworker::file_limit`).
            _ if stretch::needs_reader(kind, path) => l
                .max_text_bytes
                .unwrap_or(u64::MAX)
                .min(docworker::file_limit(&engine::kinds::extension_of(path))),
            _ => l
                .max_text_bytes
                .unwrap_or(HARD_TEXT_LIMIT)
                .min(HARD_TEXT_LIMIT),
        }
    }

    /// Whether any file other than the ones given up on this run is waiting to be read.
    pub fn has_pending(&self) -> Result<bool> {
        let page = self
            .writer
            .pending(self.parked.len().saturating_add(1), None)?;
        Ok(page.iter().any(|f| !self.parked.contains(&f.path)))
    }

    /// Whether anything waits in this index: a file to be read (other than the ones given up on this run), or a content
    /// whose vectors are still to be made. A folder is done when this is false.
    pub fn has_work(&self) -> Result<bool> {
        Ok(self.has_pending()? || self.writer.has_owed()?)
    }

    /// Whether the words stage has something it may do now: files waiting, all of them with backfill on, only the fresh
    /// ones without it.
    pub(crate) fn words_runnable(&mut self) -> Result<bool> {
        if self.shared.backfill.load(Ordering::SeqCst) {
            self.has_pending()
        } else {
            self.has_fresh_words()
        }
    }

    /// Reads and cuts every file that waits and commits their words, then encodes what is owed and commits the vectors,
    /// until nothing is left or something says to stop. A file that turns up meanwhile is read before more is encoded.
    pub fn run(&mut self) -> Result<RunEnd> {
        self.handed.clear();
        self.fresh.retain(|p| self.fresh_set.contains(p));
        self.tries.clear();
        self.again.clear();
        // The meaning stage gave way to files that turned up: if the words stage then gets nowhere with them (nothing
        // finished, nothing committed), the run ends rather than go back and forth.
        let mut came_back_for_words = false;
        let end = loop {
            let before = (
                self.stats.commits,
                self.stats.states.values().sum::<usize>(),
            );
            let words = self.words_stage()?;
            let after = (
                self.stats.commits,
                self.stats.states.values().sum::<usize>(),
            );
            if !matches!(words, RunEnd::Done | RunEnd::BackfillOff)
                || !self.source.available()
                || (came_back_for_words && before == after)
            {
                break words;
            }
            let backfill = self.shared.backfill.load(Ordering::SeqCst);
            match self.meaning_stage(!backfill)? {
                Meaning::MoreWords => came_back_for_words = true,
                Meaning::Done => {
                    let backlog_left = !self.shared.backfill.load(Ordering::SeqCst)
                        && (self.has_pending()? || self.writer.has_owed()?);
                    break if backlog_left {
                        RunEnd::BackfillOff
                    } else {
                        RunEnd::Done
                    };
                }
                Meaning::End(end) => break end,
            }
        };
        // A run that ends because the queue is empty, or because only backlog is left, has read every fresh file
        // that was pending.
        if matches!(end, RunEnd::Done | RunEnd::BackfillOff) {
            self.forget_fresh();
        }
        Ok(end)
    }

    /// The words stage: every file that waits is read, cut and committed, until none is left or something says to stop.
    fn words_stage(&mut self) -> Result<RunEnd> {
        let reader = self.settings.reader;
        let streamer = self.settings.streamer;
        std::thread::scope(|scope| -> Result<RunEnd> {
            let (job_tx, job_rx) = mpsc::sync_channel::<(FileInfo, u64)>(IN_FLIGHT);
            let (back_tx, back_rx) = mpsc::sync_channel::<Back>(READY);
            scope.spawn(move || {
                // Our own thread works at background priority. An error means the system refused; the thread goes on
                // at the normal one (the main thread said so once).
                let _ = governor::lower_priority(governor::Scope::Thread);
                for (info, limit) in job_rx {
                    // A file with a reader is hashed, not read: its worker is given the open file.
                    let streamed = kind_of(&info.kind)
                        .is_some_and(|kind| stretch::needs_reader(kind, &info.path));
                    let read = if streamed {
                        streamer(std::path::Path::new(&info.path), limit)
                    } else {
                        reader(std::path::Path::new(&info.path), limit)
                    };
                    if back_tx.send(Back { info, read }).is_err() {
                        break;
                    }
                }
            });
            self.drive(job_tx, back_rx)
        })
    }

    fn drive(
        &mut self,
        job_tx: mpsc::SyncSender<(FileInfo, u64)>,
        back_rx: mpsc::Receiver<Back>,
    ) -> Result<RunEnd> {
        let mut group = Group::default();
        let mut ahead: VecDeque<FileInfo> = VecDeque::new();
        let mut retry: VecDeque<FileInfo> = VecDeque::new();
        let mut in_flight = 0usize;
        let mut exhausted = false;
        let mut fresh_next = 0usize;
        // Files that may still be handed to the reader before the governor is asked again.
        let mut budget = 0usize;
        let mut budget_work = Work::Backlog;
        let began = self.host.now();
        self.last_commit = began;
        loop {
            if self.shared.stop.is_stopped() {
                self.commit_words(&mut group)?;
                return Ok(RunEnd::Stopped);
            }
            // A sync waits for a moment between two commits, and for the run to have had a little time.
            if self.shared.sync.load(Ordering::SeqCst)
                && group.is_empty()
                && self.host.now().saturating_sub(began) >= Duration::from_secs(2)
            {
                return Ok(RunEnd::SyncWanted);
            }
            // Fresh files on the other side don't wait for this side's backlog: the run gives way between two
            // commits, once it is working on backlog. A fresh file there waits for one commit interval at most.
            if group.is_empty()
                && fresh_next >= self.fresh.len()
                && ahead.front().is_none_or(|f| !self.is_fresh(&f.path))
                && self.other_has_fresh()?
            {
                return Ok(RunEnd::SyncWanted);
            }
            if ahead.is_empty() && !exhausted {
                self.refill(&mut ahead, &mut fresh_next)?;
                if ahead.is_empty() {
                    exhausted = true;
                }
            }
            for path in std::mem::take(&mut self.again) {
                let n = self.tries.entry(path.clone()).or_default();
                *n += 1;
                if *n >= TRIES {
                    self.park(
                        &path,
                        "changed while it was being indexed; left for the next sync",
                    );
                } else if let Some(info) = self.writer.file(&path)? {
                    self.handed.insert(path);
                    retry.push_back(info);
                }
            }
            if exhausted && ahead.is_empty() && !retry.is_empty() {
                // The files that changed while they were read, once more.
                ahead.extend(retry.drain(..));
            }
            if !self.shared.backfill.load(Ordering::SeqCst)
                && in_flight == 0
                && ahead.front().is_some_and(|f| !self.is_fresh(&f.path))
            {
                self.commit_words(&mut group)?;
                return Ok(RunEnd::BackfillOff);
            }
            while in_flight < IN_FLIGHT {
                let Some(next) = ahead.front() else { break };
                let work = if self.is_fresh(&next.path) {
                    Work::Fresh
                } else {
                    Work::Backlog
                };
                // A leave given for a fresh file doesn't cover the backlog behind it: the gates it passed may be shut
                // to the backlog.
                if budget == 0 || (work == Work::Backlog && budget_work == Work::Fresh) {
                    // The governor's leave for the next files to be read and cut. What has been read is committed
                    // first if it has to wait for the answer.
                    match self.ask_stage(work, Stage::Words, Some(&mut group))? {
                        Asked::Go { .. } => {
                            budget = WORDS_BATCH_FILES;
                            budget_work = work;
                        }
                        Asked::Restart(_) => {
                            self.commit_words(&mut group)?;
                            return Ok(RunEnd::Restart);
                        }
                        Asked::End(end) => {
                            self.commit_words(&mut group)?;
                            return Ok(end);
                        }
                    }
                }
                let Some(info) = ahead.pop_front() else { break };
                let kind = kind_of(&info.kind).unwrap_or(FileKind::Doc);
                let limit = self.limit_for(kind, &info.path);
                match job_tx.try_send((info, limit)) {
                    Ok(()) => {
                        in_flight += 1;
                        budget -= 1;
                    }
                    Err(TrySendError::Full((info, _))) => {
                        ahead.push_front(info);
                        break;
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        return Err(Error::Encoder("the reader thread ended".into()));
                    }
                }
            }
            if in_flight == 0 && ahead.is_empty() && retry.is_empty() && exhausted {
                self.commit_words(&mut group)?;
                if self.again.is_empty() {
                    return Ok(RunEnd::Done);
                }
                continue;
            }
            if in_flight > 0 {
                match back_rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(back) => {
                        in_flight -= 1;
                        match back.read {
                            Read::Changed | Read::Transient(_) => {
                                let why = match &back.read {
                                    Read::Transient(why) => {
                                        format!("{why}; left for the next sync")
                                    }
                                    _ => "changed while it was being read; left for the next sync"
                                        .to_owned(),
                                };
                                let path = back.info.path.clone();
                                let n = self.tries.entry(path.clone()).or_default();
                                *n += 1;
                                if *n < TRIES {
                                    retry.push_back(back.info);
                                } else {
                                    self.park(&path, &why);
                                }
                            }
                            read => self.take_file(&mut group, back.info, read)?,
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(Error::Encoder("the reader thread ended".into()));
                    }
                }
            }
            let late = group
                .since
                .is_some_and(|s| self.host.now().saturating_sub(s) >= self.settings.commit_every);
            if !group.is_empty()
                && (group.stretches >= self.settings.commit_stretches
                    || group.entries.len() >= MAX_GROUP_FILES
                    || late)
            {
                self.commit_words(&mut group)?;
            }
        }
    }

    fn park(&mut self, path: &str, why: &str) {
        self.parked.insert(path.to_owned());
        self.handed.remove(path);
        self.say(
            "file",
            json!({"path": path, "state": "pending", "note": why, "done": self.pass.0, "total": self.pass.1}),
        );
    }

    /// The next files to read: the ones just changed, then the index's own order.
    fn refill(&mut self, ahead: &mut VecDeque<FileInfo>, fresh_next: &mut usize) -> Result<()> {
        while *fresh_next < self.fresh.len() && ahead.len() < PAGE {
            let path = self.fresh[*fresh_next].clone();
            *fresh_next += 1;
            if let Some(info) = self.writer.file(&path)?
                && info.state == State::Pending
                && !self.parked.contains(&path)
                && self.handed.insert(path)
            {
                ahead.push_back(info);
            }
        }
        if !ahead.is_empty() {
            return Ok(());
        }
        let limit = self
            .handed
            .len()
            .saturating_add(self.parked.len())
            .saturating_add(PAGE);
        for info in self.writer.pending(limit, None)? {
            if ahead.len() >= PAGE {
                break;
            }
            if self.parked.contains(&info.path) || self.handed.contains(&info.path) {
                continue;
            }
            self.handed.insert(info.path.clone());
            ahead.push_back(info);
        }
        let waiting = usize::try_from(self.writer.pending_count(None)?).unwrap_or(usize::MAX);
        self.pass.1 = self.pass.1.max(self.pass.0.saturating_add(waiting));
        Ok(())
    }

    /// A file read: what it is, and what becomes of it.
    fn take_file(&mut self, group: &mut Group, info: FileInfo, read: Read) -> Result<()> {
        let fresh = self.is_fresh(&info.path);
        let Some(kind) = kind_of(&info.kind) else {
            self.add_mark(
                group,
                info,
                fresh,
                State::Skipped,
                "a kind of file this program doesn't read".into(),
            );
            return Ok(());
        };
        match read {
            Read::Skipped(why) => self.add_mark(group, info, fresh, State::Skipped, why),
            Read::Failed(why) => self.add_mark(group, info, fresh, State::Failed, why),
            Read::Changed | Read::Transient(_) => {}
            Read::Bytes { data, hash, stamp } => {
                self.take_content(group, info, kind, fresh, hash, stamp, Payload::Bytes(data))?;
            }
            Read::Streamed {
                hash,
                stamp,
                identity,
            } => {
                self.take_content(
                    group,
                    info,
                    kind,
                    fresh,
                    hash,
                    stamp,
                    Payload::File(identity),
                )?;
            }
        }
        Ok(())
    }

    /// A file whose bytes (or whose open file, for a type with a reader) are hashed: a copy of what is known or just taken
    /// is linked; anything else is cut into stretches.
    #[expect(clippy::too_many_arguments)]
    fn take_content(
        &mut self,
        group: &mut Group,
        info: FileInfo,
        kind: FileKind,
        fresh: bool,
        hash: [u8; 32],
        stamp: (u64, i64),
        payload: Payload,
    ) -> Result<()> {
        self.stamp_now = Some(stamp);
        let key = ContentKey {
            hash,
            variant: stretch::variant(kind, &info.path),
        };
        if group.keys.contains_key(&key) {
            // The same bytes as a file already taken in this group: one content for both.
            self.stats.duplicates += 1;
            self.add_link(
                group,
                info,
                kind,
                fresh,
                key,
                "a copy of a file just read".into(),
                None,
            );
            return Ok(());
        }
        if self.writer.known(&key)?.is_some() {
            self.stats.duplicates += 1;
            self.add_link(group, info, kind, fresh, key, "already read".into(), None);
            return Ok(());
        }
        let prepared = match payload {
            Payload::File(identity) => match self.read_file_of(kind, group, &info.path, identity) {
                Ok(prepared) => prepared,
                Err(()) => {
                    // Not the file's fault (no worker could be started, it changed while it was read, or the run is
                    // ending): it stays pending and is read again, a few times, as one that changed under the reader.
                    self.stamp_now = None;
                    return Ok(());
                }
            },
            Payload::Bytes(data) => stretch::prepare(
                kind,
                &info.path,
                &data,
                &self.settings.cut,
                &self.settings.home,
            ),
        };
        match prepared {
            Prepared::Mark { failed, reason } => {
                let state = if failed {
                    State::Failed
                } else {
                    State::Skipped
                };
                self.add_mark(group, info, fresh, state, reason);
            }
            Prepared::Content {
                title,
                pieces,
                note,
                detail,
            } => {
                // One commit takes at most `MAX_BATCH_STRETCHES` stretches: what is waiting goes first if this content
                // would not fit beside it.
                if group.stretches + pieces.len() > store::MAX_BATCH_STRETCHES {
                    self.commit_words(group)?;
                }
                let index = group.slots.len();
                group.stretches += pieces.len();
                group.slots.push(Slot {
                    key: key.clone(),
                    title,
                    pieces: pieces.into_iter().map(piece_state).collect(),
                });
                group.keys.insert(key.clone(), index);
                self.add_link(group, info, kind, fresh, key, note, detail);
            }
        }
        Ok(())
    }

    /// A file with a reader, by what it is: a PDF page by page, any other document as one text.
    fn read_file_of(
        &mut self,
        kind: FileKind,
        group: &mut Group,
        path: &str,
        identity: read::Stamp,
    ) -> std::result::Result<Prepared, ()> {
        if !stretch::is_pdf(kind, path) {
            return self.read_document(path, identity);
        }
        // A PDF takes a while (a worker for every 30 pages): what was read before it is not left waiting behind it, so
        // the words of the files just read can be found in the meantime.
        if !group.is_empty() && self.commit_words(group).is_err() {
            return Err(());
        }
        self.read_pdf(path, identity)
    }

    /// A PDF, read by workers in steps of `docworker::PDF_STEP` pages, each of which is handed the open file (opened once, as for any
    /// document) and held to the limits of `docworker` for itself. The steps stay in memory (at most
    /// `docworker::MAX_PDF_TEXT_BYTES` of text) and become one content, committed in one transaction with the file's
    /// link: a PDF is never half stored, and an interruption (a stop, a worker that could not start, a file that
    /// changed) leaves it pending and stores nothing of it.
    ///
    /// A step that *fails* (the file made the worker use more than its processor time or memory, or crash) after the
    /// first keeps the pages before it, as Swift's `stopReading`: the file is `done` with the detail "read to page N, not
    /// after: why". A first step that fails fails the file, in the reader's words. The room for each worker is looked
    /// at again before each step, as for a document.
    fn read_pdf(&mut self, path: &str, identity: read::Stamp) -> std::result::Result<Prepared, ()> {
        let file = match read::reopen(std::path::Path::new(path), identity) {
            Ok(file) => file,
            Err(Read::Failed(reason)) | Err(Read::Skipped(reason)) => {
                return Ok(Prepared::Mark {
                    failed: true,
                    reason,
                });
            }
            Err(_) => {
                self.again.push(path.to_owned());
                return Err(());
            }
        };
        if !self.settings.docs.pdf_reader.is_file() {
            self.park(
                path,
                "the PDF reader is not installed; left for the next sync",
            );
            return Err(());
        }
        let Some(pdfium) = docworker::pdfium_dir() else {
            self.park(path, "PDFium is not installed; left for the next sync");
            return Err(());
        };
        let limit = self.settings.limits.memory_bytes();
        let need = docworker::pdf_need();
        let stop = self.shared.stop.clone();
        let mut read_pages: Vec<docworker::PdfPage> = Vec::new();
        let (mut total, mut title) = (0usize, None);
        let (mut cursor, mut end) = (0usize, docworker::PDF_STEP);
        let (mut text_bytes, mut with_text) = (0usize, 0usize);
        let mut stopped: Option<(usize, String)> = None;
        while cursor < end {
            let mut own = self.host.readings(false).footprint_bytes;
            if self.model_loaded() && docworker::is_short_of_room(limit, own, need) {
                self.drop_model();
                own = self.host.readings(false).footprint_bytes;
            }
            if docworker::is_short_of_room(limit, own, need) {
                self.park(
                    path,
                    "not enough memory is free to read it now; left for the next sync",
                );
                return Err(());
            }
            let memory = docworker::pdf_memory_cap(limit, own);
            let Ok(input) = file.try_clone() else {
                self.again.push(path.to_owned());
                return Err(());
            };
            let to = (cursor + docworker::PDF_STEP).min(end);
            let outcome = docworker::run_pdf(
                &self.settings.docs,
                input,
                &pdfium,
                cursor..to,
                memory,
                &|| stop.is_stopped(),
            );
            match outcome {
                docworker::PdfOutcome::Pages(read) => {
                    if cursor == 0 {
                        total = read.total as usize;
                        end = total.min(docworker::PDF_MAX_PAGES);
                    }
                    title = title.or(read.title);
                    for page in &read.pages {
                        text_bytes += page.text.len();
                        with_text += usize::from(!page.text.trim().is_empty());
                    }
                    read_pages.extend(read.pages);
                    // The worker may have stopped early (it had handed over a lot of text): the step goes on from there.
                    cursor = match read.next {
                        Some(next) if (next as usize) > cursor => next as usize,
                        _ => to,
                    };
                    if cursor < end && text_bytes > docworker::MAX_PDF_TEXT_BYTES {
                        stopped = Some((
                            cursor,
                            format!(
                                "more than {} MB of text",
                                docworker::MAX_PDF_TEXT_BYTES >> 20
                            ),
                        ));
                    } else if cursor < end && with_text >= stretch::MAX_STRETCHES {
                        stopped = Some((
                            cursor,
                            format!(
                                "{} pages with text are all that is kept",
                                stretch::MAX_STRETCHES
                            ),
                        ));
                    }
                    if stopped.is_some() {
                        break;
                    }
                }
                docworker::PdfOutcome::Failed(reason) if cursor == 0 => {
                    if !read::unchanged(&file, identity) {
                        self.again.push(path.to_owned());
                        return Err(());
                    }
                    return Ok(Prepared::Mark {
                        failed: true,
                        reason,
                    });
                }
                docworker::PdfOutcome::Failed(reason) => {
                    stopped = Some((cursor, reason));
                    break;
                }
                docworker::PdfOutcome::Stopped => return Err(()),
                docworker::PdfOutcome::Later(why) => {
                    self.park(path, &format!("{why}; left for the next sync"));
                    return Err(());
                }
            }
        }
        // What the workers read is the file as it was hashed only if the open file is still as it was.
        if !read::unchanged(&file, identity) {
            self.again.push(path.to_owned());
            return Err(());
        }
        Ok(stretch::prepare_pdf(
            path,
            title.as_deref(),
            read_pages,
            total,
            stopped,
        ))
    }

    /// The text of a document that has a reader, from a worker that is given the open file, cut as any document is. `Err`
    /// when the file is to wait: it changed (before the worker or after it), which is read again (`again`, a few times),
    /// or the machine kept the worker from reading it (no worker could be started, there is no room for what the file
    /// needs, the worker was slow by the clock, the system ended it), which is parked: said as the file's note, and not
    /// tried again in this run, so that a file that fails for the machine's reasons can't go round (`park`); or the
    /// indexer was told to stop while the worker ran. The file is still pending.
    ///
    /// The worker's memory is what is left of the limit after this process, at most the worker's whole cap
    /// (`docworker::memory_cap`). What the file is expected to need comes first (`docworker::need_of`): if the room is
    /// less than that and the encoder is loaded, the encoder is let go (the words stage can run with it loaded: the
    /// meaning stage left it there when a file turned up; the next batch loads it again). If there is still less room,
    /// the file waits: a worker is not started at a size that takes the process past its limit.
    fn read_document(
        &mut self,
        path: &str,
        identity: read::Stamp,
    ) -> std::result::Result<Prepared, ()> {
        let file = match read::reopen(std::path::Path::new(path), identity) {
            Ok(file) => file,
            Err(Read::Failed(reason)) | Err(Read::Skipped(reason)) => {
                return Ok(Prepared::Mark {
                    failed: true,
                    reason,
                });
            }
            Err(_) => {
                self.again.push(path.to_owned());
                return Err(());
            }
        };
        let Ok(input) = file.try_clone() else {
            self.again.push(path.to_owned());
            return Err(());
        };
        let extension = engine::kinds::extension_of(path);
        let limit = self.settings.limits.memory_bytes();
        let need = docworker::need_of(&extension, &input);
        let mut own = self.host.readings(false).footprint_bytes;
        if self.model_loaded() && docworker::is_short_of_room(limit, own, need) {
            self.drop_model();
            own = self.host.readings(false).footprint_bytes;
        }
        if docworker::is_short_of_room(limit, own, need) {
            self.park(
                path,
                "not enough memory is free to read it now; left for the next sync",
            );
            return Err(());
        }
        let memory = docworker::memory_cap(limit, own);
        let stop = self.shared.stop.clone();
        let outcome = docworker::run(&self.settings.docs, &extension, input, memory, &|| {
            stop.is_stopped()
        });
        // What the worker read is the file as it was hashed only if the open file is still as it was.
        if matches!(
            outcome,
            docworker::Outcome::Text(_) | docworker::Outcome::Failed(_)
        ) && !read::unchanged(&file, identity)
        {
            self.again.push(path.to_owned());
            return Err(());
        }
        match outcome {
            docworker::Outcome::Text(text) => Ok(stretch::prepare_text(path, &text)),
            docworker::Outcome::Failed(reason) => Ok(Prepared::Mark {
                failed: true,
                reason,
            }),
            docworker::Outcome::Stopped => Err(()),
            docworker::Outcome::Later(why) => {
                self.park(path, &format!("{why}; left for the next sync"));
                Err(())
            }
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn add_link(
        &mut self,
        group: &mut Group,
        info: FileInfo,
        kind: FileKind,
        fresh: bool,
        key: ContentKey,
        note: String,
        detail: Option<String>,
    ) {
        group.entries.push(Entry {
            path: info.path,
            kind,
            fresh,
            what: What::Link { key },
            note,
            detail,
            stamp: self.stamp_now.take(),
        });
        group.since.get_or_insert(self.host.now());
    }

    fn add_mark(
        &mut self,
        group: &mut Group,
        info: FileInfo,
        fresh: bool,
        state: State,
        why: String,
    ) {
        group.entries.push(Entry {
            kind: kind_of(&info.kind).unwrap_or(FileKind::Doc),
            path: info.path,
            fresh,
            what: What::Mark {
                state,
                detail: why.clone(),
            },
            note: why,
            detail: None,
            stamp: self.stamp_now.take(),
        });
        group.since.get_or_insert(self.host.now());
    }

    // ----- asking the governor ---------------------------------------------------------------------------------------

    /// What the governor said, with waiting done: Go, or the reason the run ends. `Stage::Words` is the leave to read and
    /// cut files (no share of the graphics chip is taken); if it has to wait and `group` holds what was read, that is
    /// committed first, since its words don't need the leave to be found. `Stage::Meaning` is the leave for one batch
    /// for the encoder.
    pub(crate) fn ask_stage(
        &mut self,
        work: Work,
        stage: Stage,
        mut group: Option<&mut Group>,
    ) -> Result<Asked> {
        loop {
            if self.shared.stop.is_stopped() {
                return Ok(Asked::End(RunEnd::Stopped));
            }
            let readings = self
                .host
                .readings(self.settings.limits.quiet_when_person_active);
            let now = self.host.now();
            let decision = match stage {
                Stage::Words => self.governor.before_words(&readings, now, work),
                Stage::Meaning => self.governor.before_batch(&readings, now, work),
            };
            match decision {
                Decision::Go {
                    max_tokens_in_batch,
                    threads,
                } => {
                    self.waited_with_model = Duration::ZERO;
                    self.held_said = None;
                    return Ok(Asked::Go {
                        tokens: max_tokens_in_batch,
                        threads,
                    });
                }
                Decision::Rest { .. } => {
                    if self.host.wait(&decision, &self.shared.stop) == Waited::Stopped {
                        return Ok(Asked::End(RunEnd::Stopped));
                    }
                }
                Decision::Wait { recheck, why } => {
                    if let Some(group) = group.as_deref_mut() {
                        self.commit_words(group)?;
                    }
                    if self.held_said != Some(why) {
                        self.held_said = Some(why);
                        self.say(
                            "held",
                            json!({
                                "why": why.to_string(), "model": self.encoder.is_some(),
                                "stage": stage.name(),
                            }),
                        );
                    }
                    // With the model loaded, a wait that has lasted as long as allowed ends the process: a fresh one
                    // waits without the model in memory.
                    if self.encoder.is_some()
                        && self.waited_with_model >= self.settings.wait_with_model
                    {
                        return Ok(Asked::End(RunEnd::WaitedLong));
                    }
                    if self.host.wait(&decision, &self.shared.stop) == Waited::Stopped {
                        return Ok(Asked::End(RunEnd::Stopped));
                    }
                    if self.encoder.is_some() {
                        self.waited_with_model += recheck;
                    }
                }
                Decision::Restart {
                    finish_with_tokens, ..
                } => return Ok(Asked::Restart(finish_with_tokens)),
                Decision::Stop { why } => {
                    return Ok(Asked::End(RunEnd::GovernorStop(why.to_string())));
                }
            }
        }
    }

    /// The governor's leave for one unit of the structure level's work (`Work::Backlog`). Unlike [`Indexer::ask`] it never
    /// sits in a wait that can last: a pass that waited there could not see a sync, a fresh file or backfill switched
    /// off, and the person's edit would wait for the hours, the power or the heat to change. So a `Wait` ends the pass
    /// (`End(Done)`: the work is still to do and is looked at again at the next start, as a later pass finds it), and a
    /// `Rest` (short: the share of the time spent) is slept in slices of [`REST_SLICE`] with a look at what the pass gives
    /// way to between them.
    pub(crate) fn ask_structure(&mut self) -> Result<Asked> {
        loop {
            if let Some(end) = self.structure_interrupted()? {
                return Ok(Asked::End(end));
            }
            let readings = self
                .host
                .readings(self.settings.limits.quiet_when_person_active);
            let decision = self
                .governor
                .before_batch(&readings, self.host.now(), Work::Backlog);
            match decision {
                Decision::Go {
                    max_tokens_in_batch,
                    threads,
                } => {
                    self.held_said = None;
                    return Ok(Asked::Go {
                        tokens: max_tokens_in_batch,
                        threads,
                    });
                }
                Decision::Rest { duration, .. } => {
                    let mut left = duration;
                    while !left.is_zero() {
                        let slice = left.min(REST_SLICE);
                        if self.host.pause(slice, &self.shared.stop) == Waited::Stopped {
                            return Ok(Asked::End(RunEnd::Stopped));
                        }
                        left = left.saturating_sub(slice);
                        if let Some(end) = self.structure_interrupted()? {
                            return Ok(Asked::End(end));
                        }
                    }
                }
                Decision::Wait { why, .. } => {
                    if self.held_said != Some(why) {
                        self.held_said = Some(why);
                        self.say(
                            "held",
                            json!({"why": why.to_string(), "model": false, "structure": true}),
                        );
                    }
                    return Ok(Asked::End(RunEnd::Done));
                }
                Decision::Restart {
                    finish_with_tokens, ..
                } => return Ok(Asked::Restart(finish_with_tokens)),
                Decision::Stop { why } => {
                    return Ok(Asked::End(RunEnd::GovernorStop(why.to_string())));
                }
            }
        }
    }

    /// Loads the model if it is not loaded, for `threads` threads (the meaning stage does this by itself; a test that
    /// needs the model in memory while documents are read does it first).
    pub fn ensure_encoder(&mut self, threads: u32) -> Result<()> {
        if self.encoder.is_none() {
            let started = self.host.now();
            let encoder = self.source.open()?;
            self.encoder = Some(encoder);
            self.stats.model_loaded = true;
            let took = self.host.now().saturating_sub(started);
            self.say(
                "model",
                json!({"state": "ready", "seconds": (took.as_secs_f64() * 100.0).round() / 100.0}),
            );
        }
        if let Some(encoder) = self.encoder.as_mut() {
            encoder.set_threads(threads)?;
        }
        Ok(())
    }

    // ----- committing words ---------------------------------------------------------------------------------------

    /// Everything read so far goes to the index in one transaction: the contents with their stretches (no vectors; the
    /// ones meant to have one are listed as owed), their words, and where each file ends up.
    fn commit_words(&mut self, group: &mut Group) -> Result<()> {
        if group.is_empty() {
            return Ok(());
        }
        let mut batch = Batch::default();
        for slot in &mut group.slots {
            let stretches = std::mem::take(&mut slot.pieces)
                .into_iter()
                .map(|p| NewStretch {
                    first_line: p.first,
                    last_line: p.last,
                    text: p.text,
                    vector: None,
                    owed: p.owed,
                })
                .collect();
            batch.contents.push(NewContent {
                key: slot.key.clone(),
                title: Some(slot.title.clone()),
                stretches,
            });
        }
        for entry in &group.entries {
            let outcome = match &entry.what {
                What::Mark { state, detail } => Outcome::Mark {
                    state: *state,
                    detail: Some(detail.clone()),
                },
                What::Link { key } => Outcome::Content(key.clone()),
            };
            batch.files.push(FileOutcome {
                path: entry.path.clone(),
                outcome,
            });
        }
        let read: HashMap<String, (u64, i64)> = group
            .entries
            .iter()
            .filter_map(|entry| entry.stamp.map(|stamp| (entry.path.clone(), stamp)))
            .collect();
        let report = self.commit_batch(&batch, &read)?;
        self.stats.commits += 1;
        self.last_commit = self.host.now();
        let left_pending = report.files_changed + report.files_content_gone > 0;
        let entries = std::mem::take(&mut group.entries);
        let fresh_links: Vec<ContentKey> = entries
            .iter()
            .filter(|e| e.fresh && !self.all_fresh)
            .filter_map(|e| match &e.what {
                What::Link { key } => Some(key.clone()),
                What::Mark { .. } => None,
            })
            .collect();
        *group = Group::default();
        let mut words_done = 0usize;
        for entry in entries {
            // The store left a file pending when it changed after it was read or its content went (purged): it is
            // read again, a few times, instead of being called done.
            if left_pending
                && matches!(self.writer.file(&entry.path)?, Some(f) if f.state == State::Pending)
            {
                self.handed.remove(&entry.path);
                self.again.push(entry.path);
                // The record of the file is out of date: a sync updates it.
                self.shared.sync.store(true, Ordering::SeqCst);
                continue;
            }
            self.finished(entry);
            words_done += 1;
        }
        // Words that were committed are progress for a restarted process that meets the memory limit while it reads.
        self.governor.words_committed(words_done);
        // The meaning of what a person just changed is made before the rest's.
        for key in fresh_links {
            if let Some(id) = self.writer.known(&key)?
                && self.meaning_fresh.list.len() < MAX_MEANING_FRESH
                && self.writer.owes(id)?
                && self.meaning_fresh.set.insert(id)
            {
                self.meaning_fresh.list.push_back(id);
            }
        }
        Ok(())
    }

    /// Writes a batch of words. A full disk pauses the run with an event, and tries again until there is room (or a stop).
    fn commit_batch(
        &mut self,
        batch: &Batch,
        read: &HashMap<String, (u64, i64)>,
    ) -> Result<store::CommitReport> {
        (self.settings.before_commit)(&mut self.writer);
        self.when_there_is_room(|writer| writer.commit_expecting(batch, read))
    }

    /// Writes the vectors of whole contents, with the same patience for a full disk.
    pub(crate) fn write_vectors(
        &mut self,
        vectors: &[store::NewVectors],
    ) -> Result<store::VectorsReport> {
        self.when_there_is_room(|writer| writer.commit_vectors(vectors))
    }

    /// Runs a write, and if the disk is full says so and tries again every few seconds until there is room (or a stop).
    fn when_there_is_room<T>(
        &mut self,
        mut write: impl FnMut(&mut Writer) -> store::Result<T>,
    ) -> Result<T> {
        let mut said = false;
        loop {
            match write(&mut self.writer) {
                Ok(done) => {
                    if said {
                        self.say("resumed", json!({"why": "There is room on the disk again"}));
                    }
                    return Ok(done);
                }
                Err(store::Error::DiskFull) => {
                    if !said {
                        said = true;
                        self.say(
                            "paused",
                            json!({"why": "The disk is full", "fatal": false, "kind": "disk_full"}),
                        );
                    }
                    let pause = Decision::Wait {
                        recheck: DISK_FULL_PAUSE,
                        why: Why::Unreadable(governor::Reading::Footprint),
                    };
                    if self.host.wait(&pause, &self.shared.stop) == Waited::Stopped {
                        return Err(Error::Store(store::Error::DiskFull));
                    }
                }
                Err(e) => return Err(Error::Store(e)),
            }
        }
    }

    fn finished(&mut self, entry: Entry) {
        let (state, note) = match &entry.what {
            What::Mark { state, detail } => (*state, detail.clone()),
            What::Link { .. } => (State::Done, entry.note.clone()),
        };
        // The governor's count for the encoder's gates, which tells a restart that makes progress from one that doesn't,
        // is of contents whose vectors were committed (`meaning.rs`); words committed count only where the limit is met
        // while reading (`commit_words`).
        let state_name = state.as_str();
        *self.stats.states.entry(state_name.to_owned()).or_default() += 1;
        self.pass.0 += 1;
        self.pass.1 = self.pass.1.max(self.pass.0);
        self.fresh_set.remove(&entry.path);
        self.handed.remove(&entry.path);
        let note = match (&entry.detail, state) {
            (Some(detail), State::Done) => format!("{note}; {detail}"),
            _ => note,
        };
        self.say(
            "file",
            json!({
                "new": entry.fresh, "done": self.pass.0, "total": self.pass.1, "path": entry.path,
                "kind": entry.kind.as_str(), "state": state_name, "seconds": 0.0, "note": note,
                "code": entry.kind == FileKind::Code,
            }),
        );
    }
}

/// What a question to the governor is about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Files to be read and cut.
    Words,
    /// A batch for the encoder.
    Meaning,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Words => "words",
            Stage::Meaning => "meaning",
        }
    }
}

/// What the governor said to a request for a batch, with the waiting done.
pub(crate) enum Asked {
    Go {
        #[allow(dead_code)] // the structure level's batches are not sized in tokens
        tokens: u32,
        #[allow(dead_code)] // nor are they run on the encoder's threads
        threads: u32,
    },
    Restart(u32),
    End(RunEnd),
}

fn piece_state(p: Piece) -> PieceState {
    PieceState {
        first: p.first,
        last: p.last,
        text: p.text,
        owed: p.prompt.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unwrap_used, clippy::expect_used)] // test code: a failure is the report
    #[test]
    fn only_a_fresh_file_that_is_waiting_and_not_given_up_on_can_run() {
        let dir = tempfile::tempdir().unwrap();
        let (mut writer, _) = Writer::open(dir.path(), crate::identity::store_config("")).unwrap();
        let seen = |name: &str| store::FileSeen {
            path: format!("/r/{name}"),
            root: "/r".into(),
            size: 1,
            mtime_ns: 1,
            device: 1,
            inode: name.len() as u64 + name.as_bytes()[0] as u64,
            kind: "code".into(),
        };
        writer
            .see_files(&[seen("waiting.py"), seen("parked.py"), seen("deleted.py")])
            .unwrap();
        writer.mark_gone(&["/r/deleted.py".to_owned()]).unwrap();
        let mut fresh: Vec<String> = ["/r/parked.py", "/r/deleted.py", "/r/never-there.py"]
            .map(String::from)
            .to_vec();
        let mut set: HashSet<String> = fresh.iter().cloned().collect();
        let parked: HashSet<String> = ["/r/parked.py".to_owned()].into();
        // The one that is parked is waiting but cannot run; the others are not in the index.
        assert!(!runnable_fresh(&writer, &mut fresh, &mut set, &parked).unwrap());
        assert_eq!(
            fresh,
            ["/r/parked.py"],
            "gone paths leave, a parked one stays"
        );
        assert_eq!(set.len(), 1);
        // Once the sync has cleared what was parked, it can run.
        assert!(runnable_fresh(&writer, &mut fresh, &mut set, &HashSet::new()).unwrap());
    }
}
