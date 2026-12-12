//! Indexing: the files waiting in the index are read, their content told apart by hash, cut, encoded and committed.
//!
//! ```text
//!  pending files ─► reader thread ─► (2 ready) ─► this thread: known? ─ yes ─► link the file. Done.
//!                   open, check,                                │ no
//!                   read, BLAKE3                                ▼
//!                                              cut ─► stretches waiting for the encoder
//!                                                          │   the governor is asked before EVERY batch
//!                                                          ▼
//!                                         commit: contents, stretches, vectors and links, one transaction
//! ```
//!
//! Files are taken in the order the index lists them (`Writer::pending`), so of two copies the same one is always read
//! first and gives the title. A commit is made at least every `commit_stretches` stretches or `commit_every`, and a
//! file's stretches are in one commit or in none: a process killed at any moment leaves an index that the next one
//! carries on from, and that ends up the same as if nothing had happened.
//!
//! The encoder is opened late: the first time the governor says Go to a stretch that needs it. A run in which every file
//! is known, empty or left out never loads the model.

use crate::emit::{Sink, event};
use crate::encoder::{Encoder, EncoderSource};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::identity::Side;
use crate::index_view::IndexView;
use crate::read::{self, Read};
use crate::stretch::{self, Piece, Prepared};
use crawl::Plan;
use engine::kinds::FileKind;
use governor::{BatchCost, Decision, Governor, Waited, Why, Work};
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
    /// Called with the writer just before each commit. Nothing, except in a test that needs the index to change between
    /// the look at what is known and the commit.
    pub before_commit: fn(&mut Writer),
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
            before_commit: |_| {},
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
    /// Commits made.
    pub commits: usize,
}

struct PieceState {
    first: u32,
    last: u32,
    text: String,
    prompt: Option<String>,
    vector: Option<Vec<f32>>,
}

#[derive(Clone, PartialEq, Eq)]
enum SlotState {
    /// Stretches still to encode, or to commit.
    Waiting,
    /// In the index now.
    Committed,
    /// Could not be made; its files fail with this.
    Failed(String),
}

struct Slot {
    key: ContentKey,
    title: String,
    pieces: Vec<PieceState>,
    /// Pieces that still need a vector.
    remaining: usize,
    started: bool,
    state: SlotState,
    fresh: bool,
}

impl Slot {
    fn complete(&self) -> bool {
        self.state == SlotState::Waiting && self.remaining == 0
    }
}

enum What {
    /// The file reads as this content.
    Link { key: ContentKey, known: bool },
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

#[derive(Default)]
struct Group {
    slots: Vec<Slot>,
    keys: HashMap<ContentKey, usize>,
    entries: Vec<Entry>,
    queue: VecDeque<(usize, usize)>,
    /// Stretches that wait for the encoder, or were encoded since the last commit.
    stretches: usize,
    since: Option<Duration>,
}

impl Group {
    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.slots.is_empty()
    }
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
    /// Every file is fresh (`index`: the person asked for all of it, so no list of paths is kept).
    pub all_fresh: bool,
    parked: HashSet<String>,
    /// What the runs so far cost.
    pub stats: RunStats,
    /// Files done and files in the pass, across runs (a sync between runs must not start a bar over).
    pub pass: (usize, usize),
    waited_with_model: Duration,
    last_commit: Duration,
    held_said: Option<Why>,
    /// Files handed out in this run and not finished.
    handed: HashSet<String>,
    /// Set while a file that was read is turned into an entry.
    stamp_now: Option<(u64, i64)>,
    /// Times a file was given back to the reader in this run (it changed, or its content was gone at the commit).
    tries: HashMap<String, u32>,
    /// Paths the store left pending at the last commit: to be read again.
    again: Vec<String>,
    ended: Option<RunEnd>,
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

fn kind_of(name: &str) -> Option<FileKind> {
    match name {
        "code" => Some(FileKind::Code),
        "doc" => Some(FileKind::Doc),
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
            all_fresh: false,
            parked: HashSet::new(),
            stats: RunStats::default(),
            pass: (0, 0),
            waited_with_model: Duration::ZERO,
            last_commit: Duration::ZERO,
            held_said: None,
            handed: HashSet::new(),
            stamp_now: None,
            tries: HashMap::new(),
            again: Vec::new(),
            ended: None,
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
    pub fn has_fresh(&mut self) -> Result<bool> {
        runnable_fresh(
            &self.writer,
            &mut self.fresh,
            &mut self.fresh_set,
            &self.parked,
        )
    }

    /// Whether the other side has such files. Only those count: a path that will never be read (deleted or moved
    /// before its turn, or given up on) must not make a run give way to a side that has nothing to run.
    pub fn other_has_fresh(&mut self) -> Result<bool> {
        match self.spare.as_mut() {
            Some(other) => runnable_fresh(
                &other.writer,
                &mut other.fresh,
                &mut other.fresh_set,
                &other.parked,
            ),
            None => Ok(false),
        }
    }

    /// Whether the other side has any file waiting to be read, fresh or not (not the ones given up on in this sync).
    pub fn other_has_work(&self) -> Result<bool> {
        match self.spare.as_ref() {
            Some(other) => {
                let page = other
                    .writer
                    .pending(other.parked.len().saturating_add(1), None)?;
                Ok(page.iter().any(|f| !other.parked.contains(&f.path)))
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

    fn say(&self, name: &str, fields: Value) {
        self.sink.emit(&event(name, fields));
    }

    fn limit_for(&self, kind: FileKind, path: &str) -> u64 {
        let l = &self.settings.crawl_limits;
        match kind {
            FileKind::Code if engine::kinds::extension_of(path) == "ipynb" => l.max_notebook_bytes,
            FileKind::Code => l.max_code_bytes,
            _ => l
                .max_text_bytes
                .unwrap_or(HARD_TEXT_LIMIT)
                .min(HARD_TEXT_LIMIT),
        }
    }

    /// Whether any file other than the ones given up on this run is waiting.
    pub fn has_work(&self) -> Result<bool> {
        let page = self
            .writer
            .pending(self.parked.len().saturating_add(1), None)?;
        Ok(page.iter().any(|f| !self.parked.contains(&f.path)))
    }

    /// Reads, cuts, encodes and commits every file that waits, until none is left or something says to stop.
    pub fn run(&mut self) -> Result<RunEnd> {
        self.handed.clear();
        self.fresh.retain(|p| self.fresh_set.contains(p));
        self.tries.clear();
        self.again.clear();
        self.ended = None;
        let reader = self.settings.reader;
        let end = std::thread::scope(|scope| -> Result<RunEnd> {
            let (job_tx, job_rx) = mpsc::sync_channel::<(FileInfo, u64)>(IN_FLIGHT);
            let (back_tx, back_rx) = mpsc::sync_channel::<Back>(READY);
            scope.spawn(move || {
                // Our own thread works at background priority. An error means the system refused; the thread goes on
                // at the normal one (the main thread said so once).
                let _ = governor::lower_priority(governor::Scope::Thread);
                for (info, limit) in job_rx {
                    let read = reader(std::path::Path::new(&info.path), limit);
                    if back_tx.send(Back { info, read }).is_err() {
                        break;
                    }
                }
            });
            self.drive(job_tx, back_rx)
        });
        // A run that ends because the queue is empty, or because only backlog is left, has read every fresh file
        // that was pending.
        if matches!(end, Ok(RunEnd::Done | RunEnd::BackfillOff)) {
            self.forget_fresh();
        }
        end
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
        let began = self.host.now();
        self.last_commit = began;
        loop {
            if self.shared.stop.is_stopped() {
                self.commit(&mut group)?;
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
                self.flush(&mut group)?;
                return Ok(self.ended.take().unwrap_or(RunEnd::BackfillOff));
            }
            while in_flight < IN_FLIGHT {
                let Some(info) = ahead.pop_front() else { break };
                let kind = kind_of(&info.kind).unwrap_or(FileKind::Doc);
                let limit = self.limit_for(kind, &info.path);
                match job_tx.try_send((info, limit)) {
                    Ok(()) => in_flight += 1,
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
                self.flush(&mut group)?;
                if self.again.is_empty() || self.ended.is_some() {
                    return Ok(self.ended.take().unwrap_or(RunEnd::Done));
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
            if !group.is_empty() && (group.stretches >= self.settings.commit_stretches || late) {
                self.flush(&mut group)?;
                if let Some(end) = self.ended.take() {
                    return Ok(end);
                }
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
                self.stamp_now = Some(stamp);
                let key = ContentKey {
                    hash,
                    variant: stretch::variant(kind, &info.path),
                };
                if let Some(&slot) = group.keys.get(&key) {
                    // The same bytes as a file already taken in this group: one content for both.
                    self.stats.duplicates += 1;
                    match group.slots[slot].state.clone() {
                        SlotState::Failed(why) => {
                            self.add_mark(group, info, fresh, State::Failed, why)
                        }
                        state => self.add_link(
                            group,
                            info,
                            kind,
                            fresh,
                            key,
                            state == SlotState::Committed,
                            "a copy of a file just read".into(),
                            None,
                        ),
                    }
                    return Ok(());
                }
                if self.writer.known(&key)?.is_some() {
                    self.stats.duplicates += 1;
                    self.add_link(
                        group,
                        info,
                        kind,
                        fresh,
                        key,
                        true,
                        "already read".into(),
                        None,
                    );
                    return Ok(());
                }
                let prepared = stretch::prepare(
                    kind,
                    &info.path,
                    &data,
                    &self.settings.cut,
                    &self.settings.home,
                );
                drop(data);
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
                        let index = group.slots.len();
                        let wanted: Vec<usize> = pieces
                            .iter()
                            .enumerate()
                            .filter(|(_, p)| p.prompt.is_some())
                            .map(|(i, _)| i)
                            .collect();
                        group.stretches += pieces.len();
                        for &p in &wanted {
                            group.queue.push_back((index, p));
                        }
                        group.slots.push(Slot {
                            key: key.clone(),
                            title,
                            remaining: wanted.len(),
                            pieces: pieces.into_iter().map(piece_state).collect(),
                            started: false,
                            state: SlotState::Waiting,
                            fresh,
                        });
                        group.keys.insert(key.clone(), index);
                        self.add_link(group, info, kind, fresh, key, false, note, detail);
                    }
                }
            }
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn add_link(
        &mut self,
        group: &mut Group,
        info: FileInfo,
        kind: FileKind,
        fresh: bool,
        key: ContentKey,
        known: bool,
        note: String,
        detail: Option<String>,
    ) {
        group.entries.push(Entry {
            path: info.path,
            kind,
            fresh,
            what: What::Link { key, known },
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

    // ----- encoding ------------------------------------------------------------------------------------------------

    /// What the governor said, with waiting done: Go, or the reason the run ends.
    pub(crate) fn ask(&mut self, work: Work) -> Result<Asked> {
        loop {
            if self.shared.stop.is_stopped() {
                return Ok(Asked::End(RunEnd::Stopped));
            }
            let readings = self
                .host
                .readings(self.settings.limits.quiet_when_person_active);
            let decision = self.governor.before_batch(&readings, self.host.now(), work);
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
                    if self.held_said != Some(why) {
                        self.held_said = Some(why);
                        self.say(
                            "held",
                            json!({"why": why.to_string(), "model": self.encoder.is_some()}),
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

    pub(crate) fn ensure_encoder(&mut self, threads: u32) -> Result<()> {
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

    /// One batch: stretches from the front of the queue, packed up to `max_tokens` (a longer one alone, and at most the
    /// encoder's number of texts), run once.
    fn encode_step(&mut self, group: &mut Group, max_tokens: u32, threads: u32) -> Result<()> {
        self.ensure_encoder(threads)?;
        let Some(encoder) = self.encoder.as_mut() else {
            return Err(Error::Encoder("the encoder isn't loaded".into()));
        };
        let cap = encoder.max_texts().max(1);
        let mut picked: Vec<(usize, usize)> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        let mut sum = 0usize;
        while let Some(&(c, p)) = group.queue.front() {
            if group.slots[c].state != SlotState::Waiting {
                group.queue.pop_front();
                continue;
            }
            let Some(prompt) = group.slots[c].pieces[p].prompt.clone() else {
                group.queue.pop_front();
                continue;
            };
            let n = match encoder.token_count(&prompt) {
                Ok(n) => n,
                Err(e) => {
                    group.queue.pop_front();
                    fail_slot(
                        group,
                        c,
                        format!("the encoder refused a stretch: {}", e.message),
                    );
                    continue;
                }
            };
            if !picked.is_empty() && (picked.len() >= cap || sum + n > max_tokens as usize) {
                break;
            }
            group.queue.pop_front();
            picked.push((c, p));
            texts.push(prompt);
            sum += n;
            if n > max_tokens as usize {
                break;
            }
        }
        if picked.is_empty() {
            return Ok(());
        }
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let began = self.host.now();
        match encoder.embed(&refs) {
            Ok(done) => {
                if done.vectors.len() != picked.len() {
                    return Err(Error::Encoder(format!(
                        "{} vectors came back for {} texts",
                        done.vectors.len(),
                        picked.len()
                    )));
                }
                for ((c, p), vector) in picked.iter().zip(done.vectors) {
                    let slot = &mut group.slots[*c];
                    slot.pieces[*p].vector = Some(vector);
                    slot.remaining = slot.remaining.saturating_sub(1);
                    slot.started = true;
                }
                self.stats.batches += 1;
                self.stats.encoded += picked.len();
                self.stats.tokens += done.tokens;
                self.stats.busy += done.process_time;
                let now = self.host.now();
                let readings = self
                    .host
                    .readings(self.settings.limits.quiet_when_person_active);
                self.governor.after_batch(
                    BatchCost {
                        wall: now.saturating_sub(began),
                        process_time: done.process_time,
                        tokens: u32::try_from(done.tokens).unwrap_or(u32::MAX),
                    },
                    &readings,
                    now,
                );
                Ok(())
            }
            Err(failure) => match failure.text.and_then(|i| picked.get(i).copied()) {
                Some((c, _)) => {
                    // One stretch was refused (a vector of zeros, say): its file fails with the reason, and the other
                    // stretches of the batch go back to the front of the queue.
                    for item in picked.into_iter().rev() {
                        if item.0 != c {
                            group.queue.push_front(item);
                        }
                    }
                    fail_slot(
                        group,
                        c,
                        format!("the encoder refused a stretch: {}", failure.message),
                    );
                    Ok(())
                }
                None => Err(Error::Encoder(failure.message)),
            },
        }
    }

    /// Encodes everything that waits in `group`, asking the governor before every batch. `Some(end)`: the run has to
    /// end before the queue is empty.
    fn encode_all(&mut self, group: &mut Group) -> Result<Option<RunEnd>> {
        while !group.queue.is_empty() {
            let work = match group.queue.front() {
                Some(&(c, _)) if group.slots[c].fresh => Work::Fresh,
                _ => Work::Backlog,
            };
            match self.ask(work)? {
                Asked::Go { tokens, threads } => {
                    self.encode_step(group, tokens, threads)?;
                    let now = self.host.now();
                    if now.saturating_sub(self.last_commit) >= self.settings.commit_every {
                        self.commit(group)?;
                    }
                }
                Asked::Restart(finish) => {
                    self.finish_open(group, finish)?;
                    return Ok(Some(RunEnd::Restart));
                }
                Asked::End(end) => return Ok(Some(end)),
            }
        }
        Ok(None)
    }

    /// The stretches of the files the encoder has started on, in batches of at most `tokens`, no resting.
    fn finish_open(&mut self, group: &mut Group, tokens: u32) -> Result<()> {
        let open: HashSet<usize> = group
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.started && s.remaining > 0 && s.state == SlotState::Waiting)
            .map(|(i, _)| i)
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let (mine, rest): (VecDeque<_>, VecDeque<_>) =
            group.queue.drain(..).partition(|(c, _)| open.contains(c));
        group.queue = mine;
        let threads = self.settings.limits.threads;
        while !group.queue.is_empty() {
            self.encode_step(group, tokens.max(governor::MIN_BATCH_TOKENS), threads)?;
        }
        group.queue = rest;
        Ok(())
    }

    // ----- committing ----------------------------------------------------------------------------------------------

    /// Whatever is whole in `group` goes to the index in one transaction; what isn't stays.
    fn commit(&mut self, group: &mut Group) -> Result<()> {
        let mut batch = Batch::default();
        let mut went: Vec<usize> = Vec::new();
        for (index, slot) in group.slots.iter_mut().enumerate() {
            if !slot.complete() {
                continue;
            }
            went.push(index);
            let stretches = std::mem::take(&mut slot.pieces)
                .into_iter()
                .map(|p| NewStretch {
                    first_line: p.first,
                    last_line: p.last,
                    text: p.text,
                    vector: p.vector,
                })
                .collect();
            batch.contents.push(NewContent {
                key: slot.key.clone(),
                title: Some(slot.title.clone()),
                stretches,
            });
        }
        let mut ready = vec![false; group.entries.len()];
        for (i, entry) in group.entries.iter().enumerate() {
            ready[i] = match &entry.what {
                What::Mark { .. } | What::Link { known: true, .. } => true,
                What::Link { key, .. } => group.keys.get(key).is_some_and(|&s| {
                    group.slots[s].state != SlotState::Waiting || group.slots[s].complete()
                }),
            };
            if !ready[i] {
                continue;
            }
            let outcome = match &entry.what {
                What::Mark { state, detail } => Outcome::Mark {
                    state: *state,
                    detail: Some(detail.clone()),
                },
                What::Link { key, .. } => {
                    let failed = group
                        .keys
                        .get(key)
                        .and_then(|&s| match &group.slots[s].state {
                            SlotState::Failed(why) => Some(why.clone()),
                            _ => None,
                        });
                    match failed {
                        Some(why) => Outcome::Mark {
                            state: State::Failed,
                            detail: Some(why),
                        },
                        None => Outcome::Content(key.clone()),
                    }
                }
            };
            batch.files.push(FileOutcome {
                path: entry.path.clone(),
                outcome,
            });
        }
        if batch.files.is_empty() && batch.contents.is_empty() {
            self.last_commit = self.host.now();
            return Ok(());
        }
        let read: HashMap<String, (u64, i64)> = group
            .entries
            .iter()
            .zip(&ready)
            .filter(|(_, ready)| **ready)
            .filter_map(|(entry, _)| entry.stamp.map(|stamp| (entry.path.clone(), stamp)))
            .collect();
        let report = self.commit_batch(&batch, &read)?;
        self.stats.commits += 1;
        self.last_commit = self.host.now();
        for index in went {
            group.slots[index].state = SlotState::Committed;
            group.slots[index].remaining = 0;
        }
        let left_pending = report.files_changed + report.files_content_gone > 0;
        let entries = std::mem::take(&mut group.entries);
        for (entry, ready) in entries.into_iter().zip(ready) {
            if ready {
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
                self.finished(&group.slots, &group.keys, entry);
            } else {
                group.entries.push(entry);
            }
        }
        if group.entries.is_empty() && group.queue.is_empty() {
            *group = Group::default();
        } else {
            group.since = Some(self.host.now());
            // Links made from now on to a committed content are known ones.
            for entry in &mut group.entries {
                if let What::Link { key, known } = &mut entry.what
                    && group
                        .keys
                        .get(key)
                        .is_some_and(|&s| group.slots[s].state == SlotState::Committed)
                {
                    *known = true;
                }
            }
        }
        Ok(())
    }

    /// Writes a batch. A full disk pauses the run with an event, and tries again until there is room (or a stop).
    fn commit_batch(
        &mut self,
        batch: &Batch,
        read: &HashMap<String, (u64, i64)>,
    ) -> Result<store::CommitReport> {
        let mut said = false;
        (self.settings.before_commit)(&mut self.writer);
        loop {
            match self.writer.commit_expecting(batch, read) {
                Ok(report) => {
                    if said {
                        self.say("resumed", json!({"why": "There is room on the disk again"}));
                    }
                    return Ok(report);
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

    fn finished(&mut self, slots: &[Slot], keys: &HashMap<ContentKey, usize>, entry: Entry) {
        let (state, note) = match &entry.what {
            What::Mark { state, detail } => (*state, detail.clone()),
            What::Link { key, .. } => match keys.get(key).map(|&s| &slots[s].state) {
                Some(SlotState::Failed(why)) => (State::Failed, why.clone()),
                _ => (State::Done, entry.note.clone()),
            },
        };
        // The governor counts finished files to tell a restart that makes progress from one that doesn't.
        self.governor.file_finished();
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

    /// Everything in the group to the index: encode what waits, then commit. If the run has to end first, what is
    /// whole is committed, the rest is read again by the next run, and the reason is in `self.ended`.
    fn flush(&mut self, group: &mut Group) -> Result<()> {
        if group.is_empty() {
            return Ok(());
        }
        if let Some(end) = self.encode_all(group)? {
            self.ended = Some(end);
        }
        self.commit(group)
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
        prompt: p.prompt,
        vector: None,
    }
}

fn fail_slot(group: &mut Group, index: usize, why: String) {
    let slot = &mut group.slots[index];
    slot.state = SlotState::Failed(why);
    slot.remaining = 0;
    slot.pieces = Vec::new();
    group.queue.retain(|&(c, _)| c != index);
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
