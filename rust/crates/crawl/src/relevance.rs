//! Could a change at this path matter? For the watcher, which gets bursts of event paths and must not walk anything.
//!
//! The answer is **conservative**: `true` when unsure (a path that is gone and could have been a folder, a main folder's
//! code-project rule, which is not applied). It is never `false` for a path a crawl keeps, nor for one whose change
//! could change what a crawl keeps (`.gitignore`, `.git`, `.git/info/exclude`, a .NET project file, a main folder's
//! project marker). It uses the same rules as the walk (`RootRun`), so what a crawl leaves out by name, pattern, git or
//! type is `false`.
//!
//! Folders are judged once and remembered (at most [`MAX_FOLDERS`]; past that the memory is emptied). A burst of
//! thousands of paths in a few hundred folders costs a few hundred looks at disk, then one `lstat` at most per path
//! (only when the name alone doesn't say).

use crate::fsinfo::{Entry, lstat};
use crate::plan::{DirVerdict, NameVerdict, Plan, RootRun};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

/// Folders whose verdict is kept (about 100 bytes each).
pub const MAX_FOLDERS: usize = 16_384;

/// Answers "could this path matter?" for a burst of event paths.
pub struct Relevance<'p> {
    plan: &'p Plan,
    runs: Vec<RootRun<'p>>,
    /// Folder → a walk goes into it (every folder from its chosen folder down passes).
    folders: Mutex<HashMap<std::path::PathBuf, bool>>,
}

impl Plan {
    /// An answerer for the watcher. It reads rules from disk as it needs them and remembers them; a `.gitignore` or
    /// project file event passed to [`Relevance::relevant`] makes it forget.
    pub fn relevance(&self) -> Relevance<'_> {
        Relevance {
            plan: self,
            runs: self
                .roots
                .iter()
                .map(|root| RootRun::new(self, root))
                .collect(),
            folders: Mutex::new(HashMap::new()),
        }
    }
}

impl Relevance<'_> {
    /// Could a change at `path` (a file or a folder, there or gone) matter?
    pub fn relevant(&self, path: &Path) -> bool {
        let Some(index) = self.plan.owner(path) else {
            return false;
        };
        let run = &self.runs[index];
        let root = run.root.path.as_path();
        // Files that decide what is left out below their folder.
        if self.plan.widen(path).is_some() {
            self.forget();
            return true;
        }
        if path == root {
            return true;
        }
        // What is in a `bin` or `packages` (and the folder itself coming or going) decides whether it is build output.
        for place in [Some(path), path.parent()].into_iter().flatten() {
            let is_candidate = place
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| crate::presets::DOTNET_FOLDERS.contains(&name));
            if is_candidate && run.reprobe(place) {
                // The folder's verdict may have changed and with it everything below it: say so, and ask again.
                self.forget_folders();
                return true;
            }
        }
        let (Some(parent), Some(name)) = (
            path.parent(),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            return false; // A name that is not text is never kept.
        };
        if !self.enters(index, parent) {
            return false;
        }
        if let NameVerdict::Candidate(_) = run.name_verdict(parent, path, name) {
            return true;
        }
        // The name doesn't make it a file we read, but it may be a folder (or have been one).
        match lstat(path) {
            Ok(stat) if stat.entry == Entry::Folder => self.folder_enters(index, path, name),
            Ok(_) => false,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.folder_enters(index, path, name)
            }
            Err(_) => true,
        }
    }

    /// Folders whose verdict is held.
    pub fn cached_folders(&self) -> usize {
        self.folders.lock().map_or(0, |folders| folders.len())
    }

    fn forget_folders(&self) {
        if let Ok(mut folders) = self.folders.lock() {
            folders.clear();
        }
    }

    fn forget(&self) {
        self.forget_folders();
        for run in &self.runs {
            run.forget();
        }
    }

    fn folder_enters(&self, index: usize, path: &Path, name: &str) -> bool {
        let run = &self.runs[index];
        run.dir_verdict(path, name) == DirVerdict::Enter
    }

    /// A walk reaches `dir`'s contents: the chosen folder and every folder down to `dir` pass.
    fn enters(&self, index: usize, dir: &Path) -> bool {
        let run = &self.runs[index];
        let root = run.root.path.as_path();
        if !dir.starts_with(root) {
            return false;
        }
        if let Ok(folders) = self.folders.lock()
            && let Some(known) = folders.get(dir)
        {
            return *known;
        }
        let answer = if dir == root {
            run.root_verdict() == DirVerdict::Enter
        } else {
            match (dir.parent(), dir.file_name().and_then(|name| name.to_str())) {
                (Some(parent), Some(name)) => {
                    self.enters(index, parent) && self.folder_enters(index, dir, name)
                }
                _ => false,
            }
        };
        if let Ok(mut folders) = self.folders.lock() {
            if folders.len() >= MAX_FOLDERS {
                folders.clear();
            }
            folders.insert(dir.to_path_buf(), answer);
        }
        answer
    }
}
