//! `index-service`: the indexing helper, one process per stretch of work.
//!
//! Protocol, as the Swift engine's (`Sources/digup/IndexService.swift`):
//!
//! - stdin, one command a line: `sync`, `sync code`, `stop`, `backfill on`, `backfill off`, and new here
//!   `changed ["/a/file", "/a/folder"]` (a JSON list of paths the watcher saw change: only those are looked at, and the
//!   files that come of them are read first). The end of stdin is `stop`.
//! - stdout, one JSON event a line: `scanning`, `sync`, `file`, `summary`, `idle`, `waiting`, `missing`, `error`,
//!   `exit` as in the original; new here `held` (the governor says wait, and why), `paused` and `resumed` (a full
//!   disk), `model` (the encoder was loaded), `restart`, `stop`, `prune_skipped` (a `--prune` with no folder chosen at
//!   all removes nothing) and `set_aside_removed` (an old set-aside copy of an index was deleted to keep to the limit).
//!   Events about code files and the code folders say
//!   `"code": true`, so a shell that sets those apart still can.
//! - the exit code says why it ended: see `exit`.

use crate::args::Args;
use crate::describe::{self, Describe};
use crate::emit::{Sink, event};
use crate::encoder::{EncoderSource, LlamaSource};
use crate::error::{Error, Result};
use crate::exit;
use crate::host::{Host, RealHost};
use crate::identity::{self, Side};
use crate::index_view::IndexView;
use crate::indexer::{Indexer, RunEnd, Settings, Shared};
use crate::purpose::{self, Purpose};
use crate::settings;
use crate::structure::{self, Structure};
use crate::sync::{self, SyncSummary};
use crawl::{Config, Plan};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};
use store::State;

/// Commands waiting for the service to look at them. The flags a command sets are set before it is queued, so a full
/// queue only delays the rest, never a `stop`.
const COMMAND_QUEUE: usize = 1024;
/// A `changed` list longer than this, or paths piling up past it, is a sync of everything.
pub const MAX_CHANGED: usize = 10_000;

/// How long the loop rests after a turn in which a run did nothing and changed nothing, so that no state it cannot see
/// can make it spin. A command ends the rest at once only for a `stop`; the rest is short.
const NO_WORK_PAUSE: Duration = Duration::from_millis(500);

/// Contents purged in one step.
const PURGE_STEP: usize = 100;
/// The share of dead rows in the vector file past which it is written again.
const COMPACT_OVER: f64 = 0.25;

/// What a line on stdin asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Look at every folder again.
    Sync,
    /// Stop after the open file.
    Stop,
    /// Backlog work allowed or not.
    Backfill(bool),
    /// These paths changed.
    Changed(Vec<PathBuf>),
}

/// Reads one line of stdin. Anything it doesn't know is nothing (the original ignores it too).
pub fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim();
    match line {
        "sync" | "sync code" => return Some(Command::Sync),
        "stop" => return Some(Command::Stop),
        "backfill on" => return Some(Command::Backfill(true)),
        "backfill off" => return Some(Command::Backfill(false)),
        _ => {}
    }
    let rest = line.strip_prefix("changed")?.trim_start();
    let value: Value = serde_json::from_str(rest).ok()?;
    let list = match &value {
        Value::Array(list) => list.as_slice(),
        Value::Object(map) => map.get("paths")?.as_array()?.as_slice(),
        _ => return None,
    };
    if list.len() > MAX_CHANGED {
        return Some(Command::Sync);
    }
    let paths: Vec<PathBuf> = list
        .iter()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect();
    Some(Command::Changed(paths))
}

/// Everything the service is started with.
pub struct Options {
    /// The index's folder.
    pub index: PathBuf,
    /// The folders and filters.
    pub config: Config,
    /// The governor's limits, as given (clamped when the service starts).
    pub limits: governor::Limits,
    /// Backfill is allowed from the start.
    pub backfill: bool,
    /// Files outside the chosen folders leave the index.
    pub prune: bool,
    /// The process was started by a restart.
    pub restarted: bool,
    /// Seconds to wait for more work once done, before ending.
    pub linger: Duration,
    /// More new files than this are backlog, not fresh.
    pub new_limit: usize,
    /// Seconds of waiting with the model loaded that end the process.
    pub wait_with_model: Duration,
    /// The person's home folder.
    pub home: String,
}

impl Options {
    /// From a command line.
    pub fn from_args(args: &Args) -> Result<Options> {
        Ok(Options {
            index: args.index()?,
            config: settings::crawl_config(args)?,
            limits: settings::limits(args)?,
            backfill: args.flag("--backfill"),
            prune: args.flag("--prune"),
            restarted: args.flag("--restarted"),
            linger: args.seconds("--linger")?.unwrap_or(Duration::from_secs(5)),
            new_limit: args.number::<usize>("--new-limit")?.unwrap_or(50),
            wait_with_model: args
                .seconds("--wait-with-model")?
                .unwrap_or(Duration::from_secs(30)),
            home: settings::home(),
        })
    }
}

/// The service, over an encoder source and a computer, with its input as a channel.
pub struct Service<S: EncoderSource, H: Host> {
    indexer: Indexer<S, H>,
    options_prune: bool,
    linger: Duration,
    new_limit: usize,
    commands: Receiver<Command>,
    sink: Arc<dyn Sink>,
    shared: Arc<Shared>,
    changed: Vec<PathBuf>,
    /// More paths changed than `MAX_CHANGED`: the next sync looks at everything.
    changed_over: bool,
    held: sync::Held,
    last_missing: Option<(Vec<String>, Vec<String>)>,
    started: Instant,
    /// The structure level of the code index, when a code folder has it on.
    structure: Option<Structure>,
    /// The purpose level, when a code folder has it (and the structure level) on.
    purpose: Option<Purpose>,
    /// The level that describes documents, when this process manages the levels and there is a documents' index.
    describe: Option<Describe>,
}

/// What the loop does after the structure level had its turn.
enum StructureStep {
    /// It is done (or has nothing to do): the loop goes on to idle.
    Idle,
    /// It gave way to something: the loop looks again from the top.
    Again,
    /// The process ends with this code.
    Exit(i32),
}

/// The counts of one index: its files, those that can be searched, those waiting, its vectors.
pub fn counts_fields(writer: &store::Writer) -> Result<Map<String, Value>> {
    let counts = writer.counts()?;
    let mut out = Map::new();
    let (mut files, mut searchable, mut pending) = (0u64, 0u64, 0u64);
    for (_, state, n) in &counts.files {
        files += n;
        if matches!(state, State::Done | State::Partial) {
            searchable += n;
        }
        if *state == State::Pending {
            pending += n;
        }
    }
    out.insert("files".into(), files.into());
    out.insert("searchable".into(), searchable.into());
    out.insert("pending".into(), pending.into());
    out.insert("unfinished".into(), 0.into());
    out.insert("vectors".into(), counts.vectors.into());
    // New: contents found by their words that still wait for their vectors (the meaning stage).
    out.insert("meaning_waiting".into(), counts.owed.into());
    Ok(out)
}

/// Opens one index's store. A damaged one is put aside (the event says where) and a new one made.
fn open_store(
    dir: &Path,
    sc: &store::Config,
    side: Side,
    sink: &Arc<dyn Sink>,
) -> Result<store::Writer> {
    let opened = match store::Writer::open(dir, sc.clone()) {
        Err(store::Error::Corrupt { detail, set_aside }) => {
            sink.emit(&event(
                "error",
                json!({
                    "message": format!(
                        "The index was damaged ({detail}). The old one was put in {}; a new one starts",
                        set_aside.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
                    ),
                    "fatal": false, "kind": "damaged", "code": side.is_code(),
                    "set_aside": set_aside.as_ref().map(|p| p.display().to_string()),
                }),
            ));
            store::Writer::open(dir, sc.clone())?
        }
        other => other?,
    };
    let (writer, report) = opened;
    // Old set-aside copies deleted to keep to the limit: said, as each is a whole old index.
    for removed in &report.set_aside_removed {
        sink.emit(&event(
            "set_aside_removed",
            json!({"path": removed.display().to_string(), "code": side.is_code()}),
        ));
    }
    if let Some((path, reason)) = &report.set_aside {
        sink.emit(&event(
            "reindex",
            json!({
                "from": format!("{reason:?}"), "to": identity::fingerprint(),
                "set_aside": path.display().to_string(), "code": side.is_code(),
            }),
        ));
    }
    if report.tail_cut_bytes > 0 {
        sink.emit(&event(
            "recovered",
            json!({"tail_cut_bytes": report.tail_cut_bytes, "code": side.is_code()}),
        ));
    }
    Ok(writer)
}

fn with(mut fields: Map<String, Value>, more: Value) -> Value {
    if let Value::Object(more) = more {
        for (k, v) in more {
            fields.insert(k, v);
        }
    }
    Value::Object(fields)
}

/// The folders a prune keeps, each as it was given and, when the disk spells it differently, as the disk does (a link, `/var`
/// for `/private/var`, an accent the disk keeps precomposed): files were filed under the spelling of an earlier run, and a
/// file in a folder that is still chosen must not leave because of that. The Swift engine's prune keeps both spellings too.
fn kept_spellings<'a>(roots: impl Iterator<Item = &'a Path>) -> Vec<String> {
    let mut keep = Vec::new();
    for root in roots {
        keep.push(root.to_string_lossy().into_owned());
        if let Ok(real) = std::fs::canonicalize(root) {
            let real = real.to_string_lossy().into_owned();
            if !keep.contains(&real) {
                keep.push(real);
            }
        }
    }
    keep
}

impl<S: EncoderSource, H: Host> Service<S, H> {
    /// Opens the index and makes the service. A damaged index is put aside (the event says where) and a new one made.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        options: Options,
        source: S,
        host: H,
        sink: Arc<dyn Sink>,
        commands: Receiver<Command>,
        shared: Arc<Shared>,
    ) -> Result<Service<S, H>> {
        Self::open_managing(options, source, host, sink, commands, shared, true)
    }

    /// [`Service::open`] for a command that runs once and is not given the app's choices of what to understand (the
    /// command line's `index`): it leaves the structure level exactly as it finds it, files and all, so that a run
    /// without the choice does not delete what the app made.
    pub fn open_leaving_structure(
        options: Options,
        source: S,
        host: H,
        sink: Arc<dyn Sink>,
        commands: Receiver<Command>,
        shared: Arc<Shared>,
    ) -> Result<Service<S, H>> {
        Self::open_managing(options, source, host, sink, commands, shared, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_managing(
        options: Options,
        source: S,
        mut host: H,
        sink: Arc<dyn Sink>,
        commands: Receiver<Command>,
        shared: Arc<Shared>,
        manage_structure: bool,
    ) -> Result<Service<S, H>> {
        let sc = identity::store_config(&options.home);
        // The folders of the two indexes: main for documents, code for code. A side with no folder has no index.
        let mut sides = Vec::new();
        if !options.config.main.is_empty() || options.config.code.is_empty() {
            let mut cfg = options.config.clone();
            cfg.code.clear();
            sides.push((Side::Main, cfg));
        }
        if !options.config.code.is_empty() {
            let mut cfg = options.config.clone();
            cfg.main.clear();
            sides.push((Side::Code, cfg));
        }
        let clamped = options.limits.clamped(host.perf_cores());
        if !clamped.changes.is_empty() {
            sink.emit(&event(
                "limits",
                json!({"changes": clamped.changes.iter().map(ToString::to_string).collect::<Vec<_>>()}),
            ));
        }
        let mut st = Settings::new(
            clamped.limits,
            options.config.limits.clone(),
            options.home.clone(),
        );
        st.restarted = options.restarted;
        st.wait_with_model = options.wait_with_model;
        shared.backfill.store(options.backfill, Ordering::SeqCst);
        // A side whose folders were all taken away has no part in the run, but with a prune its files must go: they
        // would be found by search for ever. (The Swift engine prunes to nothing in the same case.)
        let no_folders = options.config.main.is_empty() && options.config.code.is_empty();
        if options.prune && no_folders {
            // A settings file that was lost or came out empty looks the same as a person who took every folder away,
            // and a prune would then empty both indexes. Nothing is removed until at least one folder is chosen.
            sink.emit(&event(
                "prune_skipped",
                json!({"message": "no folder is chosen, so nothing was removed from the indexes"}),
            ));
        } else if options.prune {
            for side in [Side::Main, Side::Code] {
                let dir = side.dir(&options.index);
                if !sides.iter().any(|(s, _)| *s == side) && dir.join("engine.sqlite").is_file() {
                    let mut writer = open_store(&dir, &sc, side, &sink)?;
                    // The store refuses an empty list to keep; a root that no file has keeps nothing.
                    let keep = vec!["/\u{0}no such folder".to_owned()];
                    let mut total = 0;
                    loop {
                        let n = writer.prune_outside(&keep, 1000)?;
                        total += n;
                        if n == 0 {
                            break;
                        }
                    }
                    // What no file points at any more goes too, as `tidy` does it.
                    while writer.purge_unreferenced(PURGE_STEP)?.contents == PURGE_STEP {}
                    writer.compact_if_over(COMPACT_OVER)?;
                    if total > 0 {
                        sink.emit(&event(
                            "pruned",
                            json!({"files": total, "code": side.is_code()}),
                        ));
                    }
                }
            }
        }
        let mut opened = Vec::new();
        for (side, cfg) in &sides {
            let dir = side.dir(&options.index);
            let writer = open_store(&dir, &sc, *side, &sink)?;
            let view = IndexView::open(&dir)?;
            opened.push((*side, writer, view, Plan::new(cfg)));
        }
        let code_dir = Side::Code.dir(&options.index);
        let structure = if !manage_structure {
            None
        } else if opened.iter().any(|(side, ..)| side.is_code()) {
            Structure::open(&code_dir, &options.config, &sink)
        } else {
            // No code folder is left: the level's files go with it. Not when no folder at all is chosen: a settings file
            // that was lost looks the same, and nothing is removed then.
            if !no_folders {
                structure::switch_off_said(&code_dir, &sink);
            }
            None
        };
        let purpose = if !manage_structure {
            None
        } else if opened.iter().any(|(side, ..)| side.is_code()) {
            Purpose::open(&code_dir, &options.config, &sink)
        } else {
            if !no_folders {
                purpose::switch_off_said(&code_dir, &sink);
            }
            None
        };
        // Off or on, the level has its turn: off, it takes away descriptions an earlier run wrote (and costs one read of a
        // note in the index when there are none).
        let describe = (manage_structure && opened.iter().any(|(side, ..)| *side == Side::Main))
            .then(|| Describe::new(options.config.describe_documents));
        let mut opened = opened.into_iter();
        let (first_side, writer, view, plan) = opened
            .next()
            .ok_or_else(|| Error::Settings("no folders".into()))?;
        let mut indexer = Indexer::new(
            writer,
            view,
            plan,
            st,
            host,
            source,
            sink.clone(),
            shared.clone(),
        );
        indexer.side = first_side;
        if let Some((side, writer, view, plan)) = opened.next() {
            indexer.add_side(side, writer, view, plan);
        }
        Ok(Service {
            indexer,
            options_prune: options.prune,
            linger: options.linger,
            new_limit: options.new_limit,
            commands,
            sink,
            shared,
            changed: Vec::new(),
            changed_over: false,
            held: sync::Held::default(),
            last_missing: None,
            started: Instant::now(),
            structure,
            purpose,
            describe,
        })
    }

    /// What the rests the governor asked for came to.
    pub fn rests(&self) -> crate::host::Rests {
        self.indexer.host.rests()
    }

    /// The indexer, for tests.
    pub fn indexer(&mut self) -> &mut Indexer<S, H> {
        &mut self.indexer
    }

    fn say(&self, name: &str, fields: Value) {
        self.sink.emit(&event(name, fields));
    }

    /// The counts of both indexes: `files`, `searchable`, `pending`, `vectors` for documents, the same with `code_` for
    /// code.
    fn counts(&mut self) -> Map<String, Value> {
        let here = self.indexer.side;
        let mut out = Map::new();
        for name in [
            "files",
            "searchable",
            "pending",
            "unfinished",
            "vectors",
            "meaning_waiting",
        ] {
            out.insert(name.into(), 0.into());
            out.insert(format!("code_{name}"), 0.into());
        }
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            let prefix = if side.is_code() { "code_" } else { "" };
            match counts_fields(&self.indexer.writer) {
                Ok(fields) => {
                    for (name, value) in fields {
                        out.insert(format!("{prefix}{name}"), value);
                    }
                }
                Err(e) => {
                    // Not 0: a count that couldn't be read is left out, and said.
                    for name in [
                        "files",
                        "searchable",
                        "pending",
                        "unfinished",
                        "vectors",
                        "meaning_waiting",
                    ] {
                        out.remove(&format!("{prefix}{name}"));
                    }
                    self.sink.emit(&event(
                        "error",
                        json!({"message": format!("couldn't count the files: {e}"), "fatal": false, "code": side.is_code()}),
                    ));
                }
            }
        }
        self.indexer.activate(here);
        if let Some(st) = &self.structure {
            // Only where the level is on, so a reader that does not know it never sees it.
            out.insert(
                "code_structure".into(),
                json!({"done": st.done, "waiting": st.waiting}),
            );
        }
        if let Some(pu) = &self.purpose {
            out.insert(
                "code_purpose".into(),
                json!({"done": pu.done, "waiting": pu.waiting}),
            );
        }
        out
    }

    /// Takes in what stdin said. Returns true when told to stop.
    fn drain(&mut self, wait: Option<Duration>) -> (bool, bool) {
        let mut got = false;
        let mut first = true;
        loop {
            let next = match (first, wait) {
                (true, Some(w)) => match self.commands.recv_timeout(w) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => {
                        self.shared.stop.stop();
                        None
                    }
                },
                _ => self.commands.try_recv().ok(),
            };
            first = false;
            let Some(command) = next else { break };
            got = true;
            match command {
                Command::Sync => self.shared.sync.store(true, Ordering::SeqCst),
                Command::Stop => self.shared.stop.stop(),
                Command::Backfill(on) => self.shared.backfill.store(on, Ordering::SeqCst),
                Command::Changed(paths) => self.queue_changed(paths),
            }
        }
        (self.shared.stop.is_stopped(), got)
    }

    fn report_places(&mut self, summary: &SyncSummary) {
        let now = (summary.missing.clone(), summary.unreadable.clone());
        let changed = match &self.last_missing {
            Some(last) => *last != now,
            None => !(now.0.is_empty() && now.1.is_empty()),
        };
        if changed {
            self.say(
                "missing",
                json!({"folders": now.0, "unreadable": now.1, "code": false}),
            );
        }
        self.last_missing = Some(now);
        if !summary.held.is_empty() {
            self.say(
                "held_folders",
                json!({"folders": summary.held, "message": "This folder looks empty; keeping what was found before"}),
            );
        }
        for problem in &summary.problems {
            self.say(
                "error",
                json!({"message": problem, "fatal": false, "kind": "settings"}),
            );
        }
        if let Some(why) = &summary.incomplete {
            self.say(
                "error",
                json!({"message": format!("sync failed: {why}"), "fatal": false}),
            );
        }
    }

    fn after_sync(&mut self, summary: SyncSummary, started: Instant, was_changed: bool) {
        self.report_places(&summary);
        self.indexer.sync_done();
        let code = self.indexer.side.is_code();
        let fresh = was_changed || summary.queued.len() <= self.new_limit;
        self.indexer.paths_moved(&summary.moves);
        if fresh {
            self.indexer.mark_fresh(summary.queued.iter().cloned());
        }
        let started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
            - started.elapsed().as_secs_f64();
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut fields = summary.fields();
        if let Value::Object(map) = &mut fields {
            map.insert("ms".into(), ms.into());
            map.insert("started".into(), started_at.into());
            map.insert("changed_paths".into(), was_changed.into());
        }
        let counts = self.counts();
        let new = if fresh { summary.queued.len() } else { 0 };
        let fields = with(
            counts,
            Value::Object(with_value(&fields, json!({"code": code, "new": new}))),
        );
        self.sink.emit(&event("sync", fields));
    }

    /// Takes out what no file points at any more (a deleted or edited file's old content), a hundred contents at a time
    /// with a look at `stop` between steps, then makes the vector file smaller when over a quarter of it is dead.
    pub fn tidy(&mut self) -> Result<()> {
        let mut removed = 0;
        loop {
            if self.shared.stop.is_stopped() {
                return Ok(());
            }
            let step = self.indexer.writer.purge_unreferenced(PURGE_STEP)?;
            removed += step.contents;
            if step.contents < PURGE_STEP {
                break;
            }
        }
        if removed > 0
            && self.indexer.side.is_code()
            && let Some(st) = self.structure.as_mut()
        {
            st.contents_removed();
        }
        if removed > 0
            && self.indexer.side.is_code()
            && let Some(pu) = self.purpose.as_mut()
        {
            pu.contents_removed();
        }
        let compacted = self.indexer.writer.compact_if_over(COMPACT_OVER)?.is_some();
        if removed > 0 || compacted {
            self.say(
                "tidied",
                json!({"contents": removed, "compacted": compacted}),
            );
        }
        Ok(())
    }

    /// Looks at every folder again and queues what that finds.
    pub fn sync_all(&mut self) -> Result<()> {
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            self.sync_side_all()?;
        }
        Ok(())
    }

    fn sync_side_all(&mut self) -> Result<()> {
        let started = Instant::now();
        self.say(
            "scanning",
            json!({"checked": 0, "code": self.indexer.side.is_code()}),
        );
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let summary = sync::full(
            &mut self.indexer.writer,
            &self.indexer.view,
            &self.indexer.plan,
            &mut self.held,
            Instant::now(),
            &cancel,
        )?;
        self.after_sync(summary, started, false);
        self.tidy()
    }

    /// Takes note of paths that changed, as a `changed` line does; the next sync looks at only these.
    pub fn queue_changed(&mut self, paths: Vec<PathBuf>) {
        if !self.changed_over {
            self.changed.extend(paths);
            if self.changed.len() > MAX_CHANGED {
                // Too many to look at one by one: everything is looked at instead.
                self.changed.clear();
                self.changed_over = true;
            }
        }
        self.shared.sync.store(true, Ordering::SeqCst);
    }

    /// Looks at the paths that changed, and queues what that finds.
    pub fn sync_changed(&mut self) -> Result<()> {
        let paths: Vec<PathBuf> = std::mem::take(&mut self.changed)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            self.sync_side_changed(&paths)?;
        }
        Ok(())
    }

    fn sync_side_changed(&mut self, paths: &[PathBuf]) -> Result<()> {
        let started = Instant::now();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let summary = sync::changed(
            &mut self.indexer.writer,
            &self.indexer.view,
            &self.indexer.plan,
            paths,
            &mut self.held,
            Instant::now(),
            &cancel,
        )?;
        self.after_sync(summary, started, true);
        self.tidy()
    }

    fn prune(&mut self) -> Result<()> {
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            self.prune_side()?;
        }
        Ok(())
    }

    fn prune_side(&mut self) -> Result<()> {
        let keep = kept_spellings(self.indexer.plan.roots());
        if keep.is_empty() {
            return Ok(());
        }
        let mut total = 0;
        loop {
            let n = self.indexer.writer.prune_outside(&keep, 1000)?;
            total += n;
            if n == 0 {
                break;
            }
        }
        if total > 0 {
            self.say(
                "pruned",
                json!({"files": total, "code": self.indexer.side.is_code()}),
            );
        }
        Ok(())
    }

    fn finish(&mut self, status: i32, reason: &str) -> i32 {
        self.indexer.drop_model();
        // Tells a supervisor whether this process got anywhere (see `supervise::Backoff`).
        if let Some(path) = std::env::var_os(crate::supervise::PROGRESS_VARIABLE) {
            // A file whose words were committed and a content whose vectors were: both are progress.
            let finished: usize =
                self.indexer.stats.states.values().sum::<usize>() + self.indexer.stats.paid;
            // The supervisor made the file; it is written into, never made and never reached through a link.
            if let Err(e) = crate::supervise::write_progress(Path::new(&path), finished) {
                self.say(
                    "error",
                    json!({"message": format!("couldn't say how far this process got: {e}"), "fatal": false}),
                );
            }
        }
        let mut fields = json!({"reason": reason, "status": status});
        if let Value::Object(map) = &mut fields {
            map.insert(
                "seconds".into(),
                (self.started.elapsed().as_secs_f64() * 10.0)
                    .round()
                    .div_euclid(10.0)
                    .into(),
            );
        }
        self.say("exit", fields);
        status
    }

    fn summary_event(&mut self, before: &std::collections::HashMap<String, usize>) {
        let stats = &self.indexer.stats;
        let mut states = Map::new();
        for (state, n) in &stats.states {
            let delta = n - before.get(state).copied().unwrap_or(0);
            if delta > 0 {
                states.insert(state.clone(), delta.into());
            }
        }
        if states.is_empty() {
            return;
        }
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let rests = self.indexer.host.rests();
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        self.say(
            "summary",
            json!({
                "new": false, "states": states, "code": false, "ms": ms,
                "stats": {
                    "batches": stats.batches, "encoded": stats.encoded, "tokens": stats.tokens,
                    "duplicates": stats.duplicates, "commits": stats.commits,
                    "busy_ms": u64::try_from(stats.busy.as_millis()).unwrap_or(u64::MAX),
                    "model_loaded": stats.model_loaded,
                    "rests": rests.count,
                    "rests_asked_ms": millis(rests.asked),
                    "rests_slept_ms": millis(rests.slept),
                    "rests_worst_over_ms": millis(rests.worst_overshoot),
                },
            }),
        );
    }

    /// One sync and all the indexing it asks for, then the end (`index`). Events go to the sink as they do from the
    /// service.
    pub fn once(&mut self) -> Result<(SyncSummary, RunEnd)> {
        if self.options_prune {
            self.prune()?;
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut total = SyncSummary::default();
        let mut end = RunEnd::Done;
        // `index` is for everything: every file counts as fresh, without a list of them.
        self.indexer.all_fresh = true;
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            let summary = sync::full(
                &mut self.indexer.writer,
                &self.indexer.view,
                &self.indexer.plan,
                &mut self.held,
                Instant::now(),
                &cancel,
            )?;
            self.report_places(&summary);
            self.indexer.sync_done();
            self.tidy()?;
            total.add(&summary);
        }
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            let before = self.indexer.stats.states.clone();
            if self.indexer.has_work()? {
                if !self.indexer.source.available() {
                    return Err(Error::ModelMissing(PathBuf::from("the text model")));
                }
                end = self.indexer.run()?;
                self.summary_event(&before);
                if !matches!(end, RunEnd::Done | RunEnd::BackfillOff | RunEnd::SyncWanted) {
                    break;
                }
            }
        }
        self.indexer.drop_model();
        Ok((total, end))
    }

    /// What a run has done so far: files finished and commits made.
    fn progress_mark(&self) -> (usize, usize) {
        (
            self.indexer.stats.states.values().sum::<usize>() + self.indexer.stats.paid,
            self.indexer.stats.commits,
        )
    }

    /// Whether either index has work, and the side to start with: fresh files on either side first, then the backlog.
    /// Work is a file to read and cut, or, when `model` is there, a content that owes its vectors: without a model only
    /// the words can be made.
    fn side_with_work(&mut self, model: bool) -> Result<Option<(Side, bool)>> {
        let here = self.indexer.side;
        let mut backlog = None;
        let mut found = None;
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            let work = if model {
                self.indexer.has_work()?
            } else {
                self.indexer.has_pending()?
            };
            if work {
                if self.indexer.has_fresh()? {
                    found = Some((side, true));
                    break;
                }
                backlog.get_or_insert((side, false));
            }
        }
        let found = found.or(backlog);
        match found {
            Some((side, _)) => self.indexer.activate(side),
            None => self.indexer.activate(here),
        }
        Ok(found)
    }

    /// Whether a content owes its vectors on either index, and this process may pay it (backfill is on, or a person just
    /// changed the file it came from): the work that waits for a model that isn't there.
    fn vectors_wait_for_model(&mut self, backfill: bool) -> Result<bool> {
        let here = self.indexer.side;
        let mut wait = false;
        for side in self.indexer.sides() {
            self.indexer.activate(side);
            if self.indexer.writer.has_owed()? && (backfill || self.indexer.has_fresh()?) {
                wait = true;
                break;
            }
        }
        self.indexer.activate(here);
        Ok(wait)
    }

    /// One pass of the structure level over the code index, as the loop runs it (a test runs one without the loop).
    /// `Idle` when there is no level.
    pub fn structure_pass(&mut self) -> Result<RunEnd> {
        let Some(mut st) = self.structure.take() else {
            return Ok(RunEnd::Done);
        };
        let here = self.indexer.side;
        self.indexer.activate(Side::Code);
        let end = self.indexer.structure_pass(&mut st);
        self.indexer.activate(here);
        self.structure = Some(st);
        end
    }

    /// The structure level, when a code folder has it on.
    pub fn structure(&self) -> Option<&Structure> {
        self.structure.as_ref()
    }

    /// The structure level's turn: one pass over the code index. See `structure.rs`.
    fn structure_step(&mut self) -> Result<StructureStep> {
        if self.structure.is_none() {
            return Ok(StructureStep::Idle);
        }
        let end = self.structure_pass();
        self.step_after(end)
    }

    /// One pass of the purpose level over the code index, as the loop runs it (a test runs one without the loop).
    /// `Done` when there is no level.
    pub fn purpose_pass(&mut self) -> Result<RunEnd> {
        let Some(mut pu) = self.purpose.take() else {
            return Ok(RunEnd::Done);
        };
        let here = self.indexer.side;
        self.indexer.activate(Side::Code);
        let end = self.indexer.purpose_pass(&mut pu);
        self.indexer.activate(here);
        self.purpose = Some(pu);
        end
    }

    /// The purpose level, when a code folder has it on.
    pub fn purpose(&self) -> Option<&Purpose> {
        self.purpose.as_ref()
    }

    /// Gives the purpose level its language model (without one it does nothing). A no-op when no folder has the level on.
    pub fn set_purpose_source(&mut self, source: Box<dyn purpose::SummarySource>) {
        if let Some(pu) = self.purpose.as_mut() {
            pu.set_source(source);
        }
    }

    /// The purpose level's turn: after the structure level's, and only when it caught up and nothing is waiting.
    fn purpose_step(&mut self) -> Result<StructureStep> {
        if self.purpose.is_none() {
            return Ok(StructureStep::Idle);
        }
        let end = self.purpose_pass();
        self.step_after(end)
    }

    /// One pass of the describe-documents level over the documents' index, as the loop runs it (a test runs one without the
    /// loop). `Done` when there is no level.
    pub fn describe_pass(&mut self) -> Result<RunEnd> {
        let Some(mut d) = self.describe.take() else {
            return Ok(RunEnd::Done);
        };
        let here = self.indexer.side;
        self.indexer.activate(Side::Main);
        let end = self.indexer.describe_pass(&mut d);
        self.indexer.activate(here);
        self.describe = Some(d);
        end
    }

    /// The describe-documents level, when this process has it.
    pub fn describe(&self) -> Option<&Describe> {
        self.describe.as_ref()
    }

    /// Gives the describe-documents level its language model (without one it does nothing).
    pub fn set_describe_source(&mut self, source: Box<dyn describe::DescribeSource>) {
        if let Some(d) = self.describe.as_mut() {
            d.set_source(source);
        }
    }

    /// The describe-documents level's turn, after the purpose level's. A pass that stored descriptions asks the loop to
    /// look again, so that the meaning stage gives them their vectors (with the model already let go) and the next pass
    /// goes on.
    fn describe_step(&mut self) -> Result<StructureStep> {
        if self.describe.is_none() {
            return Ok(StructureStep::Idle);
        }
        let end = self.describe_pass();
        let wrote = self.describe.as_ref().is_some_and(|d| d.wrote);
        Ok(match self.step_after(end)? {
            StructureStep::Idle if wrote => StructureStep::Again,
            other => other,
        })
    }

    /// What the loop does after a level's pass ended as it did.
    fn step_after(&mut self, end: Result<RunEnd>) -> Result<StructureStep> {
        Ok(match end? {
            RunEnd::Done => StructureStep::Idle,
            RunEnd::SyncWanted | RunEnd::BackfillOff => StructureStep::Again,
            RunEnd::Stopped => StructureStep::Exit(self.finish(exit::DONE, "stop")),
            RunEnd::Restart => {
                self.say(
                    "restart",
                    json!({"why": governor::Why::OverMemoryLimit.to_string(), "reason": "memory"}),
                );
                StructureStep::Exit(self.finish(exit::RESTART, "restart"))
            }
            RunEnd::WaitedLong => {
                self.say("restart", json!({"why": "Waiting with the model loaded; a fresh process waits without it", "reason": "waited"}));
                StructureStep::Exit(self.finish(exit::WAITED, "waited"))
            }
            RunEnd::GovernorStop(why) => {
                self.say("stop", json!({"why": why}));
                StructureStep::Exit(self.finish(exit::STOPPED, "stop"))
            }
        })
    }

    /// The loop. Returns the exit code.
    pub fn serve(&mut self) -> Result<i32> {
        // This thread reads the files' plan and encodes: it is the one to put behind the person's work. Utility, not
        // background: background runs on the efficiency cores with late timers, and the governor then picks small
        // batches and every rest overshoots (measured 2026-12-11, DECISIONS 10). Done here, not in `run`, so a test
        // can see the class the encoder runs at.
        if let Err(e) = governor::lower_priority(governor::Scope::ThreadUtility) {
            self.say(
                "error",
                json!({"message": format!("couldn't lower this program's priority: {e}"), "fatal": false}),
            );
        }
        if self.options_prune {
            self.prune()?;
        }
        let mut sync_due = true;
        loop {
            let (stop, _) = self.drain(None);
            if stop {
                return Ok(self.finish(exit::DONE, "stop"));
            }
            if sync_due || self.shared.sync.load(Ordering::SeqCst) {
                self.shared.sync.store(false, Ordering::SeqCst);
                if sync_due {
                    sync_due = false;
                    self.changed.clear();
                    self.changed_over = false;
                    self.sync_all()?;
                } else if self.changed.is_empty() || self.changed_over {
                    self.changed.clear();
                    self.changed_over = false;
                    self.sync_all()?;
                } else {
                    self.sync_changed()?;
                }
                continue;
            }
            let model = self.indexer.source.available();
            let found = self.side_with_work(model)?;
            let backfill = self.shared.backfill.load(Ordering::SeqCst);
            let work = found.is_some();
            let fresh_waiting = found.is_some_and(|(_, fresh)| fresh);
            // Words need no model. What is left once they are made is the vectors, and they wait for it.
            if !model && !work && self.vectors_wait_for_model(backfill)? {
                let counts = self.counts();
                self.sink
                    .emit(&event("waiting", with(counts, json!({"for": "model"}))));
                return Ok(self.finish(exit::DONE, "model"));
            }
            if work && (backfill || fresh_waiting) {
                let before = self.indexer.stats.states.clone();
                let mark = self.progress_mark();
                let end = self.indexer.run();
                self.summary_event(&before);
                match end? {
                    RunEnd::Done | RunEnd::BackfillOff | RunEnd::SyncWanted => {
                        // A run that finished no file and made no commit, with nothing new asked for, would be asked
                        // again at once with the same answer.
                        if self.progress_mark() == mark
                            && !self.shared.sync.load(Ordering::SeqCst)
                            && self.indexer.host.pause(NO_WORK_PAUSE, &self.shared.stop)
                                == governor::Waited::Stopped
                        {
                            return Ok(self.finish(exit::DONE, "stop"));
                        }
                    }
                    RunEnd::Stopped => return Ok(self.finish(exit::DONE, "stop")),
                    RunEnd::Restart => {
                        self.say("restart", json!({"why": governor::Why::OverMemoryLimit.to_string(), "reason": "memory"}));
                        return Ok(self.finish(exit::RESTART, "restart"));
                    }
                    RunEnd::WaitedLong => {
                        self.say("restart", json!({"why": "Waiting with the model loaded; a fresh process waits without it", "reason": "waited"}));
                        return Ok(self.finish(exit::WAITED, "waited"));
                    }
                    RunEnd::GovernorStop(why) => {
                        self.say("stop", json!({"why": why}));
                        return Ok(self.finish(exit::STOPPED, "stop"));
                    }
                }
                continue;
            }
            // Nothing to do now: let go of the model. The structure level goes last: only with nothing waiting on either
            // side and backfill on, and it gives way at once to anything that comes.
            self.indexer.drop_model();
            if !work && self.shared.backfill.load(Ordering::SeqCst) {
                match self.structure_step()? {
                    StructureStep::Idle => {}
                    StructureStep::Again => continue,
                    StructureStep::Exit(code) => return Ok(code),
                }
                match self.purpose_step()? {
                    StructureStep::Idle => {}
                    StructureStep::Again => continue,
                    StructureStep::Exit(code) => return Ok(code),
                }
                match self.describe_step()? {
                    StructureStep::Idle => {}
                    StructureStep::Again => continue,
                    StructureStep::Exit(code) => return Ok(code),
                }
            }
            // Say so, and wait a little for more.
            let counts = self.counts();
            for side in self.indexer.sides() {
                self.indexer.activate(side);
                self.indexer.pass = (0, 0);
            }
            self.sink.emit(&event("idle", Value::Object(counts)));
            let (stop, got) = self.drain(Some(self.linger));
            if stop {
                return Ok(self.finish(exit::DONE, "stop"));
            }
            if !got && !self.shared.sync.load(Ordering::SeqCst) {
                return Ok(self.finish(exit::DONE, "idle"));
            }
        }
    }
}

fn with_value(base: &Value, more: Value) -> Map<String, Value> {
    let mut out = match base {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    if let Value::Object(more) = more {
        for (k, v) in more {
            out.insert(k, v);
        }
    }
    out
}

/// Starts a thread that turns stdin lines into commands. Sets the flags the running indexer looks at at once, so a
/// `stop` is seen between two batches and not at the next command check. A line over `lines::MAX_LINE` is skipped and
/// said in an `error` event.
pub fn read_stdin(shared: Arc<Shared>, sink: Arc<dyn Sink>) -> Receiver<Command> {
    let (tx, rx) = mpsc::sync_channel(COMMAND_QUEUE);
    std::thread::spawn(move || stdin_loop(&shared, &tx, sink.as_ref()));
    rx
}

fn stdin_loop(shared: &Shared, tx: &SyncSender<Command>, sink: &dyn Sink) {
    let mut input = std::io::stdin().lock();
    loop {
        let line = match crate::lines::read_line(&mut input, crate::lines::MAX_LINE) {
            Ok(crate::lines::Line::Text(line)) => line,
            Ok(crate::lines::Line::TooLong { .. }) => {
                sink.emit(&event(
                    "error",
                    json!({"message": "a command line was longer than 1 MB and was skipped", "fatal": false}),
                ));
                continue;
            }
            Ok(crate::lines::Line::End) | Err(_) => break,
        };
        let Some(command) = parse_command(&line) else {
            continue;
        };
        match &command {
            Command::Stop => shared.stop.stop(),
            Command::Backfill(on) => shared.backfill.store(*on, Ordering::SeqCst),
            Command::Sync | Command::Changed(_) => shared.sync.store(true, Ordering::SeqCst),
        }
        if tx.send(command).is_err() {
            break;
        }
    }
    // The end of the input (the program that started us went away) is a stop.
    shared.stop.stop();
    let _ = tx.send(Command::Stop);
}

/// How often an index held by another process is tried again.
const OTHER_PROCESS_RETRY: Duration = Duration::from_secs(5);

/// Another process may be writing to the index (the one a restart is replacing is still ending, or a second copy of
/// the program runs). Waits, saying so once, and tries again every 5 seconds: not a crash. False when stopped meanwhile.
fn wait_for_other_process(options: &Options, sink: &Arc<dyn Sink>, shared: &Shared) -> bool {
    let mut said = false;
    loop {
        let mut busy = false;
        for side in [Side::Main, Side::Code] {
            let dir = side.dir(&options.index);
            if !dir.join("engine.sqlite").is_file() {
                continue;
            }
            // The writer's lock file, looked at and let go at once: nothing of the index is opened or changed.
            if let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join("writer.lock"))
                && matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
            {
                busy = true;
            }
        }
        if !busy {
            return true;
        }
        if !said {
            said = true;
            sink.emit(&event("waiting", json!({"for": "other process"})));
        }
        let until = Instant::now() + OTHER_PROCESS_RETRY;
        while Instant::now() < until {
            if shared.stop.is_stopped() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if shared.stop.is_stopped() {
            return false;
        }
    }
}

/// `index-service` with the real model and computer.
pub fn run(args: &Args, sink: Arc<dyn Sink>) -> Result<i32> {
    let options = Options::from_args(args)?;
    let models = args.models()?;
    let processor_only = args.value("--device") == Some("cpu")
        || std::env::var("DIGUP_DEVICE").is_ok_and(|d| d == "cpu");
    let source = LlamaSource::new(models, processor_only);
    // The purpose level's model is where the config says (the app downloads it only when a folder asks for the level).
    let purpose_source =
        purpose::LlamaSummarySource::new(options.config.purpose_model.clone(), processor_only);
    // The describe-documents level uses the same file.
    let describe_source =
        describe::LlamaDescribeSource::new(options.config.purpose_model.clone(), processor_only);
    let shared = Arc::new(Shared::default());
    crate::supervise::watch_parent(shared.clone());
    {
        // Nobody reads the events any more: stop in order (what is whole is committed), and end with 0.
        let stop = shared.clone();
        sink.on_closed(Box::new(move || stop.stop.stop()));
    }
    let commands = read_stdin(shared.clone(), sink.clone());
    if !wait_for_other_process(&options, &sink, &shared) {
        // Stopped while waiting.
        sink.emit(&event(
            "exit",
            json!({"reason": "stop", "status": exit::DONE}),
        ));
        return Ok(exit::DONE);
    }
    let mut service = Service::open(
        options,
        source,
        RealHost::new(),
        sink.clone(),
        commands,
        shared,
    )?;
    service.set_purpose_source(Box::new(purpose_source));
    service.set_describe_source(Box::new(describe_source));
    service.serve()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_original_commands_are_read() {
        assert_eq!(parse_command("sync"), Some(Command::Sync));
        assert_eq!(parse_command("sync code"), Some(Command::Sync));
        assert_eq!(parse_command("  stop \n"), Some(Command::Stop));
        assert_eq!(parse_command("backfill on"), Some(Command::Backfill(true)));
        assert_eq!(
            parse_command("backfill off"),
            Some(Command::Backfill(false))
        );
    }

    #[test]
    fn changed_carries_a_list_of_paths() {
        assert_eq!(
            parse_command(r#"changed ["/a/b.py", "/a/c d"]"#),
            Some(Command::Changed(vec![
                PathBuf::from("/a/b.py"),
                PathBuf::from("/a/c d")
            ]))
        );
        assert_eq!(
            parse_command(r#"changed {"paths": ["/x"]}"#),
            Some(Command::Changed(vec![PathBuf::from("/x")]))
        );
    }

    #[test]
    fn a_changed_list_over_the_limit_is_a_sync() {
        let paths: Vec<String> = (0..=MAX_CHANGED).map(|n| format!("\"/a/{n}\"")).collect();
        let line = format!("changed [{}]", paths.join(","));
        assert_eq!(parse_command(&line), Some(Command::Sync));
    }

    #[test]
    fn what_nobody_knows_is_nothing() {
        assert_eq!(parse_command("backfill maybe"), None);
        assert_eq!(parse_command("changed not-json"), None);
        assert_eq!(parse_command(""), None);
    }
}
