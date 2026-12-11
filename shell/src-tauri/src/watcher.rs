//! Watching the chosen folders: a change where indexing reads asks the index helper to sync, two seconds after the last
//! one (a camera import or an unzip is a burst of events); in code search's folders a minute after the code goes quiet
//! (ten at most), as on the Mac, so the code index doesn't follow every save. `notify` uses ReadDirectoryChangesW on Windows, inotify on
//! Linux, FSEvents on a Mac. Changes where the crawl never goes are passed over (the engine's `Rules.isWalked`): hidden
//! folders (a leading dot, or Windows' hidden flag, which AppData has), developer folders, `.noindex` folders, skipped
//! folders, and DigUp's own index. Code search's watcher also passes over what git ignores and the folders the engine
//! never walks for code (`CodeFilter`), so a build writing to bin/ and obj/ doesn't start a re-read of every code folder.
//! With a home folder chosen, other apps' caches would ask for a sync every few seconds.

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::Match;
use notify::{RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// The longest a steady stream of changes may keep a run waiting: ten minutes from the first change of a burst.
pub const LONGEST_WAIT: Duration = Duration::from_secs(600);
/// Signals waiting for the thread that runs `changed`: a change is only "look again", so one more while it is full adds
/// nothing, and the queue can't grow however many events come.
const PENDING: usize = 4;

/// `longest`, never more than `LONGEST_WAIT`.
fn clamped(longest: Duration) -> Duration {
    longest.min(LONGEST_WAIT)
}

/// `path` as the system's events spell it: symlinks resolved (FSEvents and inotify give real paths, so a chosen folder that
/// is a link, or under one like /tmp, would match none of them). A path that isn't there yet is resolved by its folder.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent().and_then(|parent| parent.canonicalize().ok()), path.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// Runs `changed` after each burst of signals: once none has come for `quiet`, or `longest` after the burst began.
fn run_bursts(receiver: mpsc::Receiver<()>, quiet: Duration, longest: Duration, changed: impl Fn()) {
    let longest = clamped(longest);
    while receiver.recv().is_ok() {
        let began = std::time::Instant::now();
        while began.elapsed() < longest && receiver.recv_timeout(quiet).is_ok() {}
        changed();
    }
}

/// Folders the crawl never walks into, by name: the engine's `Rules.skippedFolderNames`.
const DEVELOPER_FOLDERS: [&str; 8] =
    ["node_modules", "bower_components", "venv", "site-packages", "__pycache__", "DerivedData", "Pods", "Carthage"];

pub struct FolderWatcher {
    _watcher: Option<notify::RecommendedWatcher>,
}

/// Event messages waiting for the thread that judges them. Past it the rest are dropped and the burst says "anything may
/// have changed" (an empty list).
const EVENTS_WAITING: usize = 256;
/// The most changed paths one burst carries; past it the burst says "anything may have changed".
pub const MOST_PATHS: usize = 1000;

/// The paths of one burst, as the engine is told them: none means "look at everything".
fn drained(paths: &mut std::collections::BTreeSet<PathBuf>, overflow: &mut bool) -> Vec<PathBuf> {
    let all = std::mem::take(paths);
    if std::mem::take(overflow) { Vec::new() } else { all.into_iter().collect() }
}

impl FolderWatcher {
    /// Watches `folders` (less `skipped` inside them); `changed` runs on the watcher's own thread after each burst of
    /// changes: once nothing has changed for `quiet`, or `longest` after the burst began. Dropping it stops.
    #[cfg(test)]
    pub fn start(folders: &[PathBuf], skipped: Vec<PathBuf>, ignore: Option<PathBuf>, code: bool, quiet: Duration,
                 longest: Duration, changed: impl Fn() + Send + 'static) -> FolderWatcher {
        Self::start_with(folders, skipped, ignore, code, quiet, longest, |_| false, changed)
    }

    /// The main folders' watcher for files of the Swift engine: changes to files `not_ours` says are the other engine's
    /// (plain text) wake nothing.
    pub fn start_dropping(folders: &[PathBuf], skipped: Vec<PathBuf>, ignore: Option<PathBuf>, quiet: Duration,
                          longest: Duration, not_ours: impl Fn(&Path) -> bool + Send + 'static, changed: impl Fn() + Send + 'static)
                          -> FolderWatcher {
        Self::start_with(folders, skipped, ignore, false, quiet, longest, not_ours, changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_with(folders: &[PathBuf], skipped: Vec<PathBuf>, ignore: Option<PathBuf>, code: bool, quiet: Duration,
                  longest: Duration, not_ours: impl Fn(&Path) -> bool + Send + 'static, changed: impl Fn() + Send + 'static) -> FolderWatcher {
        let (sender, receiver) = mpsc::sync_channel::<()>(PENDING);
        // The events carry real paths: what is compared with them is resolved the same way, once, here.
        let roots: Vec<PathBuf> = folders.iter().map(|folder| resolved(folder)).collect();
        let skipped: Vec<PathBuf> = skipped.iter().map(|folder| resolved(folder)).collect();
        let ignore = ignore.map(|folder| resolved(&folder));
        let roots_watched = roots.clone();
        let mut filter = code.then(CodeFilter::default);
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else { return };
            if event.kind.is_access() {
                return;
            }
            let ours = |path: &PathBuf| ignore.as_ref().is_some_and(|folder| path.starts_with(folder));
            // No paths: the system dropped events (an overflow), so anything may have changed.
            if event.paths.is_empty() || event.paths.iter().any(|path| !ours(path) && !not_ours(path) && relevant(filter.as_mut(), path, &roots, &skipped)) {
                let _ = sender.try_send(());
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                eprintln!("digup-shell: can't watch folders: {error}");
                return FolderWatcher { _watcher: None };
            }
        };
        for folder in &roots_watched {
            if let Err(error) = watcher.watch(folder, RecursiveMode::Recursive) {
                eprintln!("digup-shell: can't watch {}: {error}", folder.display());
            }
        }
        std::thread::spawn(move || run_bursts(receiver, quiet, longest, changed));
        FolderWatcher { _watcher: Some(watcher) }
    }
}

impl FolderWatcher {
    /// Watches the folders of `config` (main and code) and passes on the paths whose change could matter to the crawl:
    /// `crawl`'s own `relevance()` judges them, with the same config the engine is given, so a build writing into `bin/`
    /// or `node_modules/` wakes nothing. `changed` runs after a burst (`quiet` after the last relevant change, or `longest`
    /// after it began) with the paths, at most `MOST_PATHS`, as the config spells them; an empty list means anything may
    /// have changed (the system dropped events, or there were too many). `ignore` is a folder whose changes are never
    /// ours (the app's own index).
    pub fn start_planned(config: crawl::Config, ignore: Option<PathBuf>, quiet: Duration, longest: Duration,
                         changed: impl Fn(Vec<PathBuf>) + Send + 'static) -> FolderWatcher {
        let originals: Vec<PathBuf> = config.main.iter().cloned().chain(config.code.iter().map(|folder| folder.path.clone())).collect();
        let pairs: Vec<(PathBuf, PathBuf)> = originals.iter().map(|folder| (resolved(folder), folder.clone())).collect();
        // The events carry real paths: the plan is made over the same.
        let mut real = config.clone();
        real.main = config.main.iter().map(|folder| resolved(folder)).collect();
        for folder in &mut real.code {
            folder.path = resolved(&folder.path);
            folder.excluded_folders = folder.excluded_folders.iter().map(|skipped| resolved(skipped)).collect();
        }
        let ignore = ignore.map(|folder| resolved(&folder));
        let (events, inbox) = mpsc::sync_channel::<Vec<PathBuf>>(EVENTS_WAITING);
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost = dropped.clone();
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else { return };
            if event.kind.is_access() {
                return;
            }
            if events.try_send(event.paths).is_err() {
                lost.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                eprintln!("digup-shell: can't watch folders: {error}");
                return FolderWatcher { _watcher: None };
            }
        };
        for (folder, _) in &pairs {
            if let Err(error) = watcher.watch(folder, RecursiveMode::Recursive) {
                eprintln!("digup-shell: can't watch {}: {error}", folder.display());
            }
        }
        std::thread::spawn(move || {
            let plan = crawl::Plan::new(&real);
            let relevance = plan.relevance();
            let back = |path: &Path| -> PathBuf {
                pairs.iter().find_map(|(real, original)| path.strip_prefix(real).ok().map(|rest| original.join(rest))).unwrap_or_else(|| path.to_path_buf())
            };
            let (mut paths, mut overflow) = (std::collections::BTreeSet::new(), false);
            // Whether this message held a change that matters.
            let take = |message: Vec<PathBuf>, paths: &mut std::collections::BTreeSet<PathBuf>, overflow: &mut bool| -> bool {
                if dropped.swap(false, std::sync::atomic::Ordering::SeqCst) || message.is_empty() {
                    *overflow = true;
                    return true;
                }
                let mut mattered = false;
                for path in message.iter().filter(|path| !ignore.as_ref().is_some_and(|folder| path.starts_with(folder))) {
                    if relevance.relevant(path) {
                        mattered = true;
                        if paths.len() >= MOST_PATHS {
                            *overflow = true;
                        } else {
                            paths.insert(back(path));
                        }
                    }
                }
                mattered
            };
            'bursts: loop {
                // Until something that matters.
                loop {
                    let Ok(message) = inbox.recv() else { return };
                    if take(message, &mut paths, &mut overflow) {
                        break;
                    }
                }
                let (began, mut last) = (std::time::Instant::now(), std::time::Instant::now());
                while began.elapsed() < clamped(longest) {
                    let Some(wait) = quiet.checked_sub(last.elapsed()).filter(|wait| !wait.is_zero()) else { break };
                    match inbox.recv_timeout(wait) {
                        Ok(message) => {
                            if take(message, &mut paths, &mut overflow) {
                                last = std::time::Instant::now();
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            changed(drained(&mut paths, &mut overflow));
                            break 'bursts;
                        }
                    }
                }
                changed(drained(&mut paths, &mut overflow));
            }
        });
        FolderWatcher { _watcher: Some(watcher) }
    }
}

/// A change at `path` counts: for the code watcher (`filter`) also what git would ignore is passed over.
fn relevant(filter: Option<&mut CodeFilter>, path: &Path, roots: &[PathBuf], skipped: &[PathBuf]) -> bool {
    match filter {
        Some(filter) => filter.counts(path, roots, skipped),
        None => walked(path, roots, skipped),
    }
}

/// The crawl reads `path`: it's inside a chosen folder, and nothing on the way to it from there is skipped. A skipped
/// folder counts only inside the chosen folders that contain it (one chosen inside it is read whole).
fn walked(path: &Path, roots: &[PathBuf], skipped: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let Ok(below) = path.strip_prefix(root) else { return false };
        let mut folder = root.clone();
        below.components().all(|part| {
            folder.push(part);
            let name = part.as_os_str().to_string_lossy();
            !(name.starts_with('.')
                || DEVELOPER_FOLDERS.contains(&name.as_ref())
                || name.ends_with(".noindex")
                || skipped.contains(&folder)
                || hidden(&folder))
        })
    })
}

/// Folders code search never goes into, by name: the engine's `Rules.codeSkippedFolderNames` (Sources/DigUpKit/Rules.swift).
/// The engine also skips a folder whose `.git` is a file (a submodule or a worktree); `FolderRules::submodule` is that.
const CODE_SKIPPED_FOLDERS: [&str; 23] = [
    "vendor", "Vendor", "vendored", "third_party", "third-party", "thirdparty", "3rdparty", "external", "extern", "deps",
    "build", "Build", "dist", "out", "target", "obj", "coverage", "htmlcov", "generated", "__generated__", "wandb",
    "mlruns", "lightning_logs",
];

/// At most this many folders' rules are kept; past it the cache is emptied and fills again from what changes next. A
/// folder's entry is a few words, plus its compiled .gitignore (typically under 10 KB), and a .gitignore over
/// `GITIGNORE_LARGEST` bytes isn't read, so the cache holds under 64 MB even at its worst.
const RULES_CACHED: usize = 1024;
const GITIGNORE_LARGEST: u64 = 64 * 1024;

/// What one folder says about git: the repository it belongs to (the nearest folder at or above it holding `.git`), its
/// own .gitignore, and for a repository's top folder `.git/info/exclude`.
struct FolderRules {
    repo: Option<PathBuf>,
    /// `.git` here is a file: a submodule or a worktree, which the crawl skips.
    submodule: bool,
    gitignore: Option<Gitignore>,
    exclude: Option<Gitignore>,
}

/// Which changes the code watcher counts: what the crawl walks (`walked`), less the folders code search never goes into,
/// less what git ignores. Git's rules: every .gitignore from the repository's top folder down to the changed path's
/// folder, deeper ones winning, then `.git/info/exclude`; a path inside an excluded folder is excluded whatever a `!` line
/// says. The global excludes file (core.excludesFile) isn't read. A file git tracks that a pattern also matches is
/// treated as ignored: telling them apart would need git's index read on every event.
#[derive(Default)]
struct CodeFilter {
    cache: HashMap<PathBuf, Arc<FolderRules>>,
}

impl CodeFilter {
    /// A change at `path` (it may be gone by now) counts.
    fn counts(&mut self, path: &Path, roots: &[PathBuf], skipped: &[PathBuf]) -> bool {
        // A .gitignore changing changes what is ignored below its folder: its cached rules go, and it counts as a file
        // of that folder (the hidden-file rule would drop it).
        if path.file_name().is_some_and(|name| name == ".gitignore") {
            let Some(folder) = path.parent() else { return false };
            self.cache.remove(folder);
            return self.reads(path, folder, roots, skipped);
        }
        // `.git` appearing or going (git init, a clone, a delete) changes which folders are repositories.
        if path.file_name().is_some_and(|name| name == ".git") {
            self.cache.clear();
            return false;
        }
        if path.ends_with(".git/info/exclude") {
            self.cache.clear();
            return path.ancestors().nth(3).is_some_and(|repo| self.reads(path, repo, roots, skipped));
        }
        self.reads(path, path, roots, skipped)
    }

    /// `path` is read: `walk` (the path itself, or the folder of a .gitignore) is walked, and nothing from its chosen
    /// folder down is skipped by name, is a submodule, or is ignored by git. Names go first: no file is read for them.
    fn reads(&mut self, path: &Path, walk: &Path, roots: &[PathBuf], skipped: &[PathBuf]) -> bool {
        if !walked(walk, roots, skipped) {
            return false;
        }
        // The most specific chosen folder: one chosen inside another is read from its own top.
        let Some(root) = roots.iter().filter(|root| path.starts_with(root)).max_by_key(|root| root.components().count())
        else { return false };
        let Ok(below) = path.strip_prefix(root) else { return false };
        let parts: Vec<_> = below.components().collect();
        if parts.iter().any(|part| part.as_os_str().to_str().is_some_and(|name| CODE_SKIPPED_FOLDERS.contains(&name))) {
            return false;
        }
        let mut folder = root.clone();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            folder.push(part);
            if self.rules(&folder).submodule {
                return false;
            }
        }
        !self.ignored(path, root)
    }

    /// The rules of `folder`, read once and kept.
    fn rules(&mut self, folder: &Path) -> Arc<FolderRules> {
        if let Some(found) = self.cache.get(folder) {
            return found.clone();
        }
        let above = folder.parent().and_then(|parent| self.rules(parent).repo.clone());
        let (repo, submodule, own_git_folder) = match std::fs::symlink_metadata(folder.join(".git")) {
            Ok(git) => (Some(folder.to_path_buf()), !git.is_dir(), git.is_dir()),
            Err(_) => (above, false, false),
        };
        let gitignore = repo.is_some().then(|| load(folder, &folder.join(".gitignore"))).flatten();
        let exclude = own_git_folder.then(|| load(folder, &folder.join(".git/info/exclude"))).flatten();
        let rules = Arc::new(FolderRules { repo, submodule, gitignore, exclude });
        if self.cache.len() >= RULES_CACHED {
            self.cache.clear();
        }
        self.cache.insert(folder.to_path_buf(), rules.clone());
        rules
    }

    /// Git ignores `path`, looking only at what's below `root` (a chosen folder is read whatever its own parents say).
    fn ignored(&mut self, path: &Path, root: &Path) -> bool {
        let Some(parent) = path.parent() else { return false };
        let Some(repo) = self.rules(parent).repo.clone() else { return false };
        let Ok(below_repo) = path.strip_prefix(&repo) else { return false };
        let parts: Vec<_> = below_repo.components().collect();
        // chain[i] holds the rules of the folder that contains the i-th path from the repository's top (the top first).
        let mut chain = Vec::with_capacity(parts.len());
        let mut folder = repo.clone();
        chain.push(self.rules(&folder));
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            folder.push(part);
            chain.push(self.rules(&folder));
        }
        let mut candidate = repo;
        for (index, part) in parts.iter().enumerate() {
            candidate.push(part);
            if !candidate.starts_with(root) || candidate == root {
                continue;
            }
            // Every folder on the way is judged as a folder, and one excluded folder excludes all below it. The path
            // itself is a file or a folder as it is now; gone already (a delete), it may have been either.
            let kinds: &[bool] = if index + 1 < parts.len() {
                &[true]
            } else {
                match std::fs::symlink_metadata(&candidate) {
                    Ok(found) if found.is_dir() => &[true],
                    Ok(_) => &[false],
                    Err(_) => &[false, true],
                }
            };
            if kinds.iter().any(|&is_dir| excluded(&chain[..=index], &candidate, is_dir)) {
                return true;
            }
        }
        false
    }
}

/// `chain` is the rules of the folders from a repository's top down to the one holding `path`. The deepest .gitignore
/// with a line for `path` decides, `!` lines included; `.git/info/exclude` is the last word only when none has.
fn excluded(chain: &[Arc<FolderRules>], path: &Path, is_dir: bool) -> bool {
    for rules in chain.iter().rev() {
        let Some(gitignore) = &rules.gitignore else { continue };
        match gitignore.matched(path, is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
    }
    chain.first().and_then(|top| top.exclude.as_ref()).is_some_and(|exclude| exclude.matched(path, is_dir).is_ignore())
}

/// The ignore file at `file`, whose patterns are relative to `folder`; none when there's no file (or it's too big to
/// keep, which is said).
fn load(folder: &Path, file: &Path) -> Option<Gitignore> {
    let size = std::fs::metadata(file).ok()?.len();
    if size > GITIGNORE_LARGEST {
        eprintln!("digup-shell: not reading {} ({size} bytes)", file.display());
        return None;
    }
    let mut builder = GitignoreBuilder::new(folder);
    if let Some(error) = builder.add(file) {
        eprintln!("digup-shell: {}: {error}", file.display());
    }
    builder.build().ok()
}

/// Windows' hidden flag; elsewhere a leading dot is the rule, checked above.
#[cfg(windows)]
fn hidden(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn hidden(_: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{clamped, relevant, run_bursts, walked, CodeFilter, FolderWatcher, LONGEST_WAIT};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A scratch folder that goes away with it.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let folder = std::env::temp_dir()
                .join(format!("digup-watcher-test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::SeqCst)));
            std::fs::create_dir_all(&folder).unwrap();
            Scratch(std::fs::canonicalize(folder).unwrap())
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            file
        }

        fn repo(&self, path: &str) -> PathBuf {
            let folder = self.0.join(path);
            std::fs::create_dir_all(folder.join(".git/info")).unwrap();
            folder
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Whether a change at `path` counts for a code watcher over `root`.
    fn counts(filter: &mut CodeFilter, root: &Path, path: &Path) -> bool {
        filter.counts(path, &[root.to_path_buf()], &[])
    }

    #[test]
    fn root_gitignore_silences_bin_and_obj() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.gitignore", "bin/\nobj/\n");
        scratch.write("app/bin/Debug/app.dll", "");
        scratch.write("app/Program.cs", "");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("bin/Debug/app.dll")));
        assert!(!counts(&mut filter, &repo, &repo.join("obj/project.assets.json")));
        assert!(counts(&mut filter, &repo, &repo.join("Program.cs")));
    }

    #[test]
    fn nested_gitignore_applies_below_its_folder_only() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/web/.gitignore", "generated.ts\n");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("web/generated.ts")));
        assert!(!counts(&mut filter, &repo, &repo.join("web/src/generated.ts")));
        assert!(counts(&mut filter, &repo, &repo.join("api/generated.ts")));
    }

    #[test]
    fn deeper_negation_beats_a_parent_pattern() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.gitignore", "*.log\n");
        scratch.write("app/keep/.gitignore", "!important.log\n");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("keep/other.log")));
        assert!(counts(&mut filter, &repo, &repo.join("keep/important.log")));
    }

    #[test]
    fn excluded_parent_beats_negation() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.gitignore", "build_out/\n!build_out/keep.txt\n");
        scratch.write("app/build_out/keep.txt", "");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("build_out/keep.txt")));
    }

    #[test]
    fn info_exclude_is_honored() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.git/info/exclude", "scratch/\n");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("scratch/a.rs")));
        assert!(counts(&mut filter, &repo, &repo.join("src/a.rs")));
    }

    #[test]
    fn gitignore_wins_over_info_exclude() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.git/info/exclude", "*.tmp\n");
        scratch.write("app/.gitignore", "!keep.tmp\n");
        let mut filter = CodeFilter::default();
        assert!(counts(&mut filter, &repo, &repo.join("keep.tmp")));
        assert!(!counts(&mut filter, &repo, &repo.join("other.tmp")));
    }

    #[test]
    fn outside_a_repository_no_gitignore_applies() {
        let scratch = Scratch::new();
        scratch.write("loose/.gitignore", "bin/\n");
        let root = scratch.0.join("loose");
        let mut filter = CodeFilter::default();
        assert!(counts(&mut filter, &root, &root.join("bin/app.dll")));
    }

    #[test]
    fn a_chosen_folder_inside_a_repo_follows_the_repos_gitignores() {
        let scratch = Scratch::new();
        scratch.repo("mono");
        scratch.write("mono/.gitignore", "dist_files/\n");
        let root = scratch.0.join("mono/services/api");
        std::fs::create_dir_all(&root).unwrap();
        let mut filter = CodeFilter::default();
        assert!(counts(&mut filter, &root, &root.join("main.go")));
        scratch.write("mono/services/.gitignore", "*.gen.go\n");
        filter.counts(&scratch.0.join("mono/services/.gitignore"), std::slice::from_ref(&root), &[]);
        assert!(!counts(&mut filter, &root, &root.join("x.gen.go")));
    }

    #[test]
    fn editing_a_gitignore_counts_and_takes_effect() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        let rules = scratch.write("app/.gitignore", "bin/\n");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join("bin/a.dll")));
        std::fs::write(&rules, "obj/\n").unwrap();
        assert!(counts(&mut filter, &repo, &rules));
        assert!(counts(&mut filter, &repo, &repo.join("bin/a.dll")));
        assert!(!counts(&mut filter, &repo, &repo.join("obj/a.dll")));
    }

    #[test]
    fn a_deleted_file_in_an_ignored_folder_does_not_count() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.gitignore", "bin/\n");
        let mut filter = CodeFilter::default();
        // Nothing exists at these paths: the events arrive after the delete.
        assert!(!counts(&mut filter, &repo, &repo.join("bin/gone/old.dll")));
        assert!(!counts(&mut filter, &repo, &repo.join("bin")));
        assert!(counts(&mut filter, &repo, &repo.join("src/gone.rs")));
    }

    #[test]
    fn folders_the_engine_never_walks_are_skipped_by_name() {
        let scratch = Scratch::new();
        let root = scratch.0.join("code");
        std::fs::create_dir_all(&root).unwrap();
        let mut filter = CodeFilter::default();
        for name in ["vendor/x.go", "third_party/a.c", "dist/app.js", "target/debug/a.rs", "obj/a.cs", "wandb/run/code.py"] {
            assert!(!counts(&mut filter, &root, &root.join(name)), "{name}");
        }
        assert!(counts(&mut filter, &root, &root.join("src/app.js")));
    }

    #[test]
    fn a_submodule_or_worktree_is_skipped() {
        let scratch = Scratch::new();
        let root = scratch.0.join("code");
        scratch.write("code/lib/.git", "gitdir: ../.git/modules/lib\n");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &root, &root.join("lib/a.rs")));
        assert!(counts(&mut filter, &root, &root.join("src/a.rs")));
    }

    #[test]
    fn git_internals_stay_out_but_the_exclude_file_counts() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        let mut filter = CodeFilter::default();
        assert!(!counts(&mut filter, &repo, &repo.join(".git/index.lock")));
        assert!(!counts(&mut filter, &repo, &repo.join(".eslintrc")));
        scratch.write("app/.git/info/exclude", "gen/\n");
        assert!(counts(&mut filter, &repo, &repo.join(".git/info/exclude")));
        assert!(!counts(&mut filter, &repo, &repo.join("gen/a.rs")));
    }

    #[test]
    fn the_rule_cache_stays_bounded() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        let mut filter = CodeFilter::default();
        for index in 0..3000 {
            counts(&mut filter, &repo, &repo.join(format!("f{index}/a.rs")));
        }
        assert!(filter.cache.len() <= super::RULES_CACHED, "{}", filter.cache.len());
    }

    #[test]
    fn a_build_writing_into_bin_and_node_modules_wakes_nothing_and_a_source_change_sends_its_path() {
        use std::sync::mpsc;
        use std::time::Duration;
        let scratch = Scratch::new();
        let code = scratch.0.join("app");
        for folder in ["src", "node_modules/dep", "bin/Debug"] {
            std::fs::create_dir_all(code.join(folder)).unwrap();
        }
        std::fs::write(code.join("app.csproj"), "<Project/>").unwrap();
        let mut config = crawl::Config::default();
        config.code.push(crawl::CodeFolder::new(&code));
        let (sender, receiver) = mpsc::channel();
        let _watcher = FolderWatcher::start_planned(config, None, Duration::from_millis(300), Duration::from_secs(5), move |paths| {
            let _ = sender.send(paths);
        });
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(code.join("node_modules/dep/index.js"), "x").unwrap();
        std::fs::write(code.join("bin/Debug/app.dll"), "x").unwrap();
        assert!(receiver.recv_timeout(Duration::from_secs(2)).is_err(), "build output woke the watcher");
        std::fs::write(code.join("src/Program.cs"), "class A {}").unwrap();
        let paths = receiver.recv_timeout(Duration::from_secs(10)).expect("a source file's change is passed on");
        assert_eq!(paths.len(), 1, "{paths:?}");
        assert!(paths[0].ends_with("src/Program.cs"), "{paths:?}");
    }

    #[test]
    fn the_main_watcher_ignores_gitignore_files() {
        let scratch = Scratch::new();
        let repo = scratch.repo("app");
        scratch.write("app/.gitignore", "bin/\n");
        let roots = vec![repo.clone()];
        assert!(relevant(None, &repo.join("bin/a.dll"), &roots, &[]));
        assert!(!relevant(None, &repo.join(".gitignore"), &roots, &[]));
        assert!(relevant(None, &repo.join("vendor/a.go"), &roots, &[]));
    }

    #[test]
    fn walks_where_the_crawl_goes() {
        let home = PathBuf::from("/home/me");
        let roots = vec![home.clone(), home.join("Pictures/.private/shared")];
        let skipped = vec![home.join("Music"), home.join("Music/Mixes")];
        let read = |path: &str| walked(&home.join(path), &roots, &skipped);
        assert!(read("Documents/notes.md"));
        assert!(!read(".cache/thumbnails/x.png"));
        assert!(!read("code/app/node_modules/pkg/index.js"));
        assert!(!read("Archive.noindex/old.pdf"));
        assert!(!read("Music/song.mp3"));
        assert!(!read("Music/Mixes/one.mp3"));
        // A folder chosen inside a hidden or skipped one is read whole.
        assert!(read("Pictures/.private/shared/photo.jpg"));
        assert!(!walked(&PathBuf::from("/elsewhere/file.txt"), &roots, &skipped));
    }

    // Symlinked folders, steady streams, bounded queues

    #[cfg(unix)]
    #[test]
    fn a_chosen_folder_that_is_a_symlink_still_sees_its_changes() {
        let scratch = Scratch::new();
        let real = scratch.0.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watcher = FolderWatcher::start(std::slice::from_ref(&link), Vec::new(), None, false, std::time::Duration::from_millis(100),
                                            std::time::Duration::from_secs(2), move || {
                                                let _ = sender.send(());
                                            });
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::write(real.join("a.txt"), "x").unwrap();
        assert!(receiver.recv_timeout(std::time::Duration::from_secs(8)).is_ok(), "no run after a change under a symlinked folder");
    }

    #[cfg(unix)]
    #[test]
    fn a_skipped_folder_chosen_by_its_link_spelling_is_still_skipped() {
        let scratch = Scratch::new();
        let real = scratch.0.join("real");
        std::fs::create_dir_all(real.join("cache")).unwrap();
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watcher = FolderWatcher::start(std::slice::from_ref(&link), vec![link.join("cache")], None, false, std::time::Duration::from_millis(100),
                                            std::time::Duration::from_secs(2), move || {
                                                let _ = sender.send(());
                                            });
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::write(real.join("cache/a.tmp"), "x").unwrap();
        assert!(receiver.recv_timeout(std::time::Duration::from_secs(3)).is_err(), "a skipped folder started a run");
    }

    #[test]
    fn a_steady_stream_of_changes_still_leads_to_a_run() {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<()>(4);
        let runs = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = runs.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let feeder = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let _ = sender.try_send(());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        let worker = std::thread::spawn(move || {
            run_bursts(receiver, std::time::Duration::from_millis(100), std::time::Duration::from_millis(300), move || {
                counted.fetch_add(1, Ordering::SeqCst);
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(1_200));
        let during = runs.load(Ordering::SeqCst);
        stop.store(true, Ordering::SeqCst);
        feeder.join().unwrap();
        worker.join().unwrap();
        assert!(during >= 2, "{during} runs in 1.2 s of constant changes");
    }

    #[test]
    fn the_longest_wait_is_ten_minutes_whatever_the_caller_asks() {
        assert_eq!(clamped(std::time::Duration::MAX), LONGEST_WAIT);
        assert_eq!(clamped(std::time::Duration::from_secs(5)), std::time::Duration::from_secs(5));
        assert_eq!(LONGEST_WAIT, std::time::Duration::from_secs(600));
    }

    #[test]
    fn the_queue_of_signals_is_bounded() {
        let (sender, _receiver) = std::sync::mpsc::sync_channel::<()>(super::PENDING);
        let accepted = (0..100_000).filter(|_| sender.try_send(()).is_ok()).count();
        assert_eq!(accepted, super::PENDING);
    }
}
