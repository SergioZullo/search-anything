//! What a file is: the tables and the decision from `Rules.swift` that need no file system (the crawl is not here).
//!
//! Swift notions: `Set<String>.contains` is canonical equivalence (`swift::set_contains`); `url.pathExtension` and
//! `lastPathComponent` are `NSString`'s (`swift::path`); `.lowercased()` has no context (`swift::lowercased`);
//! `hasPrefix` goes by character (`swift::has_prefix`). What the original asks the disk (is this a transport stream,
//! does the folder hold a `.git`) is a closure or a list of names the caller reads.

use crate::swift::{self, path};

/// What a file is, for indexing and for grouping results (`FileKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// A picture of a screen.
    Screenshot,
    /// A picture.
    Image,
    /// A PDF.
    Pdf,
    /// A document, plain text included.
    Doc,
    /// Sound.
    Audio,
    /// Moving pictures.
    Video,
    /// Source code, a repo's docs and notebooks: only in the code index.
    Code,
}

impl FileKind {
    /// The name the Swift engine stores (`FileKind.rawValue`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Doc => "doc",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Code => "code",
        }
    }
}

/// What the crawl does with a file (`Classification`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    /// Read it, as this kind.
    Index(FileKind),
    /// Leave it out, for a reason worth reporting.
    Skip(&'static str),
    /// Not a type we handle at all.
    Ignore,
}

/// Folders never worth walking into (`Rules.skippedFolderNames`).
pub const SKIPPED_FOLDER_NAMES: &[&str] = &[
    "node_modules",
    "bower_components",
    "venv",
    "site-packages",
    "__pycache__",
    "DerivedData",
    "Pods",
    "Carthage",
];

/// Any of these in a folder makes it a code project (`Rules.projectMarkers`).
pub const PROJECT_MARKERS: &[&str] = &[
    ".git",
    "package.json",
    "Package.swift",
    "pyproject.toml",
    "setup.py",
    "requirements.txt",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Gemfile",
    "composer.json",
    "CMakeLists.txt",
];

/// Folders with these extensions are projects too (`Rules.projectBundleExtensions`).
pub const PROJECT_BUNDLE_EXTENSIONS: &[&str] = &["xcodeproj", "xcworkspace"];

/// Documents (`Rules.docExtensions`): plain text and what is read as text.
pub const DOC_EXTENSIONS: &[&str] = &[
    "txt", "text", "md", "markdown", "typ", "rtf", "docx", "doc", "odt", "html", "htm", "xlsx",
    "pptx", "ods", "odp",
];

/// FairPlay-protected music (`Rules.protectedExtensions`).
pub const PROTECTED_EXTENSIONS: &[&str] = &["m4p"];

/// Source code and data files, off by default in the main index (`Rules.codeExtensions`).
pub const CODE_EXTENSIONS: &[&str] = &[
    "py", "ipynb", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "m", "mm", "swift", "tsx", "cts",
    "js", "jsx", "mjs", "cjs", "go", "rs", "java", "kt", "kts", "scala", "rb", "php", "cs", "fs",
    "sh", "bash", "zsh", "fish", "ps1", "lua", "pl", "r", "jl", "dart", "sql", "vue", "svelte",
    "css", "scss", "sass", "less", "json", "jsonl", "yaml", "yml", "toml", "xml", "plist",
    "gradle", "cmake", "mk", "lock", "log", "csv", "tsv", "ini", "cfg", "conf", "proto", "graphql",
    "tf", "nix", "zig", "hs", "ex", "exs", "erl", "clj", "elm", "ml", "vim", "el", "asm", "metal",
    "glsl", "hlsl", "wgsl", "cu", "pyi", "pyc",
];

/// Source files code search reads (`Rules.sourceExtensions`).
pub const SOURCE_EXTENSIONS: &[&str] = &[
    "py", "pyi", "pyx", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "m", "mm", "swift", "ts",
    "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "go", "rs", "java", "kt", "kts", "scala",
    "groovy", "rb", "php", "cs", "fs", "sh", "bash", "zsh", "fish", "ps1", "lua", "pl", "pm", "r",
    "jl", "dart", "sql", "vue", "svelte", "astro", "html", "htm", "css", "scss", "sass", "less",
    "gradle", "cmake", "mk", "proto", "graphql", "gql", "tf", "hcl", "nix", "zig", "hs", "ex",
    "exs", "erl", "clj", "cljs", "elm", "ml", "mli", "vim", "el", "lisp", "asm", "s", "metal",
    "glsl", "hlsl", "wgsl", "cu", "cuh", "ino", "v", "sv", "tex",
];

/// What goes with code: a repo's docs and its settings (`Rules.codeTextExtensions`).
pub const CODE_TEXT_EXTENSIONS: &[&str] = &[
    "md", "markdown", "rst", "adoc", "org", "typ", "txt", "yaml", "yml", "toml",
];

/// Code known by its name alone (`Rules.codeFileNames`).
pub const CODE_FILE_NAMES: &[&str] = &[
    "Makefile",
    "makefile",
    "GNUmakefile",
    "Dockerfile",
    "Containerfile",
    "Justfile",
    "justfile",
    "Rakefile",
    "Gemfile",
    "Podfile",
    "Brewfile",
    "Procfile",
    "Vagrantfile",
    "Jenkinsfile",
];

/// Folders code search doesn't go into (`Rules.codeSkippedFolderNames`).
pub const CODE_SKIPPED_FOLDER_NAMES: &[&str] = &[
    "vendor",
    "Vendor",
    "vendored",
    "third_party",
    "third-party",
    "thirdparty",
    "3rdparty",
    "external",
    "extern",
    "deps",
    "build",
    "Build",
    "dist",
    "out",
    "target",
    "obj",
    "coverage",
    "htmlcov",
    "generated",
    "__generated__",
    "wandb",
    "mlruns",
    "lightning_logs",
];

/// A file's extension as the rules read it: `pathExtension.lowercased()`.
pub fn extension_of(name: &str) -> String {
    swift::lowercased(path::extension(name))
}

/// Whether `ext` (already lowercased) is a source extension.
pub fn is_source_extension(ext: &str) -> bool {
    swift::set_contains(SOURCE_EXTENSIONS, ext)
}

/// `Rules.classifyCode`: what code search reads in the code folders. `name` is the file's name. `excluded` are the
/// extensions the person left out. `is_transport_stream` is asked only for `.ts` and `.mts`, and says whether the
/// first 600 bytes are an MPEG transport stream (`is_mpeg_transport_stream`).
pub fn classify_code(
    name: &str,
    excluded: &[&str],
    is_transport_stream: impl FnOnce() -> bool,
) -> Classification {
    let ext = extension_of(name);
    if swift::set_contains(excluded, &ext) {
        return Classification::Skip("excluded type");
    }
    if is_secret(name) {
        return Classification::Skip("key or password file");
    }
    let lower = swift::lowercased(name);
    if swift::has_suffix(&lower, ".min.js")
        || swift::has_suffix(&lower, ".min.mjs")
        || swift::has_suffix(&lower, ".min.css")
    {
        return Classification::Skip("minified");
    }
    if ["license", "licence", "copying", "notice"]
        .iter()
        .any(|p| swift::has_prefix(&lower, p))
    {
        return Classification::Skip("license");
    }
    if (ext == "ts" || ext == "mts") && is_transport_stream() {
        return Classification::Ignore; // a video
    }
    if is_source_extension(&ext)
        || swift::set_contains(CODE_TEXT_EXTENSIONS, &ext)
        || ext == "ipynb"
        || swift::set_contains(CODE_FILE_NAMES, name)
        || swift::has_prefix(name, "Dockerfile")
    {
        return Classification::Index(FileKind::Code);
    }
    if swift::set_contains(CODE_EXTENSIONS, &ext) {
        return Classification::Skip("data file"); // json, csv, lockfiles, logs, plists
    }
    Classification::Ignore
}

/// What the main index does with a file by its name, as far as extensions say (`Rules.classify` on macOS with no type
/// known for the file): text and code. Pictures, PDFs, sound and video come out as `Ignore`: the Swift engine keeps
/// them, and macOS knows them by their type. `include_code` is `IndexOptions.includeCode`.
pub fn classify(
    name: &str,
    excluded: &[&str],
    include_code: bool,
    is_transport_stream: impl FnOnce() -> bool,
) -> Classification {
    let ext = extension_of(name);
    if swift::set_contains(excluded, &ext) {
        return Classification::Skip("excluded type");
    }
    if swift::set_contains(PROTECTED_EXTENSIONS, &ext) {
        return Classification::Skip("copy-protected");
    }
    let code = |include: bool| {
        if include {
            Classification::Index(FileKind::Doc)
        } else {
            Classification::Skip("code or data file")
        }
    };
    if ext == "ts" || ext == "mts" || ext == "m2ts" {
        if is_transport_stream() {
            return Classification::Index(FileKind::Video);
        }
        return code(include_code);
    }
    if swift::set_contains(DOC_EXTENSIONS, &ext) {
        return Classification::Index(FileKind::Doc);
    }
    if swift::set_contains(CODE_EXTENSIONS, &ext) {
        return code(include_code);
    }
    // Pictures, sound, video and PDFs are the Swift engine's, and macOS knows them by their type, not their extension.
    Classification::Ignore
}

/// `Rules.isSecret`: keys, certificates, password and credential files, wherever they are.
pub fn is_secret(name: &str) -> bool {
    const SECRET_TYPES: &[&str] = &[
        "pem",
        "key",
        "p12",
        "pfx",
        "keystore",
        "jks",
        "ppk",
        "kdbx",
        "gpg",
        "asc",
        "crt",
        "cer",
        "der",
        "p8",
        "mobileprovision",
    ];
    const SECRET_NAMES: &[&str] = &[
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        ".env",
        "secret",
        "credential",
        ".netrc",
        ".npmrc",
        ".pypirc",
        "htpasswd",
        ".htpasswd",
    ];
    let lower = swift::lowercased(name);
    if swift::set_contains(SECRET_TYPES, path::extension(&lower)) {
        return true;
    }
    SECRET_NAMES.iter().any(|p| swift::has_prefix(&lower, p))
}

/// `Rules.codeSkipReason(forFolder:)` by the folder's name (the original also looks for a `.git` file, a submodule or a
/// worktree: the caller does, with `is_submodule_or_worktree`).
pub fn code_skip_reason_by_name(folder_name: &str) -> Option<&'static str> {
    swift::set_contains(CODE_SKIPPED_FOLDER_NAMES, folder_name).then_some("vendored or built code")
}

/// `Rules.skipReason(forFolder:)`, the part that goes by name: developer folders and `.noindex`.
pub fn skip_reason_by_name(folder_name: &str) -> Option<&'static str> {
    if swift::set_contains(SKIPPED_FOLDER_NAMES, folder_name) {
        return Some("developer folder");
    }
    if swift::has_suffix(folder_name, ".noindex") {
        return Some(".noindex folder");
    }
    None
}

/// `Rules.isMPEGTransportStream`: MPEG-TS packets start with 0x47 every 188 bytes (192 with a 4-byte timecode).
/// `head` is the first 600 bytes of the file at most.
pub fn is_mpeg_transport_stream(head: &[u8]) -> bool {
    if head.len() < 400 {
        return false;
    }
    (head[0] == 0x47 && head[188] == 0x47 && head[376] == 0x47)
        || (head[4] == 0x47 && head[196] == 0x47 && head[388] == 0x47)
}

/// `Rules.isProjectRoot`, given the names in the folder: it holds a project marker or a project bundle.
pub fn is_project_root<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    names.into_iter().any(|name| {
        swift::set_contains(PROJECT_MARKERS, name)
            || swift::set_contains(PROJECT_BUNDLE_EXTENSIONS, path::extension(name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str) -> Classification {
        classify_code(name, &[], || false)
    }

    #[test]
    fn code_folder_types() {
        let code = Classification::Index(FileKind::Code);
        for name in [
            "retry.py",
            "App.swift",
            "README.md",
            "settings.yaml",
            "explore.ipynb",
            "Makefile",
            "Dockerfile.dev",
            "app.ts",
        ] {
            assert_eq!(kind(name), code, "{name}");
        }
        assert_eq!(kind("package.json"), Classification::Skip("data file"));
        assert_eq!(kind("rows.csv"), Classification::Skip("data file"));
        assert_eq!(kind("yarn.lock"), Classification::Skip("data file"));
        assert_eq!(kind("bundle.min.js"), Classification::Skip("minified"));
        assert_eq!(kind("LICENSE.md"), Classification::Skip("license"));
        assert_eq!(
            kind("prod.pem"),
            Classification::Skip("key or password file")
        );
        assert_eq!(
            kind("id_ed25519"),
            Classification::Skip("key or password file")
        );
        assert_eq!(
            kind("credentials.yaml"),
            Classification::Skip("key or password file")
        );
        assert_eq!(kind("photo.jpg"), Classification::Ignore);
    }

    #[test]
    fn a_real_transport_stream_named_ts_is_a_video_not_code() {
        assert_eq!(
            classify_code("clip.ts", &[], || true),
            Classification::Ignore
        );
        assert_eq!(
            classify_code("clip.mts", &[], || true),
            Classification::Ignore
        );
        assert_eq!(
            classify_code("clip.tsx", &[], || true),
            Classification::Index(FileKind::Code)
        );
    }

    #[test]
    fn the_stream_is_only_looked_at_for_ts() {
        let mut asked = false;
        let _ = classify_code("app.py", &[], || {
            asked = true;
            true
        });
        assert!(!asked);
    }

    #[test]
    fn excluded_types_come_first() {
        assert_eq!(
            classify_code("a.py", &["py"], || false),
            Classification::Skip("excluded type")
        );
    }

    #[test]
    fn transport_stream_is_seen_by_its_sync_bytes() {
        let mut bytes = vec![0xFFu8; 188 * 4];
        for packet in 0..4 {
            bytes[packet * 188] = 0x47;
        }
        assert!(is_mpeg_transport_stream(&bytes));
        assert!(!is_mpeg_transport_stream(&bytes[..300]));
        assert!(!is_mpeg_transport_stream(&[0xFF; 600]));
    }

    #[test]
    fn typescript_is_not_video_and_typst_is_a_document() {
        assert_eq!(
            classify("app.ts", &[], false, || false),
            Classification::Skip("code or data file")
        );
        assert_eq!(
            classify("clip.ts", &[], false, || true),
            Classification::Index(FileKind::Video)
        );
        assert_eq!(
            classify("paper.typ", &[], false, || false),
            Classification::Index(FileKind::Doc)
        );
        assert_eq!(
            classify("main.py", &[], true, || false),
            Classification::Index(FileKind::Doc)
        );
        assert_eq!(
            classify("a.m4p", &[], false, || false),
            Classification::Skip("copy-protected")
        );
        assert_eq!(
            classify("a.png", &[], false, || false),
            Classification::Ignore
        );
        assert_eq!(
            classify("a.xyz", &[], false, || false),
            Classification::Ignore
        );
    }

    #[test]
    fn project_roots_are_found_by_their_names() {
        assert!(is_project_root(["src", ".git"]));
        assert!(is_project_root(["App.xcodeproj"]));
        assert!(!is_project_root(["src", "notes.txt"]));
        assert!(!is_project_root([]));
    }

    #[test]
    fn folders_by_name() {
        assert_eq!(
            skip_reason_by_name("node_modules"),
            Some("developer folder")
        );
        assert_eq!(
            skip_reason_by_name("Exports.noindex"),
            Some(".noindex folder")
        );
        assert_eq!(skip_reason_by_name("src"), None);
        assert_eq!(
            code_skip_reason_by_name("vendor"),
            Some("vendored or built code")
        );
        assert_eq!(code_skip_reason_by_name("src"), None);
    }
}
