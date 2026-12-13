//! Two engines, one app. See the sections below: who owns what, whose turn it is to index, and what each is told.

/// The two programs that read files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Engine {
    /// `search-anything-engine`: code and plain text.
    Rust,
    /// `digup`: every other document and media type.
    Swift,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Rust => "rust",
            Engine::Swift => "swift",
        }
    }
}

use crate::settings::{DocumentsEngine, PdfEngine};
use serde_json::Value;

// MARK: Who owns a file

/// What the person chose for the types that have a Rust reader and a Swift one: Office files, web pages and rich text
/// (`documentsEngine`) and PDFs (`pdfEngine`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Owners {
    pub documents: DocumentsEngine,
    pub pdf: PdfEngine,
}

impl Owners {
    pub fn of(settings: &Settings) -> Owners {
        Owners { documents: settings.documents_engine, pdf: settings.pdf_engine }
    }
}

/// The plain text types are the Rust engine's, in main folders, and so are the document types its readers cover
/// (`crawl::DOCUMENT_TYPES`) unless the person gave documents back to the Swift engine, and PDFs unless the person gave them
/// to the Swift engine. Everything else a main folder gives (pictures, sound, video, and PDFs given to Swift) is the Swift
/// engine's, until it is ported. `.doc` is a document type like the others: since 2026-12-13 the Rust engine reads it, and
/// the Swift engine reads it only when `documentsEngine` is `swift`. Code is the Rust engine's, in code folders.
pub fn rust_owns_extension(extension: &str, owners: Owners) -> bool {
    let extension = extension.trim_start_matches('.').to_lowercase();
    crawl::PLAIN_TEXT_TYPES.contains(&extension.as_str())
        || (owners.documents == DocumentsEngine::Rust && crawl::DOCUMENT_TYPES.contains(&extension.as_str()))
        || (owners.pdf == PdfEngine::Rust && extension == crawl::PDF_TYPE)
}

/// The types the Rust engine reads besides plain text, as the person chose.
pub fn rust_types(owners: Owners) -> Vec<&'static str> {
    let documents: &[&str] = if owners.documents == DocumentsEngine::Rust { crawl::DOCUMENT_TYPES } else { &[] };
    let pdf: &[&str] = if owners.pdf == PdfEngine::Rust { &[crawl::PDF_TYPE] } else { &[] };
    documents.iter().chain(pdf).copied().collect()
}

/// What the Swift engine is told to leave to the Rust one: `--exclude-ext` for each.
pub fn left_to_rust(owners: Owners) -> Vec<String> {
    crawl::PLAIN_TEXT_TYPES.iter().copied().chain(rust_types(owners)).map(str::to_string).collect()
}

/// What the Rust engine is told to leave to the Swift one (hits it may still hold from before the person's choice, until
/// it has pruned them): the document types, when the Swift engine reads them, and PDFs when the person gave them to Swift.
pub fn left_to_swift(owners: Owners) -> Vec<String> {
    let documents: &[&str] = if owners.documents == DocumentsEngine::Swift { crawl::DOCUMENT_TYPES } else { &[] };
    let pdf: &[&str] = if owners.pdf == PdfEngine::Swift { &[crawl::PDF_TYPE] } else { &[] };
    documents.iter().chain(pdf).map(|extension| (*extension).to_string()).collect()
}

// MARK: Whose turn it is to index

/// What the shell has to do after something happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    StartSwift,
    /// The Swift process ends (its present stop). Only when its model is loaded: the two models are never loaded together.
    StopSwift,
    /// `backfill off` (false: `backfill on`) to the running Swift helper: it finishes what it has in hand and indexes only
    /// new files, and goes on from where it was, without walking everything again, when it is given the turn back.
    SwiftBackfill(bool),
}

/// The engines never index at the same time. The Rust engine goes first. A Swift helper that has not loaded its model
/// is told `backfill off` when the Rust engine is given work and `backfill on` when the Rust engine says idle; one whose
/// model is loaded (it has indexed something, or is about to) is stopped, and starts anew once Rust is idle.
#[derive(Clone, Copy, Debug, Default)]
pub struct Turns {
    rust_working: bool,
    swift_running: bool,
    swift_wanted: bool,
    swift_loaded: bool,
    swift_backfill_off: bool,
}

impl Turns {
    pub fn swift_running(&self) -> bool {
        self.swift_running
    }

    #[cfg(test)]
    pub fn rust_working(&self) -> bool {
        self.rust_working
    }

    fn stop_swift(&mut self) -> Vec<Turn> {
        self.swift_running = false;
        self.swift_loaded = false;
        self.swift_backfill_off = false;
        vec![Turn::StopSwift]
    }

    fn settle(&mut self) -> Vec<Turn> {
        if self.swift_running {
            if !self.swift_wanted || (self.rust_working && self.swift_loaded) {
                return self.stop_swift();
            }
            if self.rust_working && !self.swift_backfill_off {
                self.swift_backfill_off = true;
                return vec![Turn::SwiftBackfill(false)];
            }
            if !self.rust_working && self.swift_backfill_off {
                self.swift_backfill_off = false;
                return vec![Turn::SwiftBackfill(true)];
            }
        } else if self.swift_wanted && !self.rust_working {
            self.swift_running = true;
            return vec![Turn::StartSwift];
        }
        Vec::new()
    }

    /// Swift has something to index (or no longer has).
    pub fn want_swift(&mut self, wanted: bool) -> Vec<Turn> {
        self.swift_wanted = wanted;
        self.settle()
    }

    /// The Rust engine was started or told to sync or look at changes.
    pub fn rust_commanded(&mut self) -> Vec<Turn> {
        self.rust_working = true;
        self.settle()
    }

    /// An event of the Rust engine (`ended` is the shell's own, when the process is gone).
    pub fn rust_said(&mut self, event: &Value) -> Vec<Turn> {
        let status = event["status"].as_i64();
        let restarting = matches!(status, Some(75 | 76));
        match event["event"].as_str().unwrap_or_default() {
            "idle" | "waiting" | "ended" | "stop" => self.rust_working = false,
            // An exit the supervisor answers with a new process: still the Rust engine's turn.
            "exit" => self.rust_working = restarting,
            "scanning" | "file" | "rest" | "summary" | "held" | "restart" | "restarting" => self.rust_working = true,
            "sync" if event["new"].as_u64().unwrap_or(0) > 0 => self.rust_working = true,
            _ => {}
        }
        self.settle()
    }

    /// An event of the Swift helper. What embeds loads its model: files indexed, or new files about to be (a sync that
    /// found some), even under `backfill off`.
    pub fn swift_said(&mut self, event: &Value) -> Vec<Turn> {
        match event["event"].as_str().unwrap_or_default() {
            "file" | "rest" | "summary" => self.swift_loaded = true,
            "sync" if event["new"].as_u64().unwrap_or(0) > 0 => self.swift_loaded = true,
            _ => {}
        }
        self.settle()
    }

    /// The Swift helper's process ended by itself: it did what it was asked, and isn't wanted again until something for it
    /// changes (a stop made here for the Rust engine's turn keeps it wanted).
    pub fn swift_ended(&mut self) {
        self.swift_running = false;
        self.swift_wanted = false;
        self.swift_loaded = false;
        self.swift_backfill_off = false;
    }
}

// MARK: What each engine is told

use crate::settings::Settings;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Written whole to a temporary file first, then renamed over the old one: a crash never leaves half of it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(".new");
    let temporary = path.with_file_name(name);
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(temporary, path)
}

/// The ignore list's lines, as typed.
pub fn ignore_lines(settings: &Settings) -> Vec<String> {
    settings.ignore.lines().map(str::to_string).collect()
}

/// What the Rust engine reads: the app-wide list (the person's lines, then one `*.ext` per file type left out), the
/// main folders for plain text, and the code folders with the presets and file types chosen for code.
pub fn rust_config(settings: &Settings, main: &[String], code: &[String]) -> crawl::Config {
    let mut patterns = ignore_lines(settings);
    for extension in &settings.skip_types {
        patterns.push(format!("*.{extension}"));
    }
    // Folders skipped inside a main folder go in `main_excluded`, not as `/relative/` lines (those would be read against
    // every chosen folder). The crawl keeps the ones inside a main folder. The Swift engine gets the same list as `--exclude`.
    let mut config = crawl::Config {
        main_types: crawl::PLAIN_TEXT_TYPES.iter().copied().chain(rust_types(Owners::of(settings))).map(str::to_string).collect(),
        main: main.iter().map(PathBuf::from).collect(),
        main_excluded: settings.skipped.iter().map(PathBuf::from).collect(),
        excluded_patterns: patterns,
        describe_documents: settings.describe_documents,
        ..crawl::Config::default()
    };
    for folder in code {
        let mut chosen = crawl::CodeFolder::new(folder);
        chosen.excluded_folders = settings.code_skipped.iter().map(PathBuf::from).filter(|path| path.starts_with(folder)).collect();
        chosen.types = settings.code_types.0.clone();
        chosen.presets = settings.presets;
        chosen.enhance = settings.code_enhance.get(folder).copied().unwrap_or_default();
        config.code.push(chosen);
    }
    config
}

/// The limits the Rust engine is given: the chosen ones, with the hours as the shell has them (one place for the hours).
pub fn rust_limits(settings: &Settings) -> governor::Limits {
    let mut limits = settings.limits;
    limits.index_hours_on = settings.index_hours_on;
    limits.index_hours = governor::Hours { start: settings.index_hours.start, end: settings.index_hours.end };
    limits
}

/// The Rust engine's indexing command: its filters and limits are files beside the settings, not in its index folder.
pub fn rust_index_arguments(config: &Path, limits: &Path, prune: bool) -> Vec<String> {
    let mut args: Vec<String> = ["index-service", "--supervise", "--backfill"].map(String::from).to_vec();
    if prune {
        args.push("--prune".into());
    }
    args.extend(["--config".into(), config.display().to_string(), "--limits".into(), limits.display().to_string()]);
    args
}

/// The most folders given to the Swift engine for the ignore list: it takes them on its command line.
pub const MOST_EXCLUDED_FOLDERS: usize = 500;
/// The look for folders the list leaves out inside main folders stops at this many folders or this long, whichever first.
pub const LOOK_FOLDERS: usize = 20_000;
pub const LOOK_TIME: Duration = Duration::from_secs(5);

/// `*.ext` lines of the list that no later `!` line takes back: file types the Swift engine is told to skip.
pub fn extension_lines(lines: &[String]) -> Vec<String> {
    let mut left: Vec<String> = Vec::new();
    for line in lines {
        let line = line.trim();
        let (back, pattern) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let Some(extension) = pattern.strip_prefix("*.") else { continue };
        if extension.is_empty() || !extension.chars().all(|c| c.is_ascii_alphanumeric() || "+-_".contains(c)) {
            continue;
        }
        let extension = extension.to_lowercase();
        left.retain(|known| *known != extension);
        if !back {
            left.push(extension);
        }
    }
    left
}

fn app_list_plan(lines: &[String], roots: &[PathBuf], types: Vec<String>) -> crawl::Plan {
    crawl::Plan::new(&crawl::Config { main: roots.to_vec(), main_types: types, excluded_patterns: lines.to_vec(), ..crawl::Config::default() })
}

/// Whether the app-wide list is what leaves this path out (not a type, not a name the walk skips).
fn left_out_by_list(plan: &crawl::Plan, path: &Path) -> bool {
    plan.explain(path).is_some_and(|why| {
        why.left_out && matches!(why.because, Some(crawl::Because::Rule(ref rule)) if rule.list == crawl::RuleList::AppWide && !rule.brings_back)
    })
}

/// The folders inside `roots` that the list leaves out, outermost ones only, for the Swift engine's `--exclude`: at most
/// `MOST_EXCLUDED_FOLDERS`, found by looking at no more than `LOOK_FOLDERS` folders in `LOOK_TIME`. Past those the files
/// stay indexed there and only the check before a hit is shown (`hidden_by_list`) hides them.
pub fn left_out_folders(lines: &[String], roots: &[PathBuf]) -> Vec<String> {
    if !lines.iter().any(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#')) {
        return Vec::new();
    }
    let plan = app_list_plan(lines, roots, Vec::new());
    let (started, mut looked) = (Instant::now(), 0usize);
    let mut found: Vec<String> = Vec::new();
    let mut waiting: std::collections::VecDeque<PathBuf> = roots.iter().cloned().collect();
    while let Some(folder) = waiting.pop_front() {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        let mut children: Vec<PathBuf> = entries.filter_map(Result::ok).filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path()).collect();
        children.sort();
        for child in children {
            looked += 1;
            if looked > LOOK_FOLDERS || started.elapsed() > LOOK_TIME {
                waiting.clear();
                break;
            }
            let why = plan.explain(&child);
            if why.as_ref().is_some_and(|why| why.left_out) {
                if left_out_by_list(&plan, &child) {
                    if let Some(text) = child.to_str() {
                        found.push(text.to_string());
                    }
                }
            } else {
                waiting.push_back(child);
            }
        }
    }
    found.truncate(MOST_EXCLUDED_FOLDERS);
    found
}

/// Whether any file in the main folders could be the Swift engine's: a file with an extension that isn't plain text, outside
/// what the list leaves out and the folders no engine walks (hidden ones, `node_modules`…). Over-careful on purpose: a `.json`
/// counts, and the Swift engine will read nothing of it. The look is bounded (`LOOK_FOLDERS`, `LOOK_TIME`); when it can't
/// finish the answer is yes.
pub fn swift_could_have_files(lines: &[String], roots: &[PathBuf], owners: Owners) -> bool {
    let plan = app_list_plan(lines, roots, Vec::new());
    let (started, mut looked) = (Instant::now(), 0usize);
    let mut waiting: std::collections::VecDeque<PathBuf> = roots.iter().cloned().collect();
    while let Some(folder) = waiting.pop_front() {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        for entry in entries.filter_map(Result::ok) {
            looked += 1;
            if looked > LOOK_FOLDERS || started.elapsed() > LOOK_TIME {
                return true;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                if !engine::kinds::SKIPPED_FOLDER_NAMES.contains(&name.as_str()) && !plan.explain(&path).is_some_and(|why| why.left_out) {
                    waiting.push_back(path);
                }
            } else if kind.is_file() {
                let Some(extension) = crate::settings::extension_of(&name) else { continue };
                if !rust_owns_extension(&extension, owners) && !left_out_by_list(&plan, &path) {
                    return true;
                }
            }
        }
    }
    false
}

/// For each path (a hit of the Swift engine): the app-wide list leaves it out, so it isn't shown.
pub fn hidden_by_list(lines: &[String], roots: &[PathBuf], paths: &[String]) -> Vec<bool> {
    if paths.is_empty() || lines.iter().all(|line| line.trim().is_empty() || line.trim_start().starts_with('#')) {
        return vec![false; paths.len()];
    }
    let mut types: Vec<String> = paths.iter().filter_map(|path| crate::settings::extension_of(path)).collect();
    types.sort();
    types.dedup();
    let plan = app_list_plan(lines, roots, types);
    paths.iter().map(|path| left_out_by_list(&plan, Path::new(path))).collect()
}

/// The Swift engine's indexing command: the main folders, the folders and types left out, the plain text types left to
/// the Rust engine, and no code folder (code is the Rust engine's).
pub fn swift_index_arguments(settings: &Settings, main: &[String], prune: bool, listed_folders: &[String]) -> Vec<String> {
    let mut args = vec!["index-service".to_string(), "--backfill".to_string()];
    if prune {
        args.push("--prune".into());
    }
    for folder in settings.skipped.iter().chain(listed_folders) {
        args.extend(["--exclude".to_string(), folder.clone()]);
    }
    let mut types = left_to_rust(Owners::of(settings));
    types.extend(settings.skip_types.iter().cloned());
    types.extend(extension_lines(&ignore_lines(settings)));
    types.sort();
    types.dedup();
    for extension in types {
        args.extend(["--exclude-ext".to_string(), extension]);
    }
    args.extend(main.iter().cloned());
    args
}

/// Whether an engine may be started: there is a folder to index, and the model is in (or a prune is waiting, which needs no
/// model). With no folder at all nothing starts, not even to prune: the Rust engine would only say `prune_skipped` (a lost
/// settings file must not cost the index, DECISIONS) and the Swift one would empty the index.
pub fn may_start(has_folders: bool, prune: bool, model_ready: bool) -> bool {
    has_folders && (prune || model_ready)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const RUST: Owners = Owners { documents: DocumentsEngine::Rust, pdf: PdfEngine::Swift };
    const SWIFT: Owners = Owners { documents: DocumentsEngine::Swift, pdf: PdfEngine::Swift };
    const PDF_RUST: Owners = Owners { documents: DocumentsEngine::Rust, pdf: PdfEngine::Rust };

    #[test]
    fn plain_text_and_the_documents_with_readers_are_the_rust_engines_and_the_rest_are_not() {
        for extension in ["txt", "MD", ".markdown", "text", "typ", "docx", "DOC", ".doc", "XLSX", "pptx", "ods", "odp", "html", "htm", "odt", "rtf"] {
            assert!(rust_owns_extension(extension, RUST), "{extension}");
        }
        for extension in ["pdf", "png", "mp3", "mov", "cs"] {
            assert!(!rust_owns_extension(extension, RUST), "{extension}");
        }
    }

    #[test]
    fn pdfs_are_the_rust_engines_unless_the_person_gives_them_to_swift_and_then_the_swift_engines_alone() {
        assert!(!rust_owns_extension("pdf", RUST) && !rust_owns_extension("PDF", SWIFT));
        assert!(rust_owns_extension("pdf", PDF_RUST) && rust_owns_extension(".PDF", PDF_RUST));
        assert!(rust_owns_extension("doc", PDF_RUST) && rust_owns_extension("doc", RUST), "`.doc` follows `documentsEngine`, not `pdfEngine`");
        assert!(left_to_rust(PDF_RUST).contains(&"pdf".to_string()) && !left_to_rust(RUST).contains(&"pdf".to_string()));
        assert!(left_to_swift(RUST).contains(&"pdf".to_string()) && !left_to_swift(PDF_RUST).contains(&"pdf".to_string()));
        let rust = Settings { pdf_engine: PdfEngine::Rust, ..Settings::default() };
        assert!(rust_config(&rust, &["/docs".to_string()], &[]).main_types.contains(&"pdf".to_string()));
        let swift = Settings { pdf_engine: PdfEngine::Swift, ..Settings::default() };
        assert!(!rust_config(&swift, &["/docs".to_string()], &[]).main_types.contains(&"pdf".to_string()));
        let args = swift_index_arguments(&rust, &["/docs".to_string()], false, &[]);
        assert!(args.windows(2).any(|pair| pair == ["--exclude-ext", "pdf"]), "{args:?}");
        let args = swift_index_arguments(&swift, &["/docs".to_string()], false, &[]);
        assert!(!args.windows(2).any(|pair| pair == ["--exclude-ext", "pdf"]), "{args:?}");
    }

    #[test]
    fn documents_engine_swift_gives_the_document_types_back_and_keeps_plain_text() {
        for extension in ["docx", "doc", "xlsx", "pptx", "ods", "odp", "html", "htm", "odt", "rtf"] {
            assert!(!rust_owns_extension(extension, SWIFT), "{extension}");
        }
        for extension in ["txt", "md", "text", "markdown", "typ"] {
            assert!(rust_owns_extension(extension, SWIFT), "{extension}");
        }
        assert!(!left_to_rust(SWIFT).contains(&"docx".to_string()) && !left_to_rust(SWIFT).contains(&"doc".to_string()));
        assert!(left_to_rust(RUST).contains(&"docx".to_string()) && left_to_rust(RUST).contains(&"doc".to_string()));
        assert!(left_to_swift(SWIFT).contains(&"docx".to_string()) && left_to_swift(SWIFT).contains(&"doc".to_string()));
        assert_eq!(left_to_swift(RUST), vec!["pdf".to_string()], "only PDFs are left to Swift while it owns them");
    }

    /// The Swift engine's document types are the original's `Rules.docExtensions`: read from its source, so that the day
    /// either list changes this says so. Every one has exactly one owner, whichever engine the person chose for documents:
    /// the types Rust owns are left to it (`--exclude-ext`) and the rest stay with Swift, and what Rust owns is all among them.
    #[test]
    fn every_document_type_has_one_owner_and_the_lists_agree() {
        let rules = include_str!("../../../Sources/DigUpKit/Rules.swift");
        let line = rules.lines().skip_while(|line| !line.contains("static let docExtensions")).nth(1).expect("docExtensions has a list");
        let swift_documents: Vec<String> = line.split('"').skip(1).step_by(2).map(str::to_string).collect();
        assert!(swift_documents.len() > 10, "{swift_documents:?}");
        let rust_documents: Vec<String> = engine::kinds::DOC_EXTENSIONS.iter().map(|extension| (*extension).to_string()).collect();
        let mut swift_sorted = swift_documents.clone();
        swift_sorted.sort();
        let mut rust_sorted = rust_documents.clone();
        rust_sorted.sort();
        assert_eq!(swift_sorted, rust_sorted, "the engine's document list differs from the original's");
        for documents in [RUST, SWIFT] {
            let left = left_to_rust(documents);
            for extension in &swift_documents {
                let rust = rust_owns_extension(extension, documents);
                let excluded_from_swift = left.contains(extension);
                assert_eq!(rust, excluded_from_swift, "{extension} is owned twice or by nobody ({documents:?})");
            }
            for extension in &left {
                assert!(swift_documents.contains(extension), "{extension} is owned by Rust but is no document type");
            }
        }
        // `doc` follows `documentsEngine` like the other document types: the Rust engine's with `rust`, Swift's with `swift`.
        assert!(rust_owns_extension("doc", RUST) && !rust_owns_extension("doc", SWIFT));
    }

    fn event(name: &str) -> Value {
        json!({"event": name})
    }

    #[test]
    fn swift_waits_for_the_rust_engine_to_say_idle() {
        let mut turns = Turns::default();
        assert!(turns.rust_commanded().is_empty());
        assert!(turns.want_swift(true).is_empty(), "the Rust engine has the turn");
        assert_eq!(turns.rust_said(&event("scanning")), []);
        assert_eq!(turns.rust_said(&event("idle")), [Turn::StartSwift]);
    }

    #[test]
    fn swift_that_has_not_loaded_its_model_is_paused_not_stopped_and_goes_on_without_a_new_walk() {
        let mut turns = Turns::default();
        assert_eq!(turns.want_swift(true), [Turn::StartSwift]);
        assert_eq!(turns.swift_said(&event("scanning")), []);
        assert_eq!(turns.rust_commanded(), [Turn::SwiftBackfill(false)]);
        assert_eq!(turns.rust_said(&event("scanning")), []);
        assert!(turns.swift_running());
        assert_eq!(turns.rust_said(&event("idle")), [Turn::SwiftBackfill(true)]);
        assert!(turns.swift_running());
    }

    #[test]
    fn swift_with_its_model_loaded_is_stopped_for_the_rust_engine_and_started_again_after() {
        let mut turns = Turns::default();
        assert_eq!(turns.want_swift(true), [Turn::StartSwift]);
        assert_eq!(turns.swift_said(&event("file")), []);
        assert_eq!(turns.rust_commanded(), [Turn::StopSwift]);
        assert_eq!(turns.rust_said(&event("ended")), [Turn::StartSwift]);
    }

    #[test]
    fn swift_that_finds_new_files_while_paused_is_stopped_before_it_loads_its_model() {
        let mut turns = Turns::default();
        turns.want_swift(true);
        assert_eq!(turns.rust_commanded(), [Turn::SwiftBackfill(false)]);
        assert_eq!(turns.swift_said(&json!({"event": "sync", "new": 0})), []);
        assert_eq!(turns.swift_said(&json!({"event": "sync", "new": 4})), [Turn::StopSwift]);
    }

    #[test]
    fn an_exit_the_supervisor_answers_keeps_the_turn_and_a_final_one_gives_it_up() {
        let mut turns = Turns::default();
        turns.want_swift(true);
        turns.rust_commanded();
        assert_eq!(turns.rust_said(&json!({"event": "exit", "status": 75})), []);
        assert_eq!(turns.rust_said(&json!({"event": "exit", "status": 76})), []);
        assert!(turns.rust_working());
        assert_eq!(turns.rust_said(&json!({"event": "exit", "status": 0})), [Turn::SwiftBackfill(true)]);
    }

    #[test]
    fn a_sync_with_nothing_new_leaves_the_turn_alone_and_one_with_new_files_takes_it() {
        let mut turns = Turns::default();
        turns.want_swift(true);
        assert_eq!(turns.rust_said(&json!({"event": "sync", "new": 0})), []);
        assert_eq!(turns.rust_said(&json!({"event": "sync", "new": 3})), [Turn::SwiftBackfill(false)]);
    }

    #[test]
    fn swift_that_ended_by_itself_is_not_started_again_by_the_rust_engines_next_idle() {
        let mut turns = Turns::default();
        assert_eq!(turns.want_swift(true), [Turn::StartSwift]);
        turns.swift_ended();
        turns.rust_commanded();
        assert_eq!(turns.rust_said(&event("idle")), []);
    }

    #[test]
    fn never_both_at_once_whatever_happens() {
        let events = ["scanning", "idle", "file", "ended", "held", "waiting", "restarting", "stop", "sync", "exit"];
        // Every sequence of up to five steps of each kind: command, want, no want, and each event.
        let steps = events.len() + 3 + 3;
        let mut sequence = vec![0usize; 5];
        loop {
            let mut turns = Turns::default();
            for &step in &sequence {
                let actions = match step {
                    0 => turns.rust_commanded(),
                    1 => turns.want_swift(true),
                    2 => turns.want_swift(false),
                    3 => turns.swift_said(&json!({"event": "file"})),
                    4 => turns.swift_said(&json!({"event": "sync", "new": 2})),
                    5 => turns.swift_said(&json!({"event": "idle"})),
                    n => turns.rust_said(&json!({"event": events[n - 6], "new": 2, "status": 0})),
                };
                // Never both loaded or both walking: a Swift helper that runs on the Rust engine's turn has no model
                // loaded and has been told `backfill off`.
                assert!(
                    !(turns.swift_running() && turns.rust_working() && (turns.swift_loaded || !turns.swift_backfill_off)),
                    "{sequence:?} {actions:?}"
                );
            }
            let mut at = 0;
            while at < sequence.len() {
                sequence[at] += 1;
                if sequence[at] < steps {
                    break;
                }
                sequence[at] = 0;
                at += 1;
            }
            if at == sequence.len() {
                break;
            }
        }
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("search-anything-engines-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_swift_engine_gets_the_main_folders_and_the_plain_text_types_to_leave_and_never_a_code_folder() {
        let settings = Settings { ignore: "*.psd\n!*.log\n*.log".into(), skip_types: vec!["heic".into()], code_folders: vec!["/code".into()], ..Settings::default() };
        let args = swift_index_arguments(&settings, &["/docs".to_string()], false, &["/docs/drafts".to_string()]);
        assert_eq!(&args[..2], ["index-service", "--backfill"]);
        assert!(!args.contains(&"--code-root".to_string()));
        assert!(args.windows(2).any(|pair| pair == ["--exclude", "/docs/drafts"]));
        for extension in ["txt", "md", "text", "markdown", "typ", "heic", "psd", "log", "docx", "xlsx", "pptx", "html", "rtf"] {
            assert!(args.windows(2).any(|pair| pair[0] == "--exclude-ext" && pair[1] == extension), "{extension} in {args:?}");
        }
        assert_eq!(args.last().map(String::as_str), Some("/docs"));
    }

    #[test]
    fn documents_engine_swift_routes_the_types_back_to_both_engines_plans() {
        let settings = Settings { documents_engine: SWIFT.documents, ..Settings::default() };
        let args = swift_index_arguments(&settings, &["/docs".to_string()], false, &[]);
        assert!(args.windows(2).any(|pair| pair == ["--exclude-ext", "txt"]), "plain text stays with Rust: {args:?}");
        for extension in ["docx", "doc", "xlsx", "pptx", "ods", "odp", "html", "htm", "odt", "rtf"] {
            assert!(!args.windows(2).any(|pair| pair[0] == "--exclude-ext" && pair[1] == extension), "{extension} must not be left out for Swift: {args:?}");
        }
        let config = rust_config(&settings, &["/docs".to_string()], &[]);
        assert!(config.main_types.contains(&"md".to_string()));
        assert!(!config.main_types.contains(&"docx".to_string()), "{:?}", config.main_types);
        let rust = rust_config(&Settings::default(), &["/docs".to_string()], &[]);
        for extension in crawl::DOCUMENT_TYPES {
            assert!(rust.main_types.contains(&(*extension).to_string()), "{extension}");
        }
        assert!(rust.main_types.contains(&"doc".to_string()) && rust.main_types.contains(&"pdf".to_string()));
        let args = swift_index_arguments(&Settings::default(), &["/docs".to_string()], false, &[]);
        assert!(args.windows(2).any(|pair| pair == ["--exclude-ext", "doc"]), "the Swift engine leaves `.doc` to Rust by default: {args:?}");
    }

    #[test]
    fn the_setting_is_read_from_the_settings_file_and_defaults_to_rust() {
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap().documents_engine, RUST.documents);
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap().pdf_engine, PdfEngine::Rust, "the Rust engine reads PDFs unless the person chose Swift (DECISIONS, 2026-12-13)");
        assert_eq!(PdfEngine::default(), PdfEngine::Rust);
        assert_eq!(Settings::default().pdf_engine, PdfEngine::Rust);
        assert_eq!(serde_json::from_str::<Settings>(r#"{"documentsEngine":"swift"}"#).unwrap().documents_engine, SWIFT.documents);
        assert_eq!(serde_json::from_str::<Settings>(r#"{"pdfEngine":"rust"}"#).unwrap().pdf_engine, PdfEngine::Rust);
    }

    #[test]
    fn an_explicit_swift_in_the_settings_file_stays_swift_and_is_written_back_as_swift() {
        let settings = serde_json::from_str::<Settings>(r#"{"pdfEngine":"swift"}"#).unwrap();
        assert_eq!(settings.pdf_engine, PdfEngine::Swift);
        assert_eq!(serde_json::to_value(&settings).unwrap()["pdfEngine"], "swift");
        assert!(!rust_owns_extension("pdf", Owners::of(&settings)));
        assert!(!rust_config(&settings, &["/docs".to_string()], &[]).main_types.contains(&"pdf".to_string()));
        let args = swift_index_arguments(&settings, &["/docs".to_string()], false, &[]);
        assert!(!args.windows(2).any(|pair| pair == ["--exclude-ext", "pdf"]), "{args:?}");
        assert!(left_to_swift(Owners::of(&settings)).contains(&"pdf".to_string()));
    }

    #[test]
    fn a_settings_file_from_before_the_default_changed_hides_swifts_pdf_rows_and_deletes_nothing() {
        // An old file has no `pdfEngine` key: it now means Rust.
        let settings = serde_json::from_str::<Settings>(r#"{"documentsEngine":"rust"}"#).unwrap();
        let owners = Owners::of(&settings);
        // The Swift engine's rows are hidden by its search being told `pdf` is the Rust engine's, not removed: it is given
        // `--exclude-ext pdf` (which only skips such files; its prune is by path, `IndexStore.prune`), so the rows stay.
        assert!(left_to_rust(owners).contains(&"pdf".to_string()));
        let args = swift_index_arguments(&settings, &["/docs".to_string()], false, &[]);
        assert!(args.windows(2).any(|pair| pair == ["--exclude-ext", "pdf"]), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--prune"), "an upgrade does not ask the Swift engine to prune");
        // The Rust engine reads them as new files, and it does not hide them from itself.
        assert!(rust_config(&settings, &["/docs".to_string()], &[]).main_types.contains(&"pdf".to_string()));
        assert!(!left_to_swift(owners).contains(&"pdf".to_string()));
        // Switching back to Swift shows the old rows again at once: the lists swap, nothing was written to either index.
        let back = Settings { pdf_engine: PdfEngine::Swift, ..settings };
        assert!(!left_to_rust(Owners::of(&back)).contains(&"pdf".to_string()));
        assert!(left_to_swift(Owners::of(&back)).contains(&"pdf".to_string()));
    }

    #[test]
    fn a_line_taken_back_later_does_not_leave_a_type_out() {
        assert_eq!(extension_lines(&lines("*.psd\n*.log\n!*.log\n# *.zip\nbuild/")), ["psd"]);
    }

    #[test]
    fn the_rust_engine_gets_the_list_the_folders_skipped_and_the_presets_and_types_for_code() {
        let mut settings = Settings { ignore: "*.tmp\nnode_modules/".into(), skip_types: vec!["bak".into()], ..Settings::default() };
        settings.skipped = vec!["/docs/old".into(), "/elsewhere/x".into()];
        settings.code_skipped = vec!["/code/gen".into(), "/other/y".into()];
        settings.presets.generated_code = false;
        settings.code_types = crate::settings::CodeTypes(crawl::CodeTypes::Only(vec!["cs".into()]));
        let config = rust_config(&settings, &["/docs".to_string()], &["/code".to_string()]);
        assert_eq!(config.excluded_patterns, ["*.tmp", "node_modules/", "*.bak"], "no /old/ line: it would reach every chosen folder");
        assert_eq!(config.main, [PathBuf::from("/docs")]);
        assert_eq!(config.main_excluded, [PathBuf::from("/docs/old"), PathBuf::from("/elsewhere/x")], "the crawl keeps the ones inside a main folder");
        let plan = crawl::Plan::new(&config);
        assert_eq!(plan.explain(Path::new("/docs/old/a.md")).map(|why| why.left_out), Some(true));
        assert_eq!(config.code[0].excluded_folders, [PathBuf::from("/code/gen")]);
        assert!(!config.code[0].presets.generated_code);
        assert_eq!(config.code[0].types, crawl::CodeTypes::Only(vec!["cs".into()]));
    }

    #[test]
    fn a_code_folder_is_understood_only_when_its_own_switch_is_on() {
        let mut settings = Settings::default();
        settings.code_enhance.insert("/code/a".into(), crawl::Enhance { structure: true, purpose: false });
        settings.code_enhance.insert("/code/gone".into(), crawl::Enhance { structure: true, purpose: false });
        let config = rust_config(&settings, &[], &["/code/a".to_string(), "/code/b".to_string()]);
        assert_eq!(config.code[0].enhance, crawl::Enhance { structure: true, purpose: false });
        assert_eq!(config.code[1].enhance, crawl::Enhance::default(), "off unless asked for");
        assert_eq!(config.code.len(), 2, "a switch for a folder that is no longer chosen adds nothing");
    }

    #[test]
    fn documents_are_described_only_when_the_setting_is_on() {
        assert!(!rust_config(&Settings::default(), &["/docs".to_string()], &[]).describe_documents, "off by default");
        let on = Settings { describe_documents: true, ..Settings::default() };
        assert!(rust_config(&on, &["/docs".to_string()], &[]).describe_documents);
        assert!(!serde_json::from_str::<Settings>("{}").unwrap().describe_documents, "a settings file from before has it off");
        assert!(serde_json::from_str::<Settings>(r#"{"describeDocuments":true}"#).unwrap().describe_documents);
    }

    #[test]
    fn the_hours_in_the_limits_are_the_shells_own() {
        let mut settings = Settings::default();
        settings.limits.index_hours_on = false;
        settings.index_hours_on = true;
        settings.index_hours = crate::hours::Hours { start: 120, end: 300 };
        let limits = rust_limits(&settings);
        assert!(limits.index_hours_on);
        assert_eq!(limits.index_hours, governor::Hours { start: 120, end: 300 });
    }

    #[test]
    fn the_rust_command_names_the_files_and_never_the_index() {
        let args = rust_index_arguments(Path::new("/s/engine-config.json"), Path::new("/s/engine-limits.json"), true);
        assert_eq!(args, ["index-service", "--supervise", "--backfill", "--prune", "--config", "/s/engine-config.json", "--limits", "/s/engine-limits.json"]);
    }

    #[test]
    fn folders_the_list_leaves_out_are_found_outermost_only_and_hits_in_them_are_hidden() {
        let root = folder("list");
        for path in ["drafts/deep/er", "keep", "keep/drafts_not"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        let list = lines("drafts/\n*.psd");
        assert_eq!(left_out_folders(&list, std::slice::from_ref(&root)), [root.join("drafts").display().to_string()]);
        let hit = |path: &str| root.join(path).display().to_string();
        let paths = [hit("drafts/deep/a.pdf"), hit("keep/b.pdf"), hit("keep/c.psd"), "/somewhere/else/d.pdf".to_string()];
        assert_eq!(hidden_by_list(&list, std::slice::from_ref(&root), &paths), [true, false, true, false]);
        assert_eq!(hidden_by_list(&[], std::slice::from_ref(&root), &paths), [false; 4]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn swift_has_something_to_read_only_where_a_file_is_not_plain_text_and_not_left_out() {
        let root = folder("work");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir_all(root.join("scans")).unwrap();
        std::fs::write(root.join("notes/a.md"), "x").unwrap();
        std::fs::write(root.join("notes/b.txt"), "x").unwrap();
        assert!(!swift_could_have_files(&[], std::slice::from_ref(&root), RUST), "only plain text");
        std::fs::write(root.join("scans/c.pdf"), "x").unwrap();
        assert!(swift_could_have_files(&[], std::slice::from_ref(&root), RUST));
        std::fs::write(root.join("scans/d.docx"), "x").unwrap();
        assert!(!swift_could_have_files(&lines("scans/"), std::slice::from_ref(&root), RUST));
        assert!(!swift_could_have_files(&lines("scans/"), std::slice::from_ref(&root), SWIFT));
        assert!(!swift_could_have_files(&lines("scans/"), std::slice::from_ref(&root), RUST), "the list leaves the folder out");
        assert!(!swift_could_have_files(&lines("*.pdf"), std::slice::from_ref(&root), RUST), "and a type");
        assert!(!swift_could_have_files(&[], &[], RUST), "no folder, nothing");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_atomic_write_leaves_no_temporary_file() {
        let root = folder("atomic");
        let file = root.join("engine-config.json");
        write_atomic(&file, b"one").unwrap();
        write_atomic(&file, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn no_folder_means_no_engine_starts_not_even_to_prune() {
        assert!(!may_start(false, true, true), "a prune with no folder");
        assert!(!may_start(false, false, true), "a model and no folder");
        assert!(!may_start(false, true, false));
    }

    #[test]
    fn a_folder_starts_an_engine_once_the_model_is_in_or_to_prune() {
        assert!(may_start(true, false, true));
        assert!(may_start(true, true, false), "removing a folder needs no model");
        assert!(!may_start(true, false, false), "folders but no model yet");
    }
}
