//! Tests on real folders (`tempfile`). Helpers here; the cases are in the modules below.

use crate::{ChangeSet, CodeFolder, Completion, Config, Crawl, FileRef, Known, Plan, Presets};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

mod applist;
mod audit;
mod changes;
mod count;
mod filters;
mod main_skipped;
mod property;
mod relevance;
mod roots;
mod safety;

/// A flag nobody ever sets.
pub(crate) static NEVER: AtomicBool = AtomicBool::new(false);

/// A scratch folder that goes away with the test.
pub(crate) struct Tree {
    dir: tempfile::TempDir,
}

impl Tree {
    pub fn new() -> Tree {
        Tree {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let file = self.path(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        file
    }

    pub fn dir(&self, rel: &str) -> PathBuf {
        let dir = self.path(rel);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Makes `rel` a repository's top folder.
    pub fn repo(&self, rel: &str) -> PathBuf {
        let dir = self.path(rel);
        std::fs::create_dir_all(dir.join(".git/info")).unwrap();
        dir
    }

    /// `rel/.git` as a file: a submodule or a worktree.
    pub fn submodule(&self, rel: &str) -> PathBuf {
        let dir = self.dir(rel);
        // A folder the random trees visit twice may already be a repository: leave it as it is.
        if !dir.join(".git").exists() {
            std::fs::write(dir.join(".git"), "gitdir: ../.git/modules/x\n").unwrap();
        }
        dir
    }
}

/// A config with one code folder, adjusted by `adjust`.
pub(crate) fn code_config(root: &Path, adjust: impl FnOnce(&mut CodeFolder)) -> Config {
    let mut folder = CodeFolder::new(root);
    adjust(&mut folder);
    Config {
        code: vec![folder],
        home: None,
        ..Config::default()
    }
}

pub(crate) fn crawl(config: &Config) -> Crawl {
    Plan::new(config).crawl(&NEVER)
}

/// The kept files of `crawl`, relative to `root`.
pub(crate) fn kept(crawl: &Crawl, root: &Path) -> BTreeSet<String> {
    crawl
        .files()
        .iter()
        .map(|file| {
            file.path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

pub(crate) fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// The files of a crawl as the index would know them.
pub(crate) fn known(crawl: &Crawl) -> Vec<Known> {
    crawl.files().iter().map(known_of).collect()
}

pub(crate) fn known_of(file: FileRef<'_>) -> Known {
    Known {
        path: file.path.to_path_buf(),
        size: file.size,
        mtime_ns: file.mtime_ns,
        device: file.device,
        inode: file.inode,
    }
}

pub(crate) fn names(paths: &[PathBuf], root: &Path) -> BTreeSet<String> {
    paths
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

pub(crate) fn only_presets(on: &[crate::Preset]) -> Presets {
    let mut presets = Presets::none();
    for preset in on {
        presets.set(*preset, true);
    }
    presets
}

#[allow(dead_code)]
pub(crate) fn empty_changes() -> ChangeSet {
    ChangeSet::default()
}

pub(crate) fn assert_complete(crawl: &Crawl) {
    assert_eq!(crawl.completion, Completion::Complete);
}
