//! The config made ready, and the one decision every part of the crate asks: is this folder walked, is this file kept.
//!
//! The walk, `changes_for` and `count` all call the functions of [`RootRun`] below, so a path gets the same answer
//! whichever way it is asked about.

use crate::config::{CodeFolder, CodeTypes, Config, Limits};
use crate::fsinfo::{self, Entry, Stat, composed, composed_str, folded, lstat};
use crate::gitrules::{GitCache, Marker};
use crate::lines::{self, Line, LineProblem, LineProblemKind, RuleList};
use crate::presets::{self, Preset};
use engine::kinds::{self, Classification, FileKind};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// A pattern or a folder in the config that could not be used. The rest of the config still works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A line of a list that is no good or can't work. The rest of the list is used.
    Pattern {
        /// The code folder whose own list it is; none for the app-wide list.
        folder: Option<PathBuf>,
        /// Which line, and what is wrong.
        problem: LineProblem,
    },
    /// A folder given as a relative path. Folders are absolute.
    RelativePath {
        /// The path, as written.
        path: PathBuf,
    },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Pattern { folder, problem } => {
                let list = match folder {
                    Some(folder) => format!("the list of {}", folder.display()),
                    None => "the ignore list".to_owned(),
                };
                match &problem.kind {
                    LineProblemKind::Invalid { message } => write!(
                        f,
                        "line {} of {list}, \"{}\", can't be used: {message}",
                        problem.line, problem.text
                    ),
                    LineProblemKind::NeverBroughtBack { under } => write!(
                        f,
                        "line {} of {list}, \"{}\", can't work: \"{under}\" is left out, and nothing below a folder that is left out comes back",
                        problem.line, problem.text
                    ),
                    LineProblemKind::TooMany => write!(
                        f,
                        "{list} has more than {} lines: line {} and the ones after it are not used",
                        crate::MAX_LINES,
                        problem.line
                    ),
                }
            }
            Problem::RelativePath { path } => {
                write!(f, "\"{}\" is not an absolute path", path.display())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Main,
    Code,
}

/// Which types a code folder reads.
enum TypeFilter {
    All,
    Only(HashSet<String>),
}

impl TypeFilter {
    fn new(types: &CodeTypes) -> Self {
        match types {
            CodeTypes::All => TypeFilter::All,
            CodeTypes::Only(list) => TypeFilter::Only(
                list.iter()
                    .map(|item| folded(item.trim().trim_start_matches(['*', '.'])))
                    .filter(|item| !item.is_empty())
                    .collect(),
            ),
        }
    }

    fn allows(&self, name: &str) -> bool {
        match self {
            TypeFilter::All => true,
            TypeFilter::Only(chosen) => {
                let lower = folded(name);
                let ext = kinds::extension_of(name);
                chosen.contains(&ext)
                    || chosen.contains(&lower)
                    // The engine reads every `Dockerfile*` as code.
                    || (lower.starts_with("dockerfile") && chosen.contains("dockerfile"))
            }
        }
    }
}

pub(crate) struct RootPlan {
    pub path: PathBuf,
    pub mode: Mode,
    excluded_folders: Vec<PathBuf>,
    /// The folder's own list, numbered.
    pub(crate) patterns: Vec<Line>,
    /// The app-wide list, numbered.
    pub(crate) app: Vec<Line>,
    enabled: Vec<Preset>,
    respect_gitignore: bool,
    types: TypeFilter,
    /// The paths of other chosen folders inside this one: their files are theirs.
    pub inner_roots: Vec<PathBuf>,
}

/// The config, checked and ready.
pub struct Plan {
    pub(crate) roots: Vec<RootPlan>,
    pub(crate) limits: Limits,
    pub(crate) main_types: HashSet<String>,
    home: Option<PathBuf>,
    problems: Vec<Problem>,
}

/// `a/b/` and `a/./b` are `a/b`. No link is resolved: paths are reported as they were given.
fn tidy(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| !matches!(part, Component::CurDir))
        .collect()
}

impl Plan {
    /// Checks `config`. A pattern that is not valid is left out and named in [`Plan::problems`]; the rest is used.
    pub fn new(config: &Config) -> Plan {
        let mut problems = Vec::new();
        for problem in lines::check_lines(&config.excluded_patterns) {
            problems.push(Problem::Pattern {
                folder: None,
                problem,
            });
        }
        let app = lines::numbered(&config.excluded_patterns);
        let mut roots: Vec<RootPlan> = Vec::new();
        for folder in &config.code {
            if !folder.path.is_absolute() {
                problems.push(Problem::RelativePath {
                    path: folder.path.clone(),
                });
                continue;
            }
            let path = tidy(&folder.path);
            if roots.iter().any(|root| root.path == path) {
                continue; // The first one given wins.
            }
            roots.push(RootPlan::code(path, folder, app.clone(), &mut problems));
        }
        for folder in &config.main {
            if !folder.is_absolute() {
                problems.push(Problem::RelativePath {
                    path: folder.clone(),
                });
                continue;
            }
            let path = tidy(folder);
            if roots.iter().any(|root| root.path == path) {
                continue; // Also a code folder: code wins.
            }
            roots.push(RootPlan::main(path, app.clone()));
        }
        for excluded in &config.main_excluded {
            if !excluded.is_absolute() {
                problems.push(Problem::RelativePath {
                    path: excluded.clone(),
                });
                continue;
            }
            let excluded = tidy(excluded);
            // Each main folder that holds it leaves it out. A chosen folder is never left out by this list (the person
            // chose it), so a path equal to the folder is not taken, and a chosen folder inside one is walked on its own.
            for root in roots
                .iter_mut()
                .filter(|root| root.mode == Mode::Main && excluded.starts_with(&root.path))
                .filter(|root| excluded != root.path)
            {
                if !root.excluded_folders.contains(&excluded) {
                    root.excluded_folders.push(excluded.clone());
                }
            }
        }
        let all: Vec<PathBuf> = roots.iter().map(|root| root.path.clone()).collect();
        for root in &mut roots {
            root.inner_roots = all
                .iter()
                .filter(|other| **other != root.path && other.starts_with(&root.path))
                .cloned()
                .collect();
        }
        let mut limits = config.limits.clone();
        limits.threads = limits.threads.clamp(1, crate::config::MAX_THREADS);
        Plan {
            roots,
            limits,
            main_types: config
                .main_types
                .iter()
                .map(|ext| folded(ext.trim_start_matches('.')))
                .collect(),
            home: config.home.as_ref().map(|home| tidy(home)),
            problems,
        }
    }

    /// What in the config could not be used.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// The chosen folders that are read, in the order they were given (code folders first).
    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(|root| root.path.as_path())
    }

    /// The deepest chosen folder that holds `path`, a code folder when two are the same.
    pub(crate) fn owner(&self, path: &Path) -> Option<usize> {
        self.roots
            .iter()
            .enumerate()
            .filter(|(_, root)| path.starts_with(&root.path))
            .max_by_key(|(_, root)| root.path.components().count())
            .map(|(index, _)| index)
    }
}

impl RootPlan {
    fn main(path: PathBuf, app: Vec<Line>) -> Self {
        RootPlan {
            path,
            mode: Mode::Main,
            excluded_folders: Vec::new(),
            patterns: Vec::new(),
            app,
            enabled: Vec::new(),
            respect_gitignore: false,
            types: TypeFilter::All,
            inner_roots: Vec::new(),
        }
    }

    fn code(
        path: PathBuf,
        folder: &CodeFolder,
        app: Vec<Line>,
        problems: &mut Vec<Problem>,
    ) -> Self {
        let mut excluded_folders = Vec::new();
        for excluded in &folder.excluded_folders {
            if !excluded.is_absolute() {
                problems.push(Problem::RelativePath {
                    path: excluded.clone(),
                });
                continue;
            }
            let excluded = tidy(excluded);
            if excluded.starts_with(&path) {
                excluded_folders.push(excluded);
            }
        }
        let root = RootPlan {
            path,
            mode: Mode::Code,
            excluded_folders,
            patterns: lines::numbered(&folder.excluded_patterns),
            app,
            enabled: presets::ALL
                .into_iter()
                .filter(|preset| folder.presets.is_on(*preset))
                .collect(),
            respect_gitignore: folder.respect_gitignore,
            types: TypeFilter::new(&folder.types),
            inner_roots: Vec::new(),
        };
        for problem in crate::lines::check_lines(&folder.excluded_patterns) {
            problems.push(Problem::Pattern {
                folder: Some(root.path.clone()),
                problem,
            });
        }
        root
    }

    /// The presets as two matchers (the folder names match as Swift does, in exactly the case written: a preset lists
    /// both `vendor` and `Vendor`; the file patterns of generated code and bundled libraries match in any case), and the
    /// two lists of the person's, the app-wide one and the folder's own, as one each (case follows the disk, as git's
    /// does). Lines that are not valid are left out: `lines::check_lines` names them.
    fn matchers(&self, case_insensitive: bool) -> Matchers {
        let mut exact = GitignoreBuilder::new(composed(&self.path));
        let mut any_case = GitignoreBuilder::new(composed(&self.path));
        let mut reasons = HashMap::new();
        let (mut any_exact, mut any_loose) = (false, false);
        if any_case.case_insensitive(true).is_err() {
            return Matchers::default();
        }
        for preset in &self.enabled {
            let info = presets::info(*preset);
            let (builder, flag) = if info.any_case {
                (&mut any_case, &mut any_loose)
            } else {
                (&mut exact, &mut any_exact)
            };
            for pattern in info.patterns {
                if builder.add_line(None, pattern).is_ok() {
                    *flag = true;
                    reasons.entry((*pattern).to_owned()).or_insert(info.reason);
                }
            }
        }
        let root = composed(&self.path);
        Matchers {
            presets: if any_exact { exact.build().ok() } else { None },
            presets_any_case: if any_loose {
                any_case.build().ok()
            } else {
                None
            },
            reasons,
            app: lines::compile(&self.app, &root, case_insensitive),
            mine: lines::compile(&self.patterns, &root, case_insensitive),
        }
    }
}

/// What decided about a path: a line of a list or a pattern of a preset.
pub(crate) struct Decider {
    pub list: RuleList,
    /// The pattern as the matcher has it (a `!` line includes its `!`).
    pub glob: String,
    /// Leaves out (not a `!` line).
    pub ignore: bool,
    /// The reason a crawl gives.
    pub reason: &'static str,
}

/// The compiled patterns of a code folder.
#[derive(Default)]
struct Matchers {
    /// The presets whose names match in exactly the case written (Swift's folder names).
    presets: Option<Gitignore>,
    /// The presets whose file patterns match in any case.
    presets_any_case: Option<Gitignore>,
    /// Why each preset pattern leaves things out.
    reasons: HashMap<String, &'static str>,
    /// The app-wide list.
    app: Option<Gitignore>,
    /// The code folder's own list.
    mine: Option<Gitignore>,
}

/// A plan being used: the things worked out once per crawl of a chosen folder.
pub(crate) struct RootRun<'p> {
    pub root: &'p RootPlan,
    pub limits: &'p Limits,
    main_types: &'p HashSet<String>,
    library: Option<PathBuf>,
    matchers: Matchers,
    excluded: HashSet<String>,
    case_insensitive: bool,
    pub git: GitCache,
    /// What one read of a folder said: (folder, question) → answer. At most `DOTNET_CACHED` entries.
    probes: Mutex<HashMap<(PathBuf, Probe), bool>>,
    /// Folders and names the stricter rules read that the first, looser ones would have left out (for the person to
    /// see what the rules change): bundle-like names, `bin`, `packages`, versioned file names.
    brought_back: [AtomicU64; 4],
}

const DOTNET_CACHED: usize = 4096;

/// What a folder is asked, with one bounded read of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Probe {
    /// Holds a .NET project or solution file.
    ProjectFile,
    /// Looks like a macOS bundle inside.
    Bundle,
    /// Holds what a .NET build leaves (a `bin`).
    BuildOutput,
    /// Looks like a NuGet `packages` folder.
    NuGet,
}

/// At most this many names of a folder are looked at by a probe.
const PROBE_ENTRIES: usize = 256;
/// A NuGet folder is also told by a `.nupkg` one level down: at most this many of its folders are looked into.
const PROBE_FOLDERS: usize = 4;

/// What to do with a folder below a chosen one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirVerdict {
    Enter,
    Prune(&'static str),
}

/// What a file's name says, before the file is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameVerdict {
    Candidate(FileKind),
    Skip(&'static str),
    /// Not a type this engine reads: not worth a count.
    OtherType,
}

/// What looking at the file says.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FileVerdict {
    Keep(Stat),
    Skip(&'static str),
    /// In the cloud and not downloaded: left out, and remembered, so that a file the index knows is not lost for it.
    InCloud(Stat),
    /// Gone between listing and looking.
    Vanished,
    /// Could not be looked at, and might be there: its place is unavailable, not gone.
    Unavailable,
}

/// What one bounded read of `dir` says to `question`. A folder that can't be read says no.
fn probe_folder(dir: &Path, question: Probe) -> bool {
    let Ok(listing) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut folders = Vec::new();
    for entry in listing.flatten().take(PROBE_ENTRIES) {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        match question {
            Probe::ProjectFile if presets::is_dotnet_project_file(&name) => return true,
            Probe::Bundle => {
                if name == "Info.plist" || name == "Versions" {
                    return true;
                }
                if name == "Contents" && dir.join("Contents/Info.plist").exists() {
                    return true;
                }
            }
            Probe::BuildOutput => {
                if is_folder && presets::is_build_output_folder(&name)
                    || !is_folder && presets::is_build_output_file(&name)
                {
                    return true;
                }
            }
            Probe::NuGet => {
                if name == "repositories.config"
                    || (is_folder && presets::is_nuget_folder_name(&name))
                    || (!is_folder && name.to_lowercase().ends_with(".nupkg"))
                {
                    return true;
                }
                if is_folder {
                    folders.push(entry.path());
                }
            }
            _ => {}
        }
    }
    // A `.nupkg` one level down.
    folders.iter().take(PROBE_FOLDERS).any(|folder| {
        std::fs::read_dir(folder).is_ok_and(|listing| {
            listing.flatten().take(PROBE_ENTRIES).any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.to_lowercase().ends_with(".nupkg"))
            })
        })
    })
}

impl<'p> RootRun<'p> {
    pub fn new(plan: &'p Plan, root: &'p RootPlan) -> Self {
        let case_insensitive = fsinfo::ignores_case(&root.path);
        let matchers = root.matchers(case_insensitive);
        let excluded = root
            .excluded_folders
            .iter()
            .filter_map(|path| path.to_str())
            .map(|path| {
                if case_insensitive {
                    folded(path)
                } else {
                    composed_str(path).into_owned()
                }
            })
            .collect();
        RootRun {
            root,
            limits: &plan.limits,
            main_types: &plan.main_types,
            library: plan.home.as_ref().map(|home| home.join("Library")),
            matchers,
            excluded,
            case_insensitive,
            git: GitCache::new(case_insensitive),
            probes: Mutex::new(HashMap::new()),
            brought_back: Default::default(),
        }
    }

    fn is_code(&self) -> bool {
        self.root.mode == Mode::Code
    }

    /// The line that decides about `path` (a folder when `is_dir`), as the walk sees it: the folder's own list first,
    /// then the app-wide list, then the presets, so a later list has the last word over an earlier one. A `!` line is a
    /// decision too (it brings back what a list before it left out).
    pub(crate) fn deciding(&self, path: &Path, is_dir: bool) -> Option<Decider> {
        let path = composed(path);
        for (list, matcher, reason) in [
            (RuleList::Folder, &self.matchers.mine, "excluded by pattern"),
            (RuleList::AppWide, &self.matchers.app, "your ignore list"),
        ] {
            let Some(matcher) = matcher else { continue };
            match matcher.matched(&path, is_dir) {
                Match::Ignore(glob) => {
                    return Some(Decider {
                        list,
                        glob: glob.original().to_owned(),
                        ignore: true,
                        reason,
                    });
                }
                Match::Whitelist(glob) => {
                    return Some(Decider {
                        list,
                        glob: glob.original().to_owned(),
                        ignore: false,
                        reason,
                    });
                }
                Match::None => {}
            }
        }
        for matcher in [&self.matchers.presets, &self.matchers.presets_any_case]
            .into_iter()
            .flatten()
        {
            if let Match::Ignore(glob) = matcher.matched(&path, is_dir) {
                return Some(Decider {
                    list: RuleList::Preset,
                    glob: glob.original().to_owned(),
                    ignore: true,
                    reason: self
                        .matchers
                        .reasons
                        .get(glob.original())
                        .copied()
                        .unwrap_or("excluded by pattern"),
                });
            }
        }
        if !is_dir
            && self.root.enabled.contains(&Preset::BundledLibraries)
            && let Some(name) = path.file_name().and_then(|name| name.to_str())
        {
            if presets::is_versioned_library_name(name) {
                return Some(Decider {
                    list: RuleList::Preset,
                    glob: "a library's name with its version".to_owned(),
                    ignore: true,
                    reason: presets::info(Preset::BundledLibraries).reason,
                });
            }
            if presets::matches_the_looser_version_rule(name) {
                self.brought_back[3].fetch_add(1, Ordering::Relaxed);
            }
        }
        None
    }

    /// Why a preset or a line of a list leaves `path` out.
    fn matched_by_pattern(&self, path: &Path, is_dir: bool) -> Option<&'static str> {
        self.deciding(path, is_dir)
            .filter(|decider| decider.ignore)
            .map(|decider| decider.reason)
    }

    /// A line of one of the person's lists says this folder is read (a `!` line).
    fn user_whitelists(&self, path: &Path, is_dir: bool) -> bool {
        self.deciding(path, is_dir)
            .is_some_and(|decider| !decider.ignore)
    }

    /// Asks the folder `dir` one question, reading it once and remembering the answer.
    fn probe(&self, dir: &Path, question: Probe) -> bool {
        if let Ok(cache) = self.probes.lock()
            && let Some(known) = cache.get(&(dir.to_path_buf(), question))
        {
            return *known;
        }
        let found = probe_folder(dir, question);
        if let Ok(mut cache) = self.probes.lock() {
            if cache.len() >= DOTNET_CACHED {
                cache.clear();
            }
            cache.insert((dir.to_path_buf(), question), found);
        }
        found
    }

    /// The folder holds a .NET project or solution file.
    fn holds_project_file(&self, dir: &Path) -> bool {
        self.probe(dir, Probe::ProjectFile)
    }

    /// Counts of what the stricter rules read: bundle-like names, `bin`, `packages` and versioned file names.
    pub fn brought_back(&self) -> [(&'static str, u64); 4] {
        let at = |index: usize| self.brought_back[index].load(Ordering::Relaxed);
        [
            ("folders named like a bundle, read", at(0)),
            ("bin folders without build output, read", at(1)),
            ("packages folders that are not NuGet's, read", at(2)),
            (
                "file names with a version that are not a library's, read",
                at(3),
            ),
        ]
    }

    /// Whether `path`, a `bin`, `obj` or `packages` folder beside a project file, is the build's (left out as build
    /// output): `obj` always; `bin` only if it holds build output; `packages` only if it looks like NuGet's.
    fn is_dotnet_build_folder(&self, path: &Path, name: &str) -> bool {
        let (answer, slot) = match name {
            "obj" => return true,
            "bin" => (self.probe(path, Probe::BuildOutput), 1),
            "packages" => (self.probe(path, Probe::NuGet), 2),
            _ => return false,
        };
        if !answer {
            self.brought_back[slot].fetch_add(1, Ordering::Relaxed);
        }
        answer
    }

    /// What was asked of `dir` may have changed (something was made or removed in it): ask again next time. True when
    /// an answer that was held is gone. For the watcher.
    pub fn reprobe(&self, dir: &Path) -> bool {
        let Ok(mut cache) = self.probes.lock() else {
            return false;
        };
        let before = cache.len();
        cache.retain(|(place, _), _| place != dir);
        cache.len() != before
    }

    /// Forgets what was read from disk (a `.gitignore` or a project file changed).
    pub fn forget(&self) {
        self.git.clear();
        if let Ok(mut cache) = self.probes.lock() {
            cache.clear();
        }
    }

    fn is_excluded_folder(&self, path: &Path) -> bool {
        if self.excluded.is_empty() {
            return false;
        }
        let Some(text) = path.to_str() else {
            return false;
        };
        if self.case_insensitive {
            self.excluded.contains(&folded(text))
        } else {
            self.excluded.contains(composed_str(text).as_ref())
        }
    }

    /// Whether the walk goes into the folder `path` (named `name`), which is below the chosen folder. The chosen
    /// folder itself is only looked at with `root_verdict`.
    pub fn dir_verdict(&self, path: &Path, name: &str) -> DirVerdict {
        if name.starts_with('.') {
            return DirVerdict::Prune("hidden folder");
        }
        if let Some(extension) = Path::new(name).extension().and_then(|ext| ext.to_str()) {
            let lower = extension.to_lowercase();
            // In a code folder, `Acme.App` and `X.Bundle` are .NET projects: a folder of those names is a bundle only if
            // it looks like one inside. Swift goes by the extension alone (LaunchServices' package types).
            let by_look = presets::PACKAGE_EXTENSIONS_BY_LOOK.contains(&lower.as_str());
            let is_bundle = if by_look && self.is_code() {
                let looks = self.probe(path, Probe::Bundle);
                if !looks {
                    self.brought_back[0].fetch_add(1, Ordering::Relaxed);
                }
                looks
            } else {
                by_look || presets::PACKAGE_EXTENSIONS_BY_NAME.contains(&lower.as_str())
            };
            if is_bundle {
                return DirVerdict::Prune(if lower == "photoslibrary" || lower == "photolibrary" {
                    "Photos library"
                } else {
                    "app or bundle"
                });
            }
        }
        if let Some(reason) = kinds::skip_reason_by_name(name) {
            // In the code index the developer folders are the dependencies preset's.
            if !self.is_code() || reason != "developer folder" {
                return DirVerdict::Prune(reason);
            }
        }
        if self.library.as_deref() == Some(path) {
            return DirVerdict::Prune("~/Library");
        }
        if self.is_excluded_folder(path) {
            return DirVerdict::Prune("excluded folder");
        }
        if !self.is_code() {
            // Main folders have no presets: only the folders skipped (above) and the app-wide list leave out a folder.
            if let Some(reason) = self.matched_by_pattern(path, true) {
                return DirVerdict::Prune(reason);
            }
        }
        if self.is_code() {
            // `bin`, `obj` and `packages` beside a project file are the build's, whatever a .gitignore says.
            if self.root.enabled.contains(&Preset::BuildOutput)
                && presets::DOTNET_FOLDERS.contains(&name)
                && !self.user_whitelists(path, true)
                && self.is_dotnet_build_folder(path, name)
                && path
                    .parent()
                    .is_some_and(|parent| self.holds_project_file(parent))
            {
                return DirVerdict::Prune(presets::info(Preset::BuildOutput).reason);
            }
            if let Some(reason) = self.matched_by_pattern(path, true) {
                return DirVerdict::Prune(reason);
            }
            let rules = self.git.rules(path);
            // A submodule or a worktree: someone else's code, or a copy of this repo's own.
            if rules.marker == Marker::File {
                return DirVerdict::Prune("submodule or worktree");
            }
            // A repository inside another is read on its own terms.
            if self.root.respect_gitignore
                && rules.marker != Marker::Folder
                && path
                    .parent()
                    .is_some_and(|parent| self.git.ignores(parent, path, true))
            {
                return DirVerdict::Prune("ignored by git");
            }
        }
        if fsinfo::is_cache_folder(path) {
            return DirVerdict::Prune("cache folder");
        }
        DirVerdict::Enter
    }

    /// Whether the chosen folder itself is a cache folder (Swift skips it whole).
    pub fn root_verdict(&self) -> DirVerdict {
        if fsinfo::is_cache_folder(&self.root.path) {
            DirVerdict::Prune("cache folder")
        } else {
            DirVerdict::Enter
        }
    }

    /// What the name of the file at `path` (in `dir`) says, without looking at the file.
    pub fn name_verdict(&self, dir: &Path, path: &Path, name: &str) -> NameVerdict {
        if name.starts_with('.') {
            return NameVerdict::Skip("hidden file");
        }
        // The first 600 bytes of a `.ts` file are never read to tell video from code: a walk opens nothing.
        let class = if self.is_code() {
            kinds::classify_code(name, &[], || false)
        } else {
            self.classify_main(name)
        };
        let kind = match class {
            Classification::Index(kind) => kind,
            Classification::Skip(reason) => return NameVerdict::Skip(reason),
            Classification::Ignore => return NameVerdict::OtherType,
        };
        if !self.is_code() {
            if !self.main_types.contains(&kinds::extension_of(name)) {
                return NameVerdict::Skip("read by the other engine");
            }
            if let Some(reason) = self.matched_by_pattern(path, false) {
                return NameVerdict::Skip(reason);
            }
            return NameVerdict::Candidate(kind);
        }
        if let Some(reason) = self.matched_by_pattern(path, false) {
            return NameVerdict::Skip(reason);
        }
        if self.root.respect_gitignore && self.git.ignores(dir, path, false) {
            return NameVerdict::Skip("ignored by git");
        }
        if !self.root.types.allows(name) {
            return NameVerdict::Skip("type not chosen");
        }
        NameVerdict::Candidate(kind)
    }

    /// What a main folder does with a name: the engine's table (`kinds::classify`), which leaves PDFs out (Swift knows
    /// them by their type, not their extension), and PDFs when `pdf` is among the types chosen.
    fn classify_main(&self, name: &str) -> Classification {
        match kinds::classify(name, &[], false, || false) {
            Classification::Ignore
                if kinds::extension_of(name) == crate::config::PDF_TYPE
                    && self.main_types.contains(crate::config::PDF_TYPE) =>
            {
                Classification::Index(kinds::FileKind::Pdf)
            }
            other => other,
        }
    }

    /// Whether a file named `name` would be read if no filter of the person's left it out: the engine reads its type and
    /// the chosen types allow it.
    pub fn would_read(&self, name: &str) -> bool {
        if name.starts_with('.') {
            return false;
        }
        if self.is_code() {
            matches!(
                kinds::classify_code(name, &[], || false),
                Classification::Index(_)
            ) && self.root.types.allows(name)
        } else {
            matches!(self.classify_main(name), Classification::Index(_))
                && self.main_types.contains(&kinds::extension_of(name))
        }
    }

    /// Looks at the file: it is a regular file, here, not in the cloud, and not too big.
    pub fn file_verdict(&self, path: &Path, name: &str) -> FileVerdict {
        let stat = match lstat(path) {
            Ok(stat) => stat,
            Err(error) if error.kind() == ErrorKind::NotFound => return FileVerdict::Vanished,
            Err(_) => return FileVerdict::Unavailable,
        };
        self.judge_stat(stat, name)
    }

    /// What the file's `lstat` says about it.
    pub(crate) fn judge_stat(&self, stat: Stat, name: &str) -> FileVerdict {
        if stat.entry != Entry::Regular {
            return FileVerdict::Skip("link or special file");
        }
        if stat.dataless {
            return FileVerdict::InCloud(stat);
        }
        let limit = if self.is_code() {
            Some(if kinds::extension_of(name) == "ipynb" {
                self.limits.max_notebook_bytes
            } else {
                self.limits.max_code_bytes
            })
        } else {
            self.limits.max_text_bytes
        };
        if limit.is_some_and(|limit| stat.size > limit) {
            return FileVerdict::Skip(if self.is_code() {
                "too big to be written by hand"
            } else {
                "too big"
            });
        }
        FileVerdict::Keep(stat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_that_cannot_work_is_named_and_the_rest_still_do() {
        let mut folder = CodeFolder::new("/code");
        folder.excluded_patterns = vec!["{a".into(), "*.tmp".into()];
        let config = Config {
            code: vec![folder],
            home: None,
            ..Config::default()
        };
        let plan = Plan::new(&config);
        assert_eq!(plan.problems().len(), 1);
        match &plan.problems()[0] {
            Problem::Pattern { problem, .. } => assert_eq!(problem.text, "{a"),
            other => panic!("{other:?}"),
        }
        let run = RootRun::new(&plan, &plan.roots[0]);
        assert_eq!(
            run.matched_by_pattern(Path::new("/code/a.tmp"), false),
            Some("excluded by pattern")
        );
    }

    #[test]
    fn a_relative_folder_is_a_problem_not_a_surprise() {
        let config = Config {
            main: vec!["notes".into()],
            code: vec![CodeFolder::new("src")],
            home: None,
            ..Config::default()
        };
        let plan = Plan::new(&config);
        assert_eq!(plan.problems().len(), 2);
        assert_eq!(plan.roots().count(), 0);
    }

    #[test]
    fn a_folder_in_both_lists_is_a_code_folder_and_twice_in_one_list_is_once() {
        let config = Config {
            main: vec!["/work/".into(), "/notes".into()],
            code: vec![CodeFolder::new("/work"), CodeFolder::new("/work/./")],
            home: None,
            ..Config::default()
        };
        let plan = Plan::new(&config);
        let roots: Vec<_> = plan
            .roots
            .iter()
            .map(|root| (root.path.clone(), root.mode))
            .collect();
        assert_eq!(
            roots,
            vec![
                (PathBuf::from("/work"), Mode::Code),
                (PathBuf::from("/notes"), Mode::Main)
            ]
        );
    }

    #[test]
    fn the_deepest_folder_owns_a_path_and_code_wins_a_tie() {
        let config = Config {
            main: vec!["/a".into()],
            code: vec![CodeFolder::new("/a/b")],
            home: None,
            ..Config::default()
        };
        let plan = Plan::new(&config);
        let owner = |path: &str| {
            plan.owner(Path::new(path))
                .map(|index| plan.roots[index].path.clone())
        };
        assert_eq!(owner("/a/b/c.rs"), Some(PathBuf::from("/a/b")));
        assert_eq!(owner("/a/x.md"), Some(PathBuf::from("/a")));
        assert_eq!(owner("/other"), None);
        assert_eq!(plan.roots[1].inner_roots, vec![PathBuf::from("/a/b")]);
    }

    #[test]
    fn chosen_types_take_dots_case_and_whole_names() {
        let filter = TypeFilter::new(&CodeTypes::Only(vec![
            ".cs".into(),
            "PY".into(),
            "*.Rs".into(),
            "Dockerfile".into(),
        ]));
        for name in [
            "a.cs",
            "A.CS",
            "b.py",
            "c.rs",
            "Dockerfile",
            "Dockerfile.dev",
        ] {
            assert!(filter.allows(name), "{name}");
        }
        for name in ["a.csx", "b.js", "Makefile"] {
            assert!(!filter.allows(name), "{name}");
        }
    }
}
