//! What changed since last time.
//!
//! The most important property here: **a place that could not be read does not make its files gone.** A disk that is
//! not connected, a folder macOS will not let us list, a file that could not be looked at: [`compare`] keeps what was
//! known there and counts it in `kept_unavailable`. A file is gone only when its folder was read and it was not in it.

use crate::files::FileId;
use crate::fsinfo::{Entry, lstat, stat_of};
use crate::plan::{DirVerdict, Mode, Plan, RootRun};
use crate::walk::{self, Collector, Completion, Counts, Crawl, RootReport, Sink, Unavailable, Why};
use engine::kinds;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// A file the index already knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    /// Where it was.
    pub path: PathBuf,
    /// Its size when it was read.
    pub size: u64,
    /// Its modified time when it was read, in nanoseconds.
    pub mtime_ns: i64,
    /// The device it was on.
    pub device: u64,
    /// Its inode.
    pub inode: u64,
}

/// A file that is at another path now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// Where it was known.
    pub from: PathBuf,
    /// Where it is, in the crawl.
    pub to: FileId,
}

/// The crawl did not finish, so nothing can be said to be gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the crawl did not finish ({0:?}), so what is gone can't be told")]
pub struct Incomplete(pub Completion);

/// What changed. Files are named by their place in the crawl, so no path is held twice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    /// In the crawl, not known.
    pub new: Vec<FileId>,
    /// At the same path with another size or modified time.
    pub changed: Vec<FileId>,
    /// Known at a path that is no longer kept, and the same file (device, inode, size, modified time) at one that is
    /// new.
    pub moved: Vec<Moved>,
    /// Known, not kept now, and its place was read.
    pub gone: Vec<PathBuf>,
    /// Known and the same.
    pub unchanged: usize,
    /// Known, not seen, but at a place that could not be read (or on a device that is not there): kept.
    pub kept_unavailable: usize,
    /// Known, left out now only because it is in the cloud and not downloaded, and the same size and modified time:
    /// kept.
    pub kept_in_cloud: usize,
    /// Files that would be `gone` in a chosen folder where that looks like a failing disk rather than a change: more
    /// than half of what was known there (and over 50), or all of it. Not in `gone`. See [`Suspicious`].
    pub suspicious: Vec<Suspicious>,
}

/// The files of one chosen folder that [`compare`] does not call gone yet.
///
/// A network disk or a failing folder can list nothing and say nothing. What the **caller** does: keep these files in
/// the index and crawl again at least 60 seconds later; if that crawl's [`ChangeSet`] has the same root in
/// `suspicious`, or the person changed the filters in between (the caller knows), call
/// [`ChangeSet::confirm_suspicious`] and then treat them as gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suspicious {
    /// The chosen folder.
    pub root: PathBuf,
    /// How many files were known there.
    pub known: usize,
    /// What would be gone.
    pub files: Vec<PathBuf>,
}

impl ChangeSet {
    /// Moves every [`Suspicious`] file to `gone`: the caller has seen the same twice, or knows the filters changed.
    pub fn confirm_suspicious(&mut self) {
        for place in std::mem::take(&mut self.suspicious) {
            self.gone.extend(place.files);
        }
    }
}

/// Same size, and the same modified time to the nanosecond, or within a millisecond for the same file (device and
/// inode): network and FAT disks round times, and Swift allows a millisecond too.
fn same_file_state(now: &crate::FileRef<'_>, known: &Known) -> bool {
    now.size == known.size
        && (now.mtime_ns == known.mtime_ns
            || (now.device == known.device
                && now.inode == known.inode
                && now.mtime_ns.abs_diff(known.mtime_ns) < 1_000_000))
}

/// Which of `crawl`'s files are new, changed, moved, or gone since `previous`, the files the index knows.
///
/// Changed is a different size or modified time at the same path: to the nanosecond, except that under a millisecond
/// apart on the same device and inode is unchanged (as Swift).
/// Moved is a known path that is no longer kept, with the same device, inode, size and modified time as a new path.
/// A hard link is not a move: its old path is still there.
///
/// What would be gone in a chosen folder where more than half of what was known (and over 50) goes at once, or where
/// everything known goes and nothing is found, is not in `gone` but in `suspicious` (see [`Suspicious`], which says what
/// the caller does). A file in the cloud that is known and the same size and time is kept (`kept_in_cloud`).
pub fn compare(
    previous: impl IntoIterator<Item = Known>,
    crawl: &Crawl,
) -> Result<ChangeSet, Incomplete> {
    compare_with(previous, crawl, true)
}

/// More than this many files known in a chosen folder, and over half of them gone, is suspicious.
const SUSPICIOUS_OVER: usize = 50;

/// `compare`, with or without the check for a chosen folder that lists nothing (the watcher's `changes_for` looks at
/// folders, not at whole chosen folders, so deleting one is not suspicious).
pub(crate) fn compare_with(
    previous: impl IntoIterator<Item = Known>,
    crawl: &Crawl,
    suspicion: bool,
) -> Result<ChangeSet, Incomplete> {
    if !crawl.is_complete() {
        return Err(Incomplete(crawl.completion));
    }
    let files = crawl.files();
    let mut seen = vec![false; files.len()];
    let mut changes = ChangeSet::default();
    let places: HashSet<&Path> = crawl
        .unavailable
        .iter()
        .map(|place| place.path.as_path())
        .collect();
    let mut missing: Vec<Known> = Vec::new();
    let owner_of = |path: &Path| {
        crawl
            .roots
            .iter()
            .enumerate()
            .filter(|(_, report)| path.starts_with(&report.root))
            .max_by_key(|(_, report)| report.root.components().count())
            .map(|(index, _)| index)
    };
    let mut totals = vec![0usize; crawl.roots.len()];
    for known in previous {
        if suspicion && let Some(owner) = owner_of(&known.path) {
            totals[owner] += 1;
        }
        match files.find(&known.path) {
            Some(id) => {
                if let Some(flag) = seen.get_mut(id.0 as usize) {
                    *flag = true;
                }
                match files.get(id) {
                    Some(now) if same_file_state(&now, &known) => changes.unchanged += 1,
                    _ => changes.changed.push(id),
                }
            }
            None if crawl.is_known_in_cloud(&known) => changes.kept_in_cloud += 1,
            None => {
                let unreadable = known.path.ancestors().any(|place| places.contains(place));
                let device_missing = crawl.devices.binary_search(&known.device).is_err();
                if unreadable || device_missing {
                    changes.kept_unavailable += 1;
                } else {
                    missing.push(known);
                }
            }
        }
    }
    for (index, flag) in seen.iter().enumerate() {
        if !flag && let Ok(index) = u32::try_from(index) {
            changes.new.push(FileId(index));
        }
    }
    if !missing.is_empty() && !changes.new.is_empty() {
        let mut by_identity: HashMap<(u64, u64, u64, i64), Vec<FileId>> = HashMap::new();
        for id in &changes.new {
            if let Some(file) = files.get(*id) {
                by_identity
                    .entry((file.device, file.inode, file.size, file.mtime_ns))
                    .or_default()
                    .push(*id);
            }
        }
        let mut taken: HashSet<FileId> = HashSet::new();
        let mut still_missing = Vec::new();
        for known in missing {
            let key = (known.device, known.inode, known.size, known.mtime_ns);
            let target = by_identity.get_mut(&key).and_then(|ids| ids.pop());
            match target {
                Some(to) => {
                    taken.insert(to);
                    changes.moved.push(Moved {
                        from: known.path,
                        to,
                    });
                }
                None => still_missing.push(known),
            }
        }
        changes.new.retain(|id| !taken.contains(id));
        missing = still_missing;
    }
    if !suspicion {
        changes.gone = missing.into_iter().map(|known| known.path).collect();
        return Ok(changes);
    }
    let mut by_root: Vec<Vec<PathBuf>> = vec![Vec::new(); crawl.roots.len()];
    for known in missing {
        match owner_of(&known.path) {
            Some(owner) => by_root[owner].push(known.path),
            None => changes.gone.push(known.path),
        }
    }
    for (index, files) in by_root.into_iter().enumerate() {
        let total = totals[index];
        let report = &crawl.roots[index];
        let looks_wrong = !files.is_empty()
            && ((total > SUSPICIOUS_OVER && files.len() * 2 > total) || report.kept == 0);
        if looks_wrong {
            changes.suspicious.push(Suspicious {
                root: report.root.clone(),
                known: total,
                files,
            });
        } else {
            changes.gone.extend(files);
        }
    }
    Ok(changes)
}

/// What [`Plan::changes_for`] found.
pub struct Delta {
    /// The files kept at the paths looked at.
    pub crawl: Crawl,
    /// What changed there.
    pub changes: ChangeSet,
    /// Paths that are in none of the chosen folders: not looked at.
    pub outside: Vec<PathBuf>,
}

impl Plan {
    /// For the watcher: looks only at `paths` (a file or a folder, there or gone) and gives the same verdict a full
    /// crawl would give them, without walking everything.
    ///
    /// A folder is walked whole (it may be new, moved in, or no longer left out). `.gitignore`, `.git` and
    /// `.git/info/exclude` change what is left out below their folder, so the folder holding them is walked. In a main
    /// folder a name that makes a code project (`package.json`, ...) does the same.
    ///
    /// `known_under(path)` gives the files the index knows at or under `path`; ask the index, don't copy it all.
    /// What is known under a place that couldn't be read is not asked for and is kept.
    pub fn changes_for<F>(
        &self,
        paths: &[PathBuf],
        mut known_under: F,
        cancel: &AtomicBool,
    ) -> Result<Delta, Incomplete>
    where
        F: FnMut(&Path) -> Vec<Known>,
    {
        let collector = Collector::new(self.limits.max_files as usize);
        let mut crawl = Crawl::empty(Completion::Complete);
        crawl.problems = self.problems().to_vec();
        let mut outside = Vec::new();
        let mut asked: Vec<PathBuf> = Vec::new();
        let mut runs: HashMap<usize, Option<RootRun<'_>>> = HashMap::new();
        let mut devices = HashSet::new();
        let mut reports: HashMap<usize, RootReport> = HashMap::new();

        for scope in self.scopes(paths) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Incomplete(Completion::Cancelled));
            }
            let Some(index) = self.owner(&scope) else {
                outside.push(scope);
                continue;
            };
            let root = &self.roots[index];
            let run = runs.entry(index).or_insert_with(|| {
                if let Some(why) = walk::probe(&root.path) {
                    crawl.unavailable.push(Unavailable {
                        path: root.path.clone(),
                        why,
                    });
                    None
                } else {
                    if let Ok(metadata) = std::fs::metadata(&root.path) {
                        devices.insert(stat_of(&metadata).device);
                    }
                    Some(RootRun::new(self, root))
                }
            });
            let Some(run) = run else { continue };
            reports.entry(index).or_insert_with(|| RootReport {
                root: root.path.clone(),
                readable: true,
                ..RootReport::default()
            });
            match self.judge_scope(run, &scope, &collector, cancel, &mut crawl) {
                Judged::Looked => asked.push(scope),
                Judged::Unreadable(why) => crawl.unavailable.push(Unavailable { path: scope, why }),
            }
        }
        if collector.was_truncated() {
            return Err(Incomplete(Completion::TooMany));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Incomplete(Completion::Cancelled));
        }
        for run in runs.values().flatten() {
            crawl.ignore_files_too_big += run.git.too_big.load(Ordering::Relaxed);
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
        crawl.roots = reports.into_values().collect();
        // A scope inside another asked about is covered by the outer one's answer.
        let all = asked.clone();
        asked.retain(|scope| {
            !all.iter()
                .any(|other| other != scope && scope.starts_with(other))
        });
        let known: Vec<Known> = asked.iter().flat_map(|scope| known_under(scope)).collect();
        let changes = compare_with(known, &crawl, false)?;
        Ok(Delta {
            crawl,
            changes,
            outside,
        })
    }

    /// The places to look at for `paths`: each path, or the folder whose rules it changes, with none inside another.
    fn scopes(&self, paths: &[PathBuf]) -> BTreeSet<PathBuf> {
        let mut scopes: BTreeSet<PathBuf> = BTreeSet::new();
        for path in paths {
            let path: PathBuf = path.components().collect();
            let scope = self.widen(&path).unwrap_or(path);
            scopes.insert(scope);
        }
        // A scope inside another one the same chosen folder owns is walked by the outer one.
        let all: Vec<PathBuf> = scopes.iter().cloned().collect();
        scopes.retain(|scope| {
            !all.iter().any(|other| {
                other != scope && scope.starts_with(other) && self.owner(scope) == self.owner(other)
            })
        });
        // A chosen folder inside a scope is that folder's own to walk.
        for root in &self.roots {
            if scopes
                .iter()
                .any(|scope| root.path != *scope && root.path.starts_with(scope))
            {
                scopes.insert(root.path.clone());
            }
        }
        scopes
    }

    /// The folder whose contents `path` decides, when it is not just `path`.
    pub(crate) fn widen(&self, path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?.to_str()?;
        if name == ".gitignore" || name == ".git" {
            return path.parent().map(Path::to_path_buf);
        }
        // `.git/info/exclude` is the repository's.
        let parts: Vec<_> = path.components().collect();
        if parts.len() >= 3 && path.ends_with(".git/info/exclude") {
            return path.ancestors().nth(3).map(Path::to_path_buf);
        }
        if self
            .owner(path)
            .is_some_and(|index| self.roots[index].mode == Mode::Code)
            && crate::presets::is_dotnet_project_file(name)
        {
            return path.parent().map(Path::to_path_buf);
        }
        let main = self
            .owner(path)
            .is_some_and(|index| self.roots[index].mode == Mode::Main);
        if main && kinds::is_project_root([name]) {
            return path.parent().map(Path::to_path_buf);
        }
        None
    }

    fn judge_scope(
        &self,
        run: &RootRun<'_>,
        scope: &Path,
        collector: &Collector,
        cancel: &AtomicBool,
        crawl: &mut Crawl,
    ) -> Judged {
        let root = &run.root.path;
        let below = scope.strip_prefix(root).unwrap_or(scope);
        let names: Vec<_> = below.components().collect();
        // The folders on the way down, the way a walk would meet them: any one left out takes everything below it.
        let mut folder = root.clone();
        if !names.is_empty()
            && let DirVerdict::Prune(_) = run.root_verdict()
        {
            return Judged::Looked;
        }
        for part in names.iter().take(names.len().saturating_sub(1)) {
            folder.push(part);
            match lstat(&folder) {
                Ok(stat) if stat.entry == Entry::Folder => {}
                Ok(_) => return Judged::Looked,
                Err(error) if error.kind() == ErrorKind::NotFound => return Judged::Looked,
                Err(_) => return Judged::Unreadable(Why::Unreadable),
            }
            let Some(name) = part.as_os_str().to_str() else {
                return Judged::Looked;
            };
            if run.dir_verdict(&folder, name) != DirVerdict::Enter {
                return Judged::Looked;
            }
            if run.root.mode == Mode::Main {
                match std::fs::read_dir(&folder) {
                    Ok(listing) => {
                        let names: Vec<String> = listing
                            .flatten()
                            .filter_map(|entry| entry.file_name().into_string().ok())
                            .collect();
                        if kinds::is_project_root(names.iter().map(String::as_str)) {
                            return Judged::Looked;
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => return Judged::Looked,
                    Err(_) => return Judged::Unreadable(Why::Unreadable),
                }
            }
        }
        let stat = match lstat(scope) {
            Ok(stat) => stat,
            Err(error) if error.kind() == ErrorKind::NotFound => return Judged::Looked,
            Err(_) => return Judged::Unreadable(Why::Unreadable),
        };
        let mut tally = if stat.entry == Entry::Folder {
            if scope != root.as_path() {
                let Some(name) = scope.file_name().and_then(|name| name.to_str()) else {
                    return Judged::Looked;
                };
                if run.root.inner_roots.iter().any(|inner| inner == scope)
                    || run.dir_verdict(scope, name) != DirVerdict::Enter
                {
                    return Judged::Looked;
                }
            } else if let DirVerdict::Prune(_) = run.root_verdict() {
                return Judged::Looked;
            }
            if let Some(why) = walk::probe(scope) {
                return Judged::Unreadable(why);
            }
            walk::walk_folder(run, scope, Sink::Collect(collector), cancel).0
        } else {
            walk::judge_file(run, scope, collector, cancel)
        };
        crawl.entries_checked += tally.checked;
        crawl.unavailable.append(&mut tally.unavailable);
        crawl.in_cloud.append(&mut tally.in_cloud);
        merge_counts(&mut crawl.skipped, &tally.skipped);
        merge_counts(&mut crawl.skipped_folders, &tally.skipped_folders);
        Judged::Looked
    }
}

fn merge_counts(into: &mut Counts, from: &Counts) {
    for (reason, count) in from {
        *into.entry(reason).or_default() += count;
    }
}

enum Judged {
    Looked,
    Unreadable(Why),
}
