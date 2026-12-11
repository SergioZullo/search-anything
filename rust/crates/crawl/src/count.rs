//! How many files each filter removes and how many remain, for the settings page, before anything is read.
//!
//! Kept files and files left out one by one (a pattern, git, a type not chosen, too big) are counted by the same walk
//! as a crawl. A folder left out is not entered by a crawl; here it is looked into, by name only (no `lstat`), so the
//! page can say "dependencies: 120,000 files". That look is limited in entries and time ([`CountLimits`]); when it
//! stops, the numbers are lower bounds and the report says so.

use crate::plan::{Plan, RootRun};
use crate::walk::{self, Sink, Unavailable, Why};
use ignore::WalkBuilder;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How far a count looks inside folders that are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountLimits {
    /// Entries looked at inside left-out folders, all together.
    pub max_entries: u64,
    /// Time for the whole count, left-out folders included. Past it no more is looked into.
    pub max_time: Duration,
}

impl Default for CountLimits {
    fn default() -> Self {
        CountLimits {
            max_entries: 200_000,
            max_time: Duration::from_secs(3),
        }
    }
}

/// Files left out for one reason.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    /// How many.
    pub files: u64,
    /// By extension (or lowercase name, for a file with none).
    pub by_type: BTreeMap<String, u64>,
}

/// The count for one chosen folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootCount {
    /// The folder.
    pub root: PathBuf,
    /// Files that remain.
    pub kept: u64,
    /// Files that remain, by extension.
    pub kept_by_type: BTreeMap<String, u64>,
    /// Files left out, by reason.
    pub removed: BTreeMap<&'static str, Removed>,
}

/// What a count found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CountReport {
    /// One per chosen folder that could be read.
    pub roots: Vec<RootCount>,
    /// The look inside left-out folders stopped early, or the count was cancelled: every number is "at least".
    pub at_least: bool,
    /// Places that could not be read.
    pub unavailable: Vec<Unavailable>,
}

pub(crate) struct CountSink {
    counts: Mutex<RootCount>,
    inside: AtomicU64,
    limits: CountLimits,
    started: Instant,
    stopped: AtomicBool,
}

impl CountSink {
    fn new(root: &Path, limits: CountLimits, started: Instant) -> Self {
        CountSink {
            counts: Mutex::new(RootCount {
                root: root.to_path_buf(),
                ..RootCount::default()
            }),
            inside: AtomicU64::new(0),
            limits,
            started,
            stopped: AtomicBool::new(false),
        }
    }

    pub fn kept_file(&self, key: String) {
        if let Ok(mut counts) = self.counts.lock() {
            counts.kept += 1;
            *counts.kept_by_type.entry(key).or_default() += 1;
        }
    }

    pub fn removed_file(&self, reason: &'static str, name: &str) {
        if let Ok(mut counts) = self.counts.lock() {
            let removed = counts.removed.entry(reason).or_default();
            removed.files += 1;
            *removed
                .by_type
                .entry(crate::fsinfo::type_key(name))
                .or_default() += 1;
        }
    }

    /// A folder was left out for `reason`: count what is in it that would have been read, as far as the limits allow.
    pub fn pruned_folder(
        &self,
        run: &RootRun<'_>,
        folder: &Path,
        reason: &'static str,
        cancel: &AtomicBool,
    ) {
        if !is_choice(reason) || self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let mut found: BTreeMap<String, u64> = BTreeMap::new();
        let mut walker = WalkBuilder::new(folder);
        walker
            .standard_filters(false)
            .hidden(false)
            .follow_links(false)
            .max_depth(Some(walk::MAX_DEPTH))
            .threads(1);
        for entry in walker.build() {
            let looked = self.inside.fetch_add(1, Ordering::Relaxed) + 1;
            let out_of_time =
                looked.is_multiple_of(256) && self.started.elapsed() > self.limits.max_time;
            if looked > self.limits.max_entries
                || out_of_time
                || (looked.is_multiple_of(u64::from(walk::CANCEL_CHECK_EVERY))
                    && cancel.load(Ordering::Relaxed))
            {
                self.stopped.store(true, Ordering::Relaxed);
                break;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                continue;
            }
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };
            if run.would_read(name) {
                *found.entry(crate::fsinfo::type_key(name)).or_default() += 1;
            }
        }
        if let Ok(mut counts) = self.counts.lock() {
            let removed = counts.removed.entry(reason).or_default();
            for (key, count) in found {
                removed.files += count;
                *removed.by_type.entry(key).or_default() += count;
            }
        }
    }
}

/// Folders left out by the person's choices are worth counting inside; ones that are never code (hidden, bundles,
/// caches, `~/Library`) are not.
fn is_choice(reason: &str) -> bool {
    !matches!(
        reason,
        "hidden folder"
            | "app or bundle"
            | "Photos library"
            | "cache folder"
            | "~/Library"
            | "name isn't text"
            | ".noindex folder"
    )
}

impl Plan {
    /// Counts what a crawl would keep and what each filter removes, without making a list of files.
    pub fn count(&self, limits: CountLimits, cancel: &AtomicBool) -> CountReport {
        let started = Instant::now();
        let mut report = CountReport::default();
        for root in &self.roots {
            if cancel.load(Ordering::Relaxed) {
                report.at_least = true;
                break;
            }
            if let Some(why) = walk::probe(&root.path) {
                report.unavailable.push(Unavailable {
                    path: root.path.clone(),
                    why,
                });
                continue;
            }
            if root.path.to_str().is_none() {
                report.unavailable.push(Unavailable {
                    path: root.path.clone(),
                    why: Why::NotText,
                });
                continue;
            }
            let run = RootRun::new(self, root);
            let sink = CountSink::new(&root.path, limits, started);
            let (tally, cancelled) =
                walk::walk_folder(&run, &root.path, Sink::Count(&sink), cancel);
            report.unavailable.extend(tally.unavailable);
            report.at_least |= cancelled || sink.stopped.load(Ordering::Relaxed);
            if let Ok(counts) = sink.counts.into_inner() {
                report.roots.push(counts);
            }
        }
        report
    }
}
