//! What git would leave out, read from the files and never by running `git`.
//!
//! The rules are the watcher's (`shell/src-tauri/src/watcher.rs`, `FolderRules` and `excluded`): every `.gitignore`
//! from the repository's top folder down to the folder holding the path, the deeper one with a line for the path
//! deciding (a `!` line included), `.git/info/exclude` the last word. Nothing above the repository's top folder is read,
//! and neither is the person's global git configuration. A repository inside another is its own world: the outer
//! repository's files say nothing about it (the Swift engine asks each repository separately).

use crate::fsinfo::{Entry, composed, composed_str, lstat};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A `.gitignore` over this size is not read (the watcher's limit: it has to give the same answer).
pub(crate) const GITIGNORE_LARGEST: u64 = 64 * 1024;

/// At most this many folders' rules are kept. A folder without a `.gitignore` is a few words; one with is its compiled
/// patterns, under 10 KB typically and 64 KB of source at most, so the cache is under 160 MB only if every one of
/// 16,384 folders had the biggest allowed file, and under 20 MB in any real tree. Past the limit it is emptied and
/// fills again from what is asked next.
const FOLDERS_CACHED: usize = 16_384;

/// What one folder says.
pub(crate) struct DirGit {
    /// What `.git` is here: nothing, a folder (a repository's top), or a file (a submodule or a worktree).
    pub marker: Marker,
    /// Its own `.gitignore`, when it is inside a repository.
    gitignore: Option<Gitignore>,
    /// `.git/info/exclude`, at a repository's top only.
    exclude: Option<Gitignore>,
    /// The folder above, up to the repository's top. `None` at the top, and everywhere outside a repository.
    parent: Option<Arc<DirGit>>,
    /// The folder is in a repository (it is, or is under, a folder holding `.git`).
    in_repo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Marker {
    None,
    Folder,
    File,
}

/// The rules of the folders asked about so far, for one crawl of one chosen folder.
pub(crate) struct GitCache {
    case_insensitive: bool,
    folders: Mutex<HashMap<PathBuf, Arc<DirGit>>>,
    /// `.gitignore` files not read because they were over the limit.
    pub too_big: std::sync::atomic::AtomicUsize,
}

impl GitCache {
    pub fn new(case_insensitive: bool) -> Self {
        GitCache {
            case_insensitive,
            folders: Mutex::new(HashMap::new()),
            too_big: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The rules of `dir`, read once. Looks up the folders above as far as the repository's top (or the root of the
    /// disk, outside any repository).
    pub fn rules(&self, dir: &Path) -> Arc<DirGit> {
        if let Some(found) = self.lookup(dir) {
            return found;
        }
        let marker = match lstat(&dir.join(".git")) {
            Ok(stat) if stat.entry == Entry::Folder => Marker::Folder,
            Ok(_) => Marker::File,
            Err(_) => Marker::None,
        };
        let above = if marker == Marker::None {
            dir.parent().map(|parent| self.rules(parent))
        } else {
            None
        };
        let in_repo = marker != Marker::None || above.as_ref().is_some_and(|above| above.in_repo);
        let gitignore = if in_repo {
            self.load(dir, &dir.join(".gitignore"))
        } else {
            None
        };
        let exclude = if marker == Marker::Folder {
            self.load(dir, &dir.join(".git/info/exclude"))
        } else {
            None
        };
        let rules = Arc::new(DirGit {
            marker,
            gitignore,
            exclude,
            parent: above.filter(|above| above.in_repo),
            in_repo,
        });
        self.store(dir, &rules);
        rules
    }

    /// Forgets every folder's rules, so the files are read again.
    pub fn clear(&self) {
        if let Ok(mut folders) = self.folders.lock() {
            folders.clear();
        }
    }

    fn lookup(&self, dir: &Path) -> Option<Arc<DirGit>> {
        let folders = self.folders.lock().ok()?;
        folders.get(dir).cloned()
    }

    fn store(&self, dir: &Path, rules: &Arc<DirGit>) {
        if let Ok(mut folders) = self.folders.lock() {
            if folders.len() >= FOLDERS_CACHED {
                folders.clear();
            }
            folders.insert(dir.to_path_buf(), Arc::clone(rules));
        }
    }

    /// The ignore file at `file`, whose patterns are relative to `dir`. None when there is no file, it is not text, or
    /// it is too big.
    fn load(&self, dir: &Path, file: &Path) -> Option<Gitignore> {
        let size = std::fs::metadata(file).ok()?.len();
        if size > GITIGNORE_LARGEST {
            self.too_big
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return None;
        }
        let bytes = std::fs::read(file).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        // A byte order mark (Windows editors) is not part of the first line: git skips it.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut builder = GitignoreBuilder::new(composed(dir));
        builder.case_insensitive(self.case_insensitive).ok()?;
        for line in text.lines() {
            // A line that is not a valid pattern (a `[` never closed matches nothing in git) is left out and the others
            // still count, as git does.
            let line = composed_str(line);
            if !crate::lines::has_unclosed_class(&line) {
                let _ = builder.add_line(Some(file.to_path_buf()), &line);
            }
        }
        builder.build().ok()
    }

    /// Git leaves `path` out. `dir` is the folder that holds it. For a folder, ask about it as a folder.
    pub fn ignores(&self, dir: &Path, path: &Path, is_dir: bool) -> bool {
        let rules = self.rules(dir);
        if !rules.in_repo {
            return false;
        }
        let path = composed(path);
        let mut node = Some(&rules);
        let mut top = &rules;
        while let Some(rules) = node {
            if let Some(gitignore) = &rules.gitignore {
                match gitignore.matched(&path, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
            top = rules;
            node = rules.parent.as_ref();
        }
        top.exclude
            .as_ref()
            .is_some_and(|exclude| exclude.matched(&path, is_dir).is_ignore())
    }
}
