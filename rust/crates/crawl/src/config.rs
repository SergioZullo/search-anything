//! What the person chose: folders, and per code folder what to leave out. This is what settings store.

use crate::presets::Presets;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Everything the crawl needs to know.
///
/// A file lies in exactly one chosen folder: the deepest one that holds it. A folder in both lists is a code folder
/// (see the crate docs, "Overlapping folders").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folders of plain text documents.
    pub main: Vec<PathBuf>,
    /// Folders left out of the main folders, as absolute paths: each counts in every main folder that holds it, and is
    /// left out whole. A path that is a chosen folder itself is not left out (the person chose it), and a chosen folder
    /// inside one is still read. Code folders have their own list (`CodeFolder::excluded_folders`).
    pub main_excluded: Vec<PathBuf>,
    /// Which extensions the main folders give to this engine. Default: the plain text ones. The other document types
    /// (Word, Excel, ...) stay with the Swift engine.
    pub main_types: Vec<String>,
    /// Code folders.
    pub code: Vec<CodeFolder>,
    /// Size limits and the like.
    pub limits: Limits,
    /// The app-wide ignore list: `.gitignore` lines, one each (comments, blank lines, `!`, `**`, `/x` and a trailing
    /// `/` as git has them; the last line that matches wins). It applies to every chosen folder, code and main, and to
    /// everything below it; `/x` is relative to each chosen folder.
    ///
    /// The order, later wins: the presets, this list, the code folder's own `excluded_patterns`. So a folder's own list
    /// can bring back with `!` what this one leaves out, and either can bring back what a preset leaves out.
    ///
    /// What the lists leave out is never entered, whatever the `.gitignore` files in a repository say. A `!` line does not
    /// bring back what a repository's own `.gitignore` ignores: `respect_gitignore = false` is the switch for that. As in
    /// git, nothing below a folder that is left out can be brought back (`!keep/x.md` after `docs/`); [`crate::Plan::problems`]
    /// says so for such a line when it can tell.
    pub excluded_patterns: Vec<String>,
    /// The person's home folder, whose `Library` folder is never walked (Swift: `Rules.skipReason`). Taken from `HOME`
    /// when a config is made; `None` leaves the rule off. Not stored in settings.
    #[serde(skip, default = "home_from_env")]
    pub home: Option<PathBuf>,
    /// The language model that writes the purpose level's summaries (a GGUF file the app downloaded and checked). `None`
    /// until it is there: the level then waits. Nothing is read from this folder or file by the crawl.
    pub purpose_model: Option<PathBuf>,
    /// Write a short description of each document with the same model (the "describe documents" level, off by default).
    /// It is a level of the documents' index, not of a folder: it applies to every document the Rust engine reads. It
    /// needs the file `purpose_model` names; without it the level waits.
    pub describe_documents: bool,
}

fn home_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The plain text types of `engine::kinds::DOC_EXTENSIONS`.
pub const PLAIN_TEXT_TYPES: &[&str] = &["txt", "text", "md", "markdown", "typ"];

/// PDFs, which the Rust engine reads when `pdf` is in `main_types` (the shell's `pdfEngine`, "swift" by default). Not in
/// [`DOCUMENT_TYPES`]: those follow `documentsEngine`, and PDFs have a setting of their own.
pub const PDF_TYPE: &str = "pdf";

/// The types the `docs` crate reads, in main folders: Office and OpenDocument files, web pages and rich text. A main
/// folder gives them to the Rust engine only when asked to (`Config::main_types`); until then, and wherever the person
/// chose the Swift engine for documents, they are the Swift engine's. `doc` is not here: it stays with it. `pdf` is [`PDF_TYPE`].
pub const DOCUMENT_TYPES: &[&str] = &[
    "xlsx", "pptx", "ods", "odp", "html", "htm", "docx", "odt", "rtf",
];

impl Default for Config {
    fn default() -> Self {
        Config {
            main: Vec::new(),
            main_excluded: Vec::new(),
            main_types: PLAIN_TEXT_TYPES
                .iter()
                .map(|ext| (*ext).to_owned())
                .collect(),
            code: Vec::new(),
            limits: Limits::default(),
            excluded_patterns: Vec::new(),
            home: home_from_env(),
            purpose_model: None,
            describe_documents: false,
        }
    }
}

/// One code folder and what is left out of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeFolder {
    /// The folder.
    pub path: PathBuf,
    /// Folders left out, as absolute paths. Only the ones inside this folder count.
    pub excluded_folders: Vec<PathBuf>,
    /// Patterns left out, in `.gitignore` form, relative to this folder. `!pattern` brings back what a preset left out.
    pub excluded_patterns: Vec<String>,
    /// Leave out what the repository's `.gitignore` files and `.git/info/exclude` say. The person's global git
    /// settings are never read.
    pub respect_gitignore: bool,
    /// Which file types.
    pub types: CodeTypes,
    /// Which presets are on.
    pub presets: Presets,
    /// What is made of this folder's code beyond the normal index (the enhanced index, ARCHITECTURE.md). Off by
    /// default; a settings file from before this existed has none.
    pub enhance: Enhance,
}

/// The levels of the enhanced index, one switch each, per code folder. They change nothing the crawl reads: only what
/// is built on top of the index afterwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Enhance {
    /// Read each file into its classes and methods (`symbols.sqlite`).
    pub structure: bool,
    /// A sentence on what each method does, from a local model (`summaries.sqlite`). Only where `structure` is on too.
    pub purpose: bool,
}

impl CodeFolder {
    /// A code folder with the defaults.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        CodeFolder {
            path: path.into(),
            ..CodeFolder::default()
        }
    }
}

impl Default for CodeFolder {
    fn default() -> Self {
        CodeFolder {
            path: PathBuf::new(),
            excluded_folders: Vec::new(),
            excluded_patterns: Vec::new(),
            respect_gitignore: true,
            types: CodeTypes::All,
            presets: Presets::default(),
            enhance: Enhance::default(),
        }
    }
}

/// Which files of a code folder are read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeTypes {
    /// Every type the engine reads as code (`engine::kinds::classify_code`).
    All,
    /// Only these, out of those. Each is an extension (`.cs`, `cs` and `CS` are the same) or a file name without an
    /// extension (`Dockerfile`, which also takes `Dockerfile.dev`). A type the engine doesn't read as code can't be
    /// added this way.
    Only(Vec<String>),
}

/// Limits on what is read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// A code file bigger than this was made by a program: left out (Swift: `maxCodeBytes`, 1 MB).
    pub max_code_bytes: u64,
    /// A notebook's file holds its outputs too (Swift: `maxNotebookBytes`, 20 MB).
    pub max_notebook_bytes: u64,
    /// A text file bigger than this is left out. Swift has no limit in the crawl (a file's chunks are capped later),
    /// so the default is none.
    pub max_text_bytes: Option<u64>,
    /// At most this many files are kept; past it the crawl stops and says so (`Completion::TooMany`). 140 bytes a file
    /// or so: a million files is about 140 MB.
    pub max_files: u32,
    /// Threads for walking: 1 or 2.
    pub threads: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_code_bytes: 1 << 20,
            max_notebook_bytes: 20 << 20,
            max_text_bytes: None,
            max_files: 1_000_000,
            threads: MAX_THREADS,
        }
    }
}

/// The most threads the walk uses (AGENTS.md: 2 by default).
pub const MAX_THREADS: usize = 2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_survives_json() {
        let mut config = Config::default();
        config.main.push("/notes".into());
        config.excluded_patterns = vec!["*.tmp".into(), "!keep.tmp".into()];
        let mut folder = CodeFolder::new("/code/app");
        folder.excluded_patterns.push("**/bin/".into());
        folder.types = CodeTypes::Only(vec![".cs".into(), "Dockerfile".into()]);
        folder.presets.generated_code = true;
        config.code.push(folder);
        let text = serde_json::to_string(&config).unwrap();
        let mut back: Config = serde_json::from_str(&text).unwrap();
        back.home = config.home.clone();
        assert_eq!(back, config);
    }

    #[test]
    fn an_empty_object_is_a_config_with_the_defaults() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert!(config.code.is_empty());
        assert!(config.excluded_patterns.is_empty());
        assert_eq!(config.limits.max_code_bytes, 1 << 20);
    }

    #[test]
    fn a_code_folder_needs_only_its_path() {
        let folder: CodeFolder = serde_json::from_str(r#"{"path": "/code"}"#).unwrap();
        assert!(folder.respect_gitignore);
        assert_eq!(folder.types, CodeTypes::All);
        assert_eq!(folder.presets, Presets::default());
    }

    #[test]
    fn a_code_folder_without_enhance_has_every_level_off() {
        let folder: CodeFolder = serde_json::from_str(r#"{"path": "/code"}"#).unwrap();
        assert_eq!(folder.enhance, Enhance::default());
        assert!(!folder.enhance.structure && !folder.enhance.purpose);
    }

    #[test]
    fn enhance_levels_are_read_one_by_one_and_survive_json() {
        let folder: CodeFolder =
            serde_json::from_str(r#"{"path": "/code", "enhance": {"structure": true}}"#).unwrap();
        assert!(folder.enhance.structure && !folder.enhance.purpose);
        let text = serde_json::to_string(&folder).unwrap();
        let back: CodeFolder = serde_json::from_str(&text).unwrap();
        assert_eq!(back, folder);
    }

    #[test]
    fn types_read_as_all_or_a_list() {
        assert_eq!(
            serde_json::from_str::<CodeTypes>(r#""all""#).unwrap(),
            CodeTypes::All
        );
        assert_eq!(
            serde_json::from_str::<CodeTypes>(r#"{"only": ["cs"]}"#).unwrap(),
            CodeTypes::Only(vec!["cs".into()])
        );
    }
}
