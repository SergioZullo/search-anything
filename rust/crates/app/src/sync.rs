//! Looking at the folders and bringing the index's list of files up to date: what is new, changed, moved or gone.
//! Nothing is read here, only listed (`crawl`), and nothing is encoded.

use crate::error::{Error, Result};
use crate::index_view::IndexView;
use crawl::{ChangeSet, Crawl, Plan, compare};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use store::{FileSeen, Seen, Writer};

/// What a sync found, and the paths it queued.
#[derive(Debug, Default)]
pub struct SyncSummary {
    /// Files not in the index before.
    pub added: usize,
    /// Files whose size or date changed.
    pub changed: usize,
    /// Files at a new path.
    pub moved: usize,
    /// Where the first `MAX_MOVES_KEPT` of them were and are (from, to): a file that was waiting for its turn keeps it.
    pub moves: Vec<(String, String)>,
    /// Files no longer there.
    pub removed: usize,
    /// Files as they were.
    pub unchanged: usize,
    /// Paths queued for reading: new and changed.
    pub queued: Vec<String>,
    /// Folder, then reason, then how many files were left out for it.
    pub left_out: BTreeMap<String, BTreeMap<String, u64>>,
    /// Chosen folders that aren't there.
    pub missing: Vec<String>,
    /// Chosen folders (or places in them) that couldn't be read.
    pub unreadable: Vec<String>,
    /// What in the settings could not be used.
    pub problems: Vec<String>,
    /// The listing did not finish, and why; nothing was changed in the index.
    pub incomplete: Option<String>,
    /// Chosen folders that look emptied at once: what the index had of them is kept for now.
    pub held: Vec<String>,
}

impl SyncSummary {
    /// Adds what another index's sync found.
    pub fn add(&mut self, other: &SyncSummary) {
        self.added += other.added;
        self.changed += other.changed;
        self.moved += other.moved;
        self.moves.extend(other.moves.iter().cloned());
        self.moves.truncate(MAX_MOVES_KEPT);
        self.removed += other.removed;
        self.unchanged += other.unchanged;
        self.queued.extend(other.queued.iter().cloned());
        self.missing.extend(other.missing.iter().cloned());
        self.unreadable.extend(other.unreadable.iter().cloned());
        self.problems.extend(other.problems.iter().cloned());
        self.held.extend(other.held.iter().cloned());
        for (root, reasons) in &other.left_out {
            self.left_out.insert(root.clone(), reasons.clone());
        }
        if self.incomplete.is_none() {
            self.incomplete.clone_from(&other.incomplete);
        }
    }

    /// The `sync` event's fields.
    pub fn fields(&self) -> Value {
        json!({
            "added": self.added, "changed": self.changed, "moved": self.moved,
            "removed": self.removed, "unchanged": self.unchanged,
            "left_out": self.left_out,
        })
    }
}

/// How many moves a summary remembers the paths of. Past it a moved file keeps its content and its place in the index and
/// only loses its turn among the files just changed.
pub const MAX_MOVES_KEPT: usize = 10_000;

/// The deepest chosen folder that holds `path`.
fn root_of(roots: &[PathBuf], path: &Path) -> String {
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .map(|root| root.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn note_crawl(summary: &mut SyncSummary, crawl: &Crawl) {
    for report in &crawl.roots {
        let entry = summary
            .left_out
            .entry(report.root.to_string_lossy().into_owned())
            .or_default();
        for (reason, n) in &report.skipped {
            *entry.entry((*reason).to_owned()).or_default() += n;
        }
        for (reason, n) in &report.skipped_folders {
            *entry.entry(format!("folder: {reason}")).or_default() += n;
        }
    }
    for place in &crawl.unavailable {
        let path = place.path.to_string_lossy().into_owned();
        match place.why {
            crawl::Why::Missing => summary.missing.push(path),
            _ => summary.unreadable.push(path),
        }
    }
    summary.problems = crawl.problems.iter().map(ToString::to_string).collect();
}

fn seen_of(roots: &[PathBuf], crawl: &Crawl, id: crawl::FileId) -> Option<FileSeen> {
    let file = crawl.file(id)?;
    Some(FileSeen {
        path: file.path.to_str()?.to_owned(),
        root: root_of(roots, file.path),
        size: file.size,
        mtime_ns: file.mtime_ns,
        device: file.device,
        inode: file.inode,
        kind: file.kind.as_str().to_owned(),
    })
}

/// Puts what a comparison found into the index.
fn apply(
    writer: &mut Writer,
    plan: &Plan,
    crawl: &Crawl,
    changes: &ChangeSet,
    summary: &mut SyncSummary,
) -> Result<()> {
    let roots: Vec<PathBuf> = plan.roots().map(Path::to_path_buf).collect();
    summary.unchanged = changes.unchanged;
    // Moves first, so a file that moved and a new file at its old path don't meet.
    for moved in &changes.moved {
        let (Some(to), Some(seen)) = (crawl.file(moved.to), seen_of(&roots, crawl, moved.to))
        else {
            continue;
        };
        let (Some(from), Some(to_path)) = (moved.from.to_str(), to.path.to_str()) else {
            continue;
        };
        match writer.move_file(from, to_path, &seen.root) {
            Ok(true) => {
                summary.moved += 1;
                if summary.moves.len() < MAX_MOVES_KEPT {
                    summary.moves.push((from.to_owned(), to_path.to_owned()));
                }
            }
            Ok(false) => {}
            // A full disk or a writer that lost track ends the sync; any other refusal is about this one file, which
            // then comes through as gone and new like any other (the content is known, so it costs no encoding).
            Err(e @ (store::Error::DiskFull | store::Error::Poisoned)) => return Err(e.into()),
            Err(e) => summary
                .problems
                .push(format!("couldn't note that {from} moved: {e}")),
        }
    }
    let mut seen_all: Vec<FileSeen> = Vec::new();
    for id in changes.new.iter().chain(&changes.changed) {
        if let Some(seen) = seen_of(&roots, crawl, *id) {
            seen_all.push(seen);
        }
    }
    for part in seen_all.chunks(store::MAX_BATCH_FILES.min(1000)) {
        let results = writer.see_files(part)?;
        for (file, result) in part.iter().zip(results) {
            match result {
                Seen::New => summary.added += 1,
                Seen::Changed => summary.changed += 1,
                Seen::Unchanged => summary.unchanged += 1,
            }
            if result != Seen::Unchanged {
                summary.queued.push(file.path.clone());
            }
        }
    }
    let gone: Vec<String> = changes
        .gone
        .iter()
        .filter_map(|p| p.to_str().map(str::to_owned))
        .collect();
    for part in gone.chunks(1000) {
        summary.removed += writer.mark_gone(part)?;
    }
    Ok(())
}

/// How long a folder that looks emptied stays as it was before it is looked at again, and believed.
pub const SUSPECT_WAIT: Duration = Duration::from_secs(60);

/// The folders that looked emptied at the last look, and when that was first seen.
#[derive(Debug, Default)]
pub struct Held {
    since: HashMap<PathBuf, Instant>,
}

/// Decides about the folders `compare` was suspicious of (a disk that listed nothing, a folder that lost most of its
/// files at once): their files stay in the index until a second look at least `SUSPECT_WAIT` later says the same, and
/// then they go. Returns the folders still being kept.
pub fn settle(changes: &mut ChangeSet, held: &mut Held, now: Instant) -> Vec<String> {
    let now_roots: Vec<PathBuf> = changes.suspicious.iter().map(|s| s.root.clone()).collect();
    held.since.retain(|root, _| now_roots.contains(root));
    let mut kept = Vec::new();
    for place in std::mem::take(&mut changes.suspicious) {
        let first = *held.since.entry(place.root.clone()).or_insert(now);
        if now.saturating_duration_since(first) >= SUSPECT_WAIT {
            held.since.remove(&place.root);
            changes.gone.extend(place.files);
        } else {
            kept.push(place.root.to_string_lossy().into_owned());
        }
    }
    kept
}

/// Looks at every chosen folder and brings the index's list of files up to date.
pub fn full(
    writer: &mut Writer,
    view: &IndexView,
    plan: &Plan,
    held: &mut Held,
    now: Instant,
    cancel: &AtomicBool,
) -> Result<SyncSummary> {
    let mut summary = SyncSummary::default();
    let crawl = plan.crawl(cancel);
    note_crawl(&mut summary, &crawl);
    let mut known = view.known_files();
    let changes = compare(&mut known, &crawl);
    // A walk of the index that stopped half way would make the rest look gone.
    if let Some(e) = known.take_error() {
        return Err(e);
    }
    match changes {
        Ok(mut changes) => {
            summary.held = settle(&mut changes, held, now);
            apply(writer, plan, &crawl, &changes, &mut summary)?;
        }
        Err(incomplete) => summary.incomplete = Some(incomplete.to_string()),
    }
    Ok(summary)
}

/// Looks only at `paths` (a file or a folder, there or gone), as the watcher reports them.
pub fn changed(
    writer: &mut Writer,
    view: &IndexView,
    plan: &Plan,
    paths: &[PathBuf],
    held: &mut Held,
    now: Instant,
    cancel: &AtomicBool,
) -> Result<SyncSummary> {
    let mut summary = SyncSummary::default();
    let mut failure: Option<Error> = None;
    let delta = plan.changes_for(
        paths,
        |path| match view.known_under(path) {
            Ok(known) => known,
            Err(e) => {
                failure.get_or_insert(e);
                Vec::new()
            }
        },
        cancel,
    );
    if let Some(e) = failure {
        return Err(e);
    }
    match delta {
        Ok(mut delta) => {
            note_crawl(&mut summary, &delta.crawl);
            summary.held = settle(&mut delta.changes, held, now);
            apply(writer, plan, &delta.crawl, &delta.changes, &mut summary)?;
        }
        Err(incomplete) => summary.incomplete = Some(incomplete.to_string()),
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crawl::Suspicious;

    fn suspicious() -> ChangeSet {
        ChangeSet {
            suspicious: vec![Suspicious {
                root: PathBuf::from("/disk"),
                known: 100,
                files: vec![PathBuf::from("/disk/a"), PathBuf::from("/disk/b")],
            }],
            ..ChangeSet::default()
        }
    }

    #[test]
    fn a_folder_that_looks_emptied_is_kept_until_a_second_look_a_minute_later_says_the_same() {
        let mut held = Held::default();
        let t = Instant::now();
        let mut first = suspicious();
        assert_eq!(settle(&mut first, &mut held, t), ["/disk"]);
        assert!(first.gone.is_empty());
        let mut early = suspicious();
        assert_eq!(
            settle(&mut early, &mut held, t + Duration::from_secs(30)),
            ["/disk"]
        );
        assert!(early.gone.is_empty());
        let mut later = suspicious();
        assert!(settle(&mut later, &mut held, t + SUSPECT_WAIT).is_empty());
        assert_eq!(later.gone.len(), 2);
    }

    #[test]
    fn a_folder_that_came_back_in_between_starts_over() {
        let mut held = Held::default();
        let t = Instant::now();
        settle(&mut suspicious(), &mut held, t);
        settle(
            &mut ChangeSet::default(),
            &mut held,
            t + Duration::from_secs(40),
        );
        let mut again = suspicious();
        assert_eq!(
            settle(&mut again, &mut held, t + Duration::from_secs(70)),
            ["/disk"]
        );
        assert!(again.gone.is_empty());
    }
}
