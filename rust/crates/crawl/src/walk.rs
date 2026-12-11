//! Walking the chosen folders.
//!
//! `ignore`'s parallel walker lists the folders (two threads at most, no link followed, none of its own filters on);
//! every decision is `plan::RootRun`'s. A file is looked at (`lstat`) only after its name, the patterns, git and the
//! chosen types have said it is wanted, so most of a tree costs a directory listing and nothing more.

use crate::count::CountSink;
use crate::files::{AddError, FileId, FileList, FileRef, Found};
use crate::fsinfo::type_key;
use crate::plan::{DirVerdict, FileVerdict, Mode, NameVerdict, Plan, Problem, RootRun};
use engine::kinds::{self, FileKind};
use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// The cancellation flag is looked at at least this often (AGENTS.md: every 100 entries).
pub const CANCEL_CHECK_EVERY: u32 = 100;

/// A folder is not walked deeper than this. A tree this deep is a loop through a mount or a hard-linked folder.
pub const MAX_DEPTH: usize = 128;

/// At most this many places are named unavailable; past it the whole chosen folder is.
const UNAVAILABLE_LARGEST: usize = 10_000;

/// A count per reason.
pub type Counts = BTreeMap<&'static str, u64>;

/// How a crawl ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    /// Everything that could be listed was.
    Complete,
    /// Stopped on request. What was found is true but not all of it.
    Cancelled,
    /// Stopped at `Limits::max_files`.
    TooMany,
}

/// Why a place could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Not there (a disk that is not connected, a folder that was removed).
    Missing,
    /// There, but not for this program (permissions, the system's privacy settings).
    Unreadable,
    /// There, but not a folder.
    NotAFolder,
    /// A path that is not text, so it can't be kept.
    NotText,
    /// A folder below the depth limit ([`MAX_DEPTH`]): what is in it was not looked at.
    TooDeep,
}

/// A place whose contents could not be seen. Files known there are neither new nor gone: they are not known to be
/// anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable {
    /// The folder (or the file, when only that one could not be looked at).
    pub path: PathBuf,
    /// Why.
    pub why: Why,
}

/// What happened in one chosen folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootReport {
    /// The folder.
    pub root: PathBuf,
    /// Files kept.
    pub kept: u64,
    /// Files left out, by reason.
    pub skipped: Counts,
    /// Folders not walked into, by reason.
    pub skipped_folders: Counts,
    /// The folder was there to be read.
    pub readable: bool,
}

/// The result of a crawl: the files to read, and what was left out and why.
pub struct Crawl {
    pub(crate) files: FileList,
    /// Files left out, by reason, over all folders.
    pub skipped: Counts,
    /// Folders not walked into, by reason, over all folders.
    pub skipped_folders: Counts,
    /// Places that could not be read.
    pub unavailable: Vec<Unavailable>,
    /// Per chosen folder.
    pub roots: Vec<RootReport>,
    /// How it ended.
    pub completion: Completion,
    /// What in the config could not be used.
    pub problems: Vec<Problem>,
    /// `.gitignore` files over 64 KB that were not read.
    pub ignore_files_too_big: usize,
    /// Files known to be in the cloud, not downloaded (macOS `SF_DATALESS`), which a crawl leaves out but a [`compare`]
    /// keeps when they are known and the same. Sorted by path. At most [`CLOUD_LARGEST`]; past that the chosen folder is
    /// unavailable.
    pub(crate) in_cloud: Vec<InCloud>,
    /// What the stricter rules read that looser ones would have left out: bundle-like folder names, `bin`, `packages`,
    /// versioned file names.
    pub brought_back: Counts,
    /// Entries looked at, files and folders.
    pub entries_checked: u64,
    /// The devices the kept files and the chosen folders are on, sorted.
    pub(crate) devices: Vec<u64>,
}

impl Crawl {
    /// The kept files.
    pub fn files(&self) -> &FileList {
        &self.files
    }

    /// One kept file.
    pub fn file(&self, id: FileId) -> Option<FileRef<'_>> {
        self.files.get(id)
    }

    /// Every kept file was listed: nothing was cancelled or cut off.
    pub fn is_complete(&self) -> bool {
        self.completion == Completion::Complete
    }

    /// Whether `path` is at or under a place that could not be read.
    pub fn is_unavailable(&self, path: &Path) -> bool {
        self.unavailable
            .iter()
            .any(|place| path.starts_with(&place.path))
    }

    /// `known` is in the cloud now, and was the same size and modified time when it was read.
    pub(crate) fn is_known_in_cloud(&self, known: &crate::Known) -> bool {
        self.in_cloud
            .binary_search_by(|item| item.path.as_path().cmp(&known.path))
            .ok()
            .and_then(|index| self.in_cloud.get(index))
            .is_some_and(|item| item.size == known.size && item.mtime_ns == known.mtime_ns)
    }

    pub(crate) fn empty(completion: Completion) -> Crawl {
        Crawl {
            files: FileList::default(),
            skipped: Counts::new(),
            skipped_folders: Counts::new(),
            unavailable: Vec::new(),
            roots: Vec::new(),
            completion,
            problems: Vec::new(),
            ignore_files_too_big: 0,
            in_cloud: Vec::new(),
            brought_back: Counts::new(),
            entries_checked: 0,
            devices: Vec::new(),
        }
    }
}

/// A file in the cloud that was left out: what is needed to tell later whether it is the file the index knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InCloud {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
}

/// At most this many files in the cloud are remembered.
pub(crate) const CLOUD_LARGEST: usize = 100_000;

/// A file of a main folder, held until the walk is over (a code project is only known by what is in it).
struct MainFile {
    path: String,
    stat: crate::fsinfo::Stat,
    kind: FileKind,
}

/// What the threads of one walk put together.
#[derive(Default)]
pub(crate) struct Tally {
    pub skipped: Counts,
    pub skipped_folders: Counts,
    pub unavailable: Vec<Unavailable>,
    /// More places than may be listed were unreadable (or more files in the cloud than may be remembered): the whole
    /// chosen folder counts as unavailable.
    pub overflow: bool,
    pub in_cloud: Vec<InCloud>,
    pub checked: u64,
    pub kept: u64,
}

impl Tally {
    /// Notes a place that could not be read. Past [`UNAVAILABLE_LARGEST`] the place is not kept (the list must not
    /// grow without limit) and `overflow` says so: the whole chosen folder is then unavailable.
    pub(crate) fn note_unavailable(&mut self, place: Unavailable) {
        if self.unavailable.len() < UNAVAILABLE_LARGEST {
            self.unavailable.push(place);
        } else {
            self.overflow = true;
        }
    }

    /// Notes a file in the cloud, up to [`CLOUD_LARGEST`] (then `overflow`).
    fn note_in_cloud(&mut self, path: &Path, stat: &crate::fsinfo::Stat) {
        if self.in_cloud.len() < CLOUD_LARGEST {
            self.in_cloud.push(InCloud {
                path: path.to_path_buf(),
                size: stat.size,
                mtime_ns: stat.mtime_ns,
            });
        } else {
            self.overflow = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn merge_for_test(&mut self, other: Tally, root: &Path) {
        self.merge(other, root);
    }

    fn merge(&mut self, other: Tally, root: &Path) {
        for (reason, count) in other.skipped {
            *self.skipped.entry(reason).or_default() += count;
        }
        for (reason, count) in other.skipped_folders {
            *self.skipped_folders.entry(reason).or_default() += count;
        }
        self.unavailable.extend(other.unavailable);
        self.in_cloud.extend(other.in_cloud);
        self.overflow |= other.overflow || self.in_cloud.len() > CLOUD_LARGEST;
        if self.overflow || self.unavailable.len() > UNAVAILABLE_LARGEST {
            self.overflow = true;
            self.in_cloud.clear();
            self.unavailable = vec![Unavailable {
                path: root.to_path_buf(),
                why: Why::Unreadable,
            }];
        }
        self.checked += other.checked;
        self.kept += other.kept;
    }
}

/// Where the files go.
pub(crate) struct Collector {
    files: Mutex<FileList>,
    limit: usize,
    main: Mutex<Vec<MainFile>>,
    project_dirs: Mutex<HashSet<PathBuf>>,
    truncated: AtomicBool,
}

impl Collector {
    pub fn new(limit: usize) -> Self {
        Collector {
            files: Mutex::new(FileList::default()),
            limit,
            main: Mutex::new(Vec::new()),
            project_dirs: Mutex::new(HashSet::new()),
            truncated: AtomicBool::new(false),
        }
    }

    fn keep(&self, found: &Found<'_>) -> Result<(), AddError> {
        match self.files.lock() {
            Ok(mut files) => files.add(found, self.limit),
            Err(_) => Err(AddError::TooMany),
        }
    }

    /// Ends a walk of a main folder: the files held back that are not inside a code project are kept.
    fn finish_main(&self, root: &Path, tally: &mut Tally) {
        let held = self
            .main
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        let projects = self
            .project_dirs
            .lock()
            .map(|mut dirs| std::mem::take(&mut *dirs))
            .unwrap_or_default();
        for file in held {
            let inside = Path::new(&file.path)
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != root)
                .any(|dir| projects.contains(dir));
            if inside {
                *tally.skipped.entry("inside a code project").or_default() += 1;
                continue;
            }
            let found = Found {
                path: &file.path,
                size: file.stat.size,
                mtime_ns: file.stat.mtime_ns,
                device: file.stat.device,
                inode: file.stat.inode,
                kind: file.kind,
            };
            if self.keep(&found).is_ok() {
                tally.kept += 1;
            } else {
                self.truncated.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn into_files(self) -> FileList {
        self.files.into_inner().unwrap_or_default()
    }

    pub fn was_truncated(&self) -> bool {
        self.truncated.load(Ordering::Relaxed)
    }
}

pub(crate) enum Sink<'a> {
    Collect(&'a Collector),
    Count(&'a CountSink),
}

struct Shared<'a> {
    run: &'a RootRun<'a>,
    sink: Sink<'a>,
    cancel: &'a AtomicBool,
    cancelled: AtomicBool,
    out: Mutex<Tally>,
}

struct Builder<'a> {
    shared: &'a Shared<'a>,
}

impl<'a> ParallelVisitorBuilder<'a> for Builder<'a> {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 'a> {
        Box::new(Visitor {
            shared: self.shared,
            tally: Tally::default(),
            since_check: 0,
        })
    }
}

struct Visitor<'a> {
    shared: &'a Shared<'a>,
    tally: Tally,
    since_check: u32,
}

impl Drop for Visitor<'_> {
    fn drop(&mut self) {
        if let Ok(mut out) = self.shared.out.lock() {
            out.merge(std::mem::take(&mut self.tally), &self.shared.run.root.path);
        }
    }
}

impl Visitor<'_> {
    fn skip_file(&mut self, reason: &'static str, name: &str) {
        *self.tally.skipped.entry(reason).or_default() += 1;
        if let Sink::Count(sink) = &self.shared.sink {
            sink.removed_file(reason, name);
        }
    }

    fn error(&mut self, error: &ignore::Error) {
        let root = &self.shared.run.root.path;
        let (path, kind) = describe(error);
        match kind {
            // Gone while it was being walked: really gone.
            Some(ErrorKind::NotFound) => {
                *self.tally.skipped.entry("vanished").or_default() += 1;
            }
            _ => {
                self.tally.note_unavailable(Unavailable {
                    path: path.unwrap_or_else(|| root.clone()),
                    why: Why::Unreadable,
                });
            }
        }
    }

    fn folder(&mut self, path: &Path, name: &str) -> WalkState {
        let run = self.shared.run;
        if run.root.inner_roots.iter().any(|inner| inner == path) {
            return WalkState::Skip; // Its own chosen folder walks it.
        }
        if run.root.mode == Mode::Main {
            self.note_marker(path, name);
        }
        match run.dir_verdict(path, name) {
            DirVerdict::Enter => WalkState::Continue,
            DirVerdict::Prune(reason) => {
                *self.tally.skipped_folders.entry(reason).or_default() += 1;
                if let Sink::Count(sink) = &self.shared.sink {
                    sink.pruned_folder(run, path, reason, self.shared.cancel);
                }
                WalkState::Skip
            }
        }
    }

    /// A name that makes its folder a code project (main folders only).
    fn note_marker(&self, path: &Path, name: &str) {
        let Some(dir) = path.parent() else { return };
        if dir == self.shared.run.root.path || !kinds::is_project_root([name]) {
            return;
        }
        if let Sink::Collect(collector) = &self.shared.sink
            && let Ok(mut dirs) = collector.project_dirs.lock()
        {
            dirs.insert(dir.to_path_buf());
        }
    }

    fn file(&mut self, path: &Path, name: &str) -> WalkState {
        let run = self.shared.run;
        let Some(dir) = path.parent() else {
            return WalkState::Continue;
        };
        if run.root.mode == Mode::Main {
            self.note_marker(path, name);
        }
        let kind = match run.name_verdict(dir, path, name) {
            NameVerdict::Candidate(kind) => kind,
            NameVerdict::Skip(reason) => {
                self.skip_file(reason, name);
                return WalkState::Continue;
            }
            NameVerdict::OtherType => {
                *self.tally.skipped.entry("other type").or_default() += 1;
                return WalkState::Continue;
            }
        };
        match run.file_verdict(path, name) {
            FileVerdict::Skip(reason) => self.skip_file(reason, name),
            FileVerdict::InCloud(stat) => {
                self.tally.note_in_cloud(path, &stat);
                self.skip_file("in the cloud, not downloaded", name);
            }
            FileVerdict::Vanished => {
                *self.tally.skipped.entry("vanished").or_default() += 1;
            }
            FileVerdict::Unavailable => {
                self.tally.note_unavailable(Unavailable {
                    path: path.to_path_buf(),
                    why: Why::Unreadable,
                });
            }
            FileVerdict::Keep(stat) => return self.keep(path, name, stat, kind),
        }
        WalkState::Continue
    }

    fn keep(
        &mut self,
        path: &Path,
        name: &str,
        stat: crate::fsinfo::Stat,
        kind: FileKind,
    ) -> WalkState {
        match &self.shared.sink {
            Sink::Count(sink) => {
                sink.kept_file(type_key(name));
                self.tally.kept += 1;
                WalkState::Continue
            }
            Sink::Collect(collector) => {
                let Some(text) = path.to_str() else {
                    self.skip_file("name isn't text", name);
                    return WalkState::Continue;
                };
                if self.shared.run.root.mode == Mode::Main {
                    if let Ok(mut held) = collector.main.lock() {
                        // Held files are counted against the limit as they come: a main folder is cut here, not
                        // after every file of it has been held.
                        if held.len() >= collector.limit {
                            collector.truncated.store(true, Ordering::Relaxed);
                            return WalkState::Quit;
                        }
                        held.push(MainFile {
                            path: text.to_owned(),
                            stat,
                            kind,
                        });
                    }
                    return WalkState::Continue;
                }
                let found = Found {
                    path: text,
                    size: stat.size,
                    mtime_ns: stat.mtime_ns,
                    device: stat.device,
                    inode: stat.inode,
                    kind,
                };
                match collector.keep(&found) {
                    Ok(()) => {
                        self.tally.kept += 1;
                        WalkState::Continue
                    }
                    Err(AddError::TooMany) => {
                        collector.truncated.store(true, Ordering::Relaxed);
                        WalkState::Quit
                    }
                    Err(AddError::PathTooLong) => {
                        self.skip_file("path too long", name);
                        WalkState::Continue
                    }
                }
            }
        }
    }
}

impl ParallelVisitor for Visitor<'_> {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        self.since_check += 1;
        self.tally.checked += 1;
        if self.since_check >= CANCEL_CHECK_EVERY {
            self.since_check = 0;
            if self.shared.cancel.load(Ordering::Relaxed) {
                self.shared.cancelled.store(true, Ordering::Relaxed);
            }
        }
        if self.shared.cancelled.load(Ordering::Relaxed) {
            return WalkState::Quit;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                self.error(&error);
                return WalkState::Continue;
            }
        };
        if entry.depth() == 0 {
            return WalkState::Continue; // The folder the walk starts in was judged before it began.
        }
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        let Some(name) = entry.file_name().to_str() else {
            if is_dir {
                *self
                    .tally
                    .skipped_folders
                    .entry("name isn't text")
                    .or_default() += 1;
                return WalkState::Skip;
            }
            *self.tally.skipped.entry("name isn't text").or_default() += 1;
            return WalkState::Continue;
        };
        if is_dir {
            let state = self.folder(entry.path(), name);
            // The walker lists a folder at the depth limit and goes no further: what is in it was not looked at.
            if state == WalkState::Continue && entry.depth() >= MAX_DEPTH {
                self.tally.note_unavailable(Unavailable {
                    path: entry.path().to_path_buf(),
                    why: Why::TooDeep,
                });
            }
            state
        } else {
            self.file(entry.path(), name)
        }
    }
}

/// The path and the kind of the I/O error inside one of the walker's.
fn describe(error: &ignore::Error) -> (Option<PathBuf>, Option<ErrorKind>) {
    match error {
        ignore::Error::WithPath { path, err } => {
            let (_, kind) = describe(err);
            (Some(path.clone()), kind)
        }
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            describe(err)
        }
        ignore::Error::Io(error) => (None, Some(error.kind())),
        ignore::Error::Partial(errors) => errors.first().map_or((None, None), describe),
        _ => (None, None),
    }
}

/// Why `read_dir` of a chosen folder failed, or nothing when it can be read.
pub(crate) fn probe(path: &Path) -> Option<Why> {
    match std::fs::read_dir(path) {
        Ok(_) => None,
        Err(error) => Some(match error.kind() {
            ErrorKind::NotFound => Why::Missing,
            ErrorKind::NotADirectory => Why::NotAFolder,
            _ => Why::Unreadable,
        }),
    }
}

/// Walks `start`, a chosen folder or a folder inside one, whose own verdict is already given. Returns what the threads
/// found and whether it was cancelled.
pub(crate) fn walk_folder(
    run: &RootRun<'_>,
    start: &Path,
    sink: Sink<'_>,
    cancel: &AtomicBool,
) -> (Tally, bool) {
    let shared = Shared {
        run,
        sink,
        cancel,
        cancelled: AtomicBool::new(false),
        out: Mutex::new(Tally::default()),
    };
    let mut builder = WalkBuilder::new(start);
    builder
        .standard_filters(false)
        .hidden(false)
        .follow_links(false)
        .max_depth(Some(MAX_DEPTH))
        .threads(run.limits.threads);
    builder
        .build_parallel()
        .visit(&mut Builder { shared: &shared });
    let cancelled = shared.cancelled.load(Ordering::Relaxed);
    let mut tally = shared.out.into_inner().unwrap_or_default();
    if let Sink::Collect(collector) = &shared.sink
        && run.root.mode == Mode::Main
        && !cancelled
    {
        collector.finish_main(&run.root.path, &mut tally);
    }
    (tally, cancelled)
}

/// Judges one file the way a walk does, without walking. Returns what that adds to the tally and the collector.
pub(crate) fn judge_file(
    run: &RootRun<'_>,
    path: &Path,
    collector: &Collector,
    cancel: &AtomicBool,
) -> Tally {
    let shared = Shared {
        run,
        sink: Sink::Collect(collector),
        cancel,
        cancelled: AtomicBool::new(false),
        out: Mutex::new(Tally::default()),
    };
    {
        let mut visitor = Visitor {
            shared: &shared,
            tally: Tally::default(),
            since_check: 0,
        };
        match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => {
                visitor.file(path, name);
            }
            None => *visitor.tally.skipped.entry("name isn't text").or_default() += 1,
        }
    }
    let mut tally = shared.out.into_inner().unwrap_or_default();
    if run.root.mode == Mode::Main {
        collector.finish_main(&run.root.path, &mut tally);
    }
    tally
}

impl Plan {
    /// Walks every chosen folder and says which files to read. Reads names and `lstat`s only; never opens a file
    /// (except a `CACHEDIR.TAG`).
    ///
    /// A folder that is missing or can't be read is listed in [`Crawl::unavailable`] and walked no further; so is
    /// every folder below it that failed. Set `cancel` to stop: the result then says `Cancelled`.
    pub fn crawl(&self, cancel: &AtomicBool) -> Crawl {
        let collector = Collector::new(self.limits.max_files as usize);
        let mut crawl = Crawl::empty(Completion::Complete);
        crawl.problems = self.problems().to_vec();
        let mut devices = HashSet::new();
        for root in &self.roots {
            let mut report = RootReport {
                root: root.path.clone(),
                ..RootReport::default()
            };
            if cancel.load(Ordering::Relaxed) {
                crawl.completion = Completion::Cancelled;
                crawl.roots.push(report);
                continue;
            }
            if root.path.to_str().is_none() {
                crawl.unavailable.push(Unavailable {
                    path: root.path.clone(),
                    why: Why::NotText,
                });
                crawl.roots.push(report);
                continue;
            }
            if let Some(why) = probe(&root.path) {
                crawl.unavailable.push(Unavailable {
                    path: root.path.clone(),
                    why,
                });
                crawl.roots.push(report);
                continue;
            }
            report.readable = true;
            if let Ok(metadata) = std::fs::metadata(&root.path) {
                devices.insert(crate::fsinfo::stat_of(&metadata).device);
            }
            let run = RootRun::new(self, root);
            if let DirVerdict::Prune(reason) = run.root_verdict() {
                *report.skipped_folders.entry(reason).or_default() += 1;
                *crawl.skipped_folders.entry(reason).or_default() += 1;
                crawl.roots.push(report);
                continue;
            }
            let (tally, cancelled) =
                walk_folder(&run, &root.path, Sink::Collect(&collector), cancel);
            crawl.ignore_files_too_big += run.git.too_big.load(Ordering::Relaxed);
            for (what, count) in run.brought_back() {
                *crawl.brought_back.entry(what).or_default() += count;
            }
            crawl.entries_checked += tally.checked;
            for (reason, count) in &tally.skipped {
                *crawl.skipped.entry(reason).or_default() += count;
            }
            for (reason, count) in &tally.skipped_folders {
                *crawl.skipped_folders.entry(reason).or_default() += count;
            }
            report.kept = tally.kept;
            report.skipped = tally.skipped;
            report.skipped_folders = tally.skipped_folders;
            crawl.unavailable.extend(tally.unavailable);
            crawl.in_cloud.extend(tally.in_cloud);
            crawl.roots.push(report);
            if cancelled {
                crawl.completion = Completion::Cancelled;
            }
        }
        if collector.was_truncated() && crawl.completion == Completion::Complete {
            crawl.completion = Completion::TooMany;
        }
        let mut files = collector.into_files();
        files.sort();
        files.shrink();
        devices.extend(files.iter().map(|file| file.device));
        let mut devices: Vec<u64> = devices.into_iter().collect();
        devices.sort_unstable();
        crawl.files = files;
        crawl.devices = devices;
        crawl.in_cloud.sort_by(|a, b| a.path.cmp(&b.path));
        crawl
    }
}
