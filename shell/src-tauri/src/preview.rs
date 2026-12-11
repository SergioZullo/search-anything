//! The preview of a text file: the file itself, read here, colored here, and sent to the page as lines of spans. The
//! page gets token CLASSES (a small fixed set, `Class`), not colors: light and dark are the page's to decide.
//!
//! What goes to the page, for `preview_text`:
//!
//! ```text
//! { language: "C#", first: 1, total_lines: 212, truncated: false, highlighted: true, encoding: "utf-8",
//!   lines: [ "plain line", [[1, "public"], [0, " "], [5, "Order"]], … ],
//!   can_format: "json" | "css" (absent otherwise), formatted: false,
//!   markdown: [ {t: "h", n: 1, c: ["Title"]}, {t: "p", c: ["text ", {t: "strong", c: ["bold"]}]}, … ] }
//! ```
//!
//! A line is a string when it has no color at all, else a list of `[class, text]` pairs that add up to the line. `first`
//! is the number of the first line sent (past 1 when the file is longer than `MAX_LINES_SENT` and the window is centered
//! on the match). `truncated`: the file goes on past what was read. The page falls back to the stretch the index stored
//! when this fails, so every failure here is an `Err` with a reason, never a half answer.
//!
//! Safety: only a regular file inside one of the person's folders, after symlinks and ".." are resolved, and not one
//! whose content still lives in the cloud (reading it would download it). The page's path is never followed anywhere
//! else: a Markdown link is shown, and only a click on an http(s) or mailto one goes to the opener.

use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// How much of a file is read. A preview must open at once, and the page holds several times the text in nodes: 512 KB is
/// about 12,000 lines of code, more than anyone reads in a side pane. A longer file shows its start (or, when the match is
/// further in, the stretch the index stored).
pub const MAX_READ_BYTES: usize = 512 * 1024;
/// How many lines are sent. Past this the window is centered on the match: the page makes a node per line.
pub const MAX_LINES_SENT: usize = 5_000;
/// A line longer than this is cut and says so: a minified file is one line of hundreds of KB, which no pane can show
/// and which would take the highlighter's regexes quadratic time.
pub const MAX_LINE_CHARS: usize = 2_000;
/// Highlighting gives up after this long and sends the rest plain: the preview must not wait on a pathological file.
pub const HIGHLIGHT_BUDGET: Duration = Duration::from_millis(150);
/// The second, larger budget, for the page's one follow-up request when the first reply wasn't finished. Measured
/// 2026-12-11: the pure-Rust regex engine colors about 120 µs a line, so 2 s is about 16,000 lines, more than the 12,000 or
/// so that fit in `MAX_READ_BYTES`. The app is idle while the person reads, and the work stops at once when they choose
/// another result (preview_worker.rs kills the coloring).
pub const FULL_BUDGET: Duration = Duration::from_secs(2);
/// How often the coloring asks whether it was cancelled: every this many lines (about 6 ms of work).
const CANCEL_CHECK_LINES: usize = 50;
/// A NUL in this many first bytes means the file is not text (the same test git uses, with a smaller window).
const NOT_TEXT_PROBE: usize = 8_000;
/// How many nodes the Markdown tree has at most: past it the page shows the source only.
const MAX_MARKDOWN_NODES: usize = 30_000;
/// How deep the Markdown tree nests: a deeper container's children go into its parent (the page recurses, and the
/// stack is small).
const MAX_MARKDOWN_DEPTH: usize = 24;

/// The token classes. The numbers are what is sent: `CLASS_NAMES` in the page's preview-core.js is in the same order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Class {
    Plain = 0,
    Keyword = 1,
    String = 2,
    Comment = 3,
    Number = 4,
    Type = 5,
    Function = 6,
    Constant = 7,
    /// Operators and punctuation.
    Operator = 8,
    Tag = 9,
    Attribute = 10,
    Variable = 11,
    /// Not code: the mark that says a line was cut.
    Cut = 12,
}

/// What can go wrong; the page shows the stored stretch for every one of them.
#[derive(Debug, PartialEq, Eq)]
pub enum PreviewError {
    /// Not an absolute path.
    NotAbsolute,
    /// Not there (or not readable).
    Unreadable(String),
    /// Outside the folders the person chose (after symlinks and ".." are resolved).
    Outside,
    /// A folder, a socket, a device…
    NotRegular,
    /// Its content is in the cloud: reading it would download it.
    Dataless,
    /// A NUL in the first bytes.
    NotText,
    /// A file search never reads: in a hidden or developer folder, in a folder the person left out, or a key or password file.
    KeptOut,
    /// The page chose another result while this was being colored.
    Cancelled,
}

impl std::fmt::Display for PreviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PreviewError::NotAbsolute => write!(formatter, "not an absolute path"),
            PreviewError::Unreadable(why) => write!(formatter, "can't read it: {why}"),
            PreviewError::Outside => write!(formatter, "not in a folder Search Anything searches"),
            PreviewError::NotRegular => write!(formatter, "not a regular file"),
            PreviewError::Dataless => write!(formatter, "its content is in the cloud and isn't downloaded"),
            PreviewError::NotText => write!(formatter, "not text"),
            PreviewError::KeptOut => write!(formatter, "search keeps this file out"),
            PreviewError::Cancelled => write!(formatter, "cancelled"),
        }
    }
}

/// One line: a string when it has no color, else `[class, text]` pairs.
#[derive(Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Line {
    Plain(String),
    Tokens(Vec<(u8, String)>),
}

impl Line {
    /// The line's text, whatever its colors.
    #[cfg(test)]
    fn text(&self) -> String {
        match self {
            Line::Plain(text) => text.clone(),
            Line::Tokens(tokens) => tokens.iter().map(|(_, text)| text.as_str()).collect(),
        }
    }
}

/// A Markdown node: text, or an element from the page's short list of allowed ones.
#[derive(Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Node {
    Text(String),
    /// A colored piece of a code block: `[class, text]`.
    Token((u8, String)),
    Element(Element),
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Element {
    /// p, h, blockquote, ul, ol, li, pre, code, em, strong, del, a, img, hr, br, table, thead, tbody, tr, th, td, html.
    pub t: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub c: Vec<Node>,
    /// A heading's level, or an ordered list's first number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u64>,
    /// A link's address, only when it is one the opener may be given (http, https, mailto).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    /// A link's or image's title, or where a link that isn't followed pointed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A code block's language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// A task list item's box.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// Raw HTML that stood in a block of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub block: bool,
}

impl Element {
    fn new(t: &'static str) -> Element {
        Element { t, c: Vec::new(), n: None, href: None, title: None, lang: None, checked: None, block: false }
    }
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub language: String,
    pub lines: Vec<Line>,
    /// The number of the first line sent (from 1).
    pub first: usize,
    /// How many lines the text read has.
    pub total_lines: usize,
    /// The file goes on past what was read.
    pub truncated: bool,
    /// The page's number for this preview, given by the shell (preview_worker.rs): it asks for the colors of the rest with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<u64>,
    /// The highlighter finished (false: it gave up on time, or this language has none: the rest is plain).
    pub highlighted: bool,
    pub encoding: String,
    /// "json" or "css" when the text can be shown formatted (the file is never changed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_format: Option<&'static str>,
    pub formatted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<Vec<Node>>,
}

/// What the page asks beyond the path.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The line (from 1) the window is centered on when the file has more lines than are sent.
    pub around: Option<usize>,
    /// Show JSON or minified CSS formatted.
    pub format: bool,
}

// MARK: The path

/// Folders search never walks into, by name (the engine's `Rules.skippedFolderNames`; watcher.rs has the same list).
const DEVELOPER_FOLDERS: [&str; 8] =
    ["node_modules", "bower_components", "venv", "site-packages", "__pycache__", "DerivedData", "Pods", "Carthage"];

/// Keys, certificates, password and credential files, wherever they are: the engine's `Rules.isSecret`
/// (rust/crates/engine/src/kinds.rs), copied because the shell doesn't link the engine.
pub fn is_secret(name: &str) -> bool {
    const TYPES: &[&str] = &["pem", "key", "p12", "pfx", "keystore", "jks", "ppk", "kdbx", "gpg", "asc", "crt", "cer", "der", "p8",
                             "mobileprovision"];
    const NAMES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", ".env", "secret", "credential", ".netrc", ".npmrc",
                             ".pypirc", "htpasswd", ".htpasswd"];
    let lower = name.to_lowercase();
    let extension = Path::new(&lower).extension().map(|extension| extension.to_string_lossy().into_owned()).unwrap_or_default();
    TYPES.contains(&extension.as_str()) || NAMES.iter().any(|prefix| lower.starts_with(prefix))
}

/// Whether search would never read `real` (a resolved path): below the chosen folder that holds it, a folder that starts
/// with a dot, a developer folder or a ".noindex" one, or one of the folders the person left out (`skipped`, resolved too);
/// or a file `is_secret`. A chosen folder may itself be in a hidden place: only what is below it counts.
pub fn kept_out(real: &Path, roots: &[PathBuf], skipped: &[PathBuf]) -> bool {
    if real.file_name().is_some_and(|name| is_secret(&name.to_string_lossy())) {
        return true;
    }
    if skipped.iter().any(|folder| real.starts_with(folder)) {
        return true;
    }
    // The most specific chosen folder that holds it.
    let Some(root) = roots.iter().filter(|root| real.starts_with(root)).max_by_key(|root| root.components().count()) else { return false };
    let Ok(below) = real.strip_prefix(root) else { return false };
    let folders = below.components().count().saturating_sub(1);
    below.components().take(folders).any(|part| {
        let name = part.as_os_str().to_string_lossy();
        name.starts_with('.') || DEVELOPER_FOLDERS.contains(&name.as_ref()) || name.ends_with(".noindex")
    })
}

/// `path` as the file to read: absolute, inside one of `roots` once symlinks and ".." are resolved, a regular file, and
/// not in the cloud. Resolving is what makes the check mean something: it is done on the real path, which is the one that
/// is then opened.
pub fn resolve_inside(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, PreviewError> {
    if !path.is_absolute() {
        return Err(PreviewError::NotAbsolute);
    }
    let real = path.canonicalize().map_err(|error| PreviewError::Unreadable(error.to_string()))?;
    let inside = roots.iter().filter_map(|root| root.canonicalize().ok()).any(|root| real.starts_with(&root));
    if !inside {
        return Err(PreviewError::Outside);
    }
    let metadata = std::fs::metadata(&real).map_err(|error| PreviewError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(PreviewError::NotRegular);
    }
    if is_dataless(&metadata) {
        return Err(PreviewError::Dataless);
    }
    Ok(real)
}

/// macOS marks a file whose content is still in iCloud (or another provider) SF_DATALESS.
const SF_DATALESS: u32 = 0x4000_0000;

/// Windows: RECALL_ON_DATA_ACCESS, RECALL_ON_OPEN and OFFLINE.
#[cfg(any(windows, test))]
const WINDOWS_CLOUD_ATTRIBUTES: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;

fn flags_say_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

#[cfg(any(windows, test))]
fn attributes_say_cloud(attributes: u32) -> bool {
    attributes & WINDOWS_CLOUD_ATTRIBUTES != 0
}

#[cfg(target_os = "macos")]
fn is_dataless(metadata: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    flags_say_dataless(metadata.st_flags())
}

#[cfg(windows)]
fn is_dataless(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    attributes_say_cloud(metadata.file_attributes())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_dataless(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// At most `MAX_READ_BYTES` of the file at `real` (a path `resolve_inside` gave), and its whole length. Opened without
/// following a link, and checked again once open: what was there a moment ago may have been swapped.
fn read_some(real: &Path, roots: &[PathBuf]) -> Result<(Vec<u8>, u64), PreviewError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(real).map_err(|error| PreviewError::Unreadable(error.to_string()))?;
    // What was opened is asked from the system, not assumed: a folder swapped for a link between the check and the open
    // would otherwise be read from wherever it now leads.
    if let Some(opened) = path_of_open_file(&file) {
        if !roots.iter().any(|root| opened.starts_with(root)) {
            return Err(PreviewError::Outside);
        }
    }
    let metadata = file.metadata().map_err(|error| PreviewError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(PreviewError::NotRegular);
    }
    if is_dataless(&metadata) {
        return Err(PreviewError::Dataless);
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES as u64).read_to_end(&mut bytes).map_err(|error| PreviewError::Unreadable(error.to_string()))?;
    Ok((bytes, metadata.len()))
}

/// Where the open `file` is now, as the system says (macOS: F_GETPATH; Linux: /proc/self/fd). None where this can't be asked.
#[cfg(target_os = "macos")]
fn path_of_open_file(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: the descriptor belongs to `file`, which is open for the whole call, and F_GETPATH writes at most PATH_MAX
    // bytes (a NUL-terminated path) into `buffer`, which is exactly PATH_MAX long.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) };
    if result == -1 {
        return None;
    }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..length])))
}

#[cfg(target_os = "linux")]
fn path_of_open_file(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn path_of_open_file(_file: &std::fs::File) -> Option<PathBuf> {
    None
}

// MARK: Decoding

/// The text of `bytes`: UTF-8 (a BOM dropped; a character cut by the read limit dropped), else Latin-1, in which every
/// byte is the character of that number. A NUL in the first bytes means it is not text.
fn decode(bytes: &[u8], cut_by_limit: bool) -> Result<(String, &'static str), PreviewError> {
    if bytes[..bytes.len().min(NOT_TEXT_PROBE)].contains(&0) {
        return Err(PreviewError::NotText);
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok((text.to_string(), "utf-8")),
        // Only the end is wrong, and only because the read stopped there.
        Err(error) if cut_by_limit && error.error_len().is_none() => {
            Ok((String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned(), "utf-8"))
        }
        Err(_) => Ok((bytes.iter().map(|&byte| byte as char).collect(), "latin-1")),
    }
}

/// The lines of `text`: split at "\n", a "\r" before it dropped, and no empty line after the last newline.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    if text.ends_with('\n') || text.is_empty() {
        lines.pop();
    }
    lines
}

/// A control character shows as its picture (U+2400…), and a bidirectional override as U+FFFD: a file must not be able to
/// move the text around on screen or ring a bell in the copy. A tab stays.
fn made_visible(line: &str) -> std::borrow::Cow<'_, str> {
    let odd = |c: char| (c.is_control() && c != '\t') || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    if !line.chars().any(odd) {
        return std::borrow::Cow::Borrowed(line);
    }
    line.chars()
        .map(|c| match c {
            '\u{7F}' => '\u{2421}',
            c if c.is_control() && c != '\t' && (c as u32) < 0x20 => char::from_u32(0x2400 + c as u32).unwrap_or('\u{FFFD}'),
            c if odd(c) => '\u{FFFD}',
            c => c,
        })
        .collect::<String>()
        .into()
}

/// The part of the lines sent: from where, to where (exclusive).
fn window(total: usize, around: Option<usize>) -> (usize, usize) {
    if total <= MAX_LINES_SENT {
        return (0, total);
    }
    let middle = around.map(|line| line.saturating_sub(1)).unwrap_or(0).min(total - 1);
    let start = middle.saturating_sub(MAX_LINES_SENT / 2).min(total - MAX_LINES_SENT);
    (start, start + MAX_LINES_SENT)
}

/// `line` cut at `MAX_LINE_CHARS` characters (never inside one), and how many characters went.
fn cut(line: &str) -> (&str, usize) {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((at, _)) => (&line[..at], line[at..].chars().count()),
        None => (line, 0),
    }
}

fn cut_mark(gone: usize) -> (u8, String) {
    (Class::Cut as u8, format!("… {} more characters", gone))
}

// MARK: Colors

fn scope_classes() -> &'static [(Scope, Class)] {
    static TABLE: OnceLock<Vec<(Scope, Class)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        // A scope takes the first of these that is a prefix of it, so a specific one goes before the general one it is
        // part of.
        let table: &[(&str, Class)] = &[
            ("comment", Class::Comment),
            ("punctuation.definition.comment", Class::Comment),
            ("string", Class::String),
            ("punctuation.definition.string", Class::String),
            ("constant.numeric", Class::Number),
            ("constant", Class::Constant),
            ("support.constant", Class::Constant),
            ("keyword.operator", Class::Operator),
            ("keyword", Class::Keyword),
            ("storage.type.annotation", Class::Attribute),
            ("storage", Class::Keyword),
            ("variable.language", Class::Keyword),
            ("variable.annotation", Class::Attribute),
            ("variable.function", Class::Function),
            ("entity.name.function", Class::Function),
            ("support.function", Class::Function),
            ("entity.name.tag", Class::Tag),
            ("punctuation.definition.tag", Class::Tag),
            ("entity.other.attribute-name", Class::Attribute),
            ("meta.annotation", Class::Attribute),
            ("entity.name", Class::Type),
            ("entity.other.inherited-class", Class::Type),
            ("support.type", Class::Type),
            ("support.class", Class::Type),
            ("variable", Class::Variable),
            ("punctuation", Class::Operator),
            ("meta.preprocessor", Class::Keyword),
            ("markup.heading", Class::Keyword),
            ("markup.raw", Class::String),
            ("markup.inserted", Class::String),
            ("markup.deleted", Class::Keyword),
            ("markup.underline.link", Class::Function),
        ];
        table.iter().filter_map(|(name, class)| Scope::new(name).ok().map(|scope| (scope, *class))).collect()
    })
}

/// The class of the innermost scope of the stack that has one.
fn class_of(stack: &ScopeStack) -> Class {
    let table = scope_classes();
    for scope in stack.as_slice().iter().rev() {
        if let Some((_, class)) = table.iter().find(|(prefix, _)| prefix.is_prefix_of(*scope)) {
            return *class;
        }
    }
    Class::Plain
}

/// The syntaxes, loaded the first time they are asked for (a few milliseconds, about 1 MB of data, then about 20 MB of
/// compiled regexes as they are used) by a command that runs off the main thread, and kept.
///
/// Letting them go after two minutes idle was built and measured (2026-12-11, release, `measure_footprint`): the set was
/// freed (a Weak to it no longer upgraded) but the process's footprint stayed at 25 MB (2.2 MB before the first preview,
/// 25 MB after it, 25 MB after the drop and after `malloc_zone_pressure_relief`, 28 MB after using it again), because the
/// allocator keeps the freed pages. A drop that returns nothing is code for nothing, so the simple version stays.
pub fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

/// Extensions the syntaxes don't list but that are the same language.
const ALIASES: &[(&str, &str)] = &[
    ("csproj", "xml"), ("props", "xml"), ("targets", "xml"), ("resx", "xml"),
    ("plist", "xml"), ("vbproj", "xml"), ("fsproj", "xml"), ("slnx", "xml"), ("jsonc", "json"), ("json5", "json"),
    ("yml", "yaml"),
];

/// JavaScript is colored by the TypeScript syntaxes (JSX by TSX), with the name people expect. The JavaScript syntax loops
/// for ever inside one line on `x /* a` followed by a line that ends the comment (found by an audit, 2026-12-11), and
/// TypeScript is a superset that doesn't.
fn javascript_as(extension: &str) -> Option<(&'static str, &'static str)> {
    match extension {
        "js" | "mjs" | "cjs" => Some(("ts", "JavaScript")),
        "jsx" => Some(("tsx", "JSX")),
        _ => None,
    }
}

/// How a syntax is named to people.
fn language_name(syntax: &SyntaxReference) -> String {
    match syntax.name.as_str() {
        "TypeScriptReact" => "TSX".into(),
        "Vue Component" => "Vue".into(),
        "Bourne Again Shell (bash)" => "Shell".into(),
        "PHP Source" => "PHP".into(),
        other => other.into(),
    }
}

/// The syntax for a file: by its whole name (Dockerfile, Makefile, .gitignore), by its extension, by what it starts with
/// (a "#!" line). None means plain text.
fn syntax_for<'a>(set: &'a SyntaxSet, path: &Path, first_line: &str) -> Option<&'a SyntaxReference> {
    let name = path.file_name()?.to_string_lossy();
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_lowercase());
    if let Some((syntax, _)) = extension.as_deref().and_then(javascript_as) {
        return set.find_syntax_by_extension(syntax);
    }
    let found = set
        .find_syntax_by_extension(&name)
        .or_else(|| extension.as_deref().and_then(|extension| set.find_syntax_by_extension(extension)))
        .or_else(|| {
            let alias = ALIASES.iter().find(|(from, _)| Some(*from) == extension.as_deref())?.1;
            set.find_syntax_by_extension(alias)
        })
        .or_else(|| set.find_syntax_by_first_line(first_line));
    found.filter(|syntax| syntax.name != "Plain Text")
}

/// One syntax's parser, fed a line at a time, its scopes carried from one line to the next.
struct Lexer<'a> {
    set: &'a SyntaxSet,
    state: ParseState,
    stack: ScopeStack,
}

impl<'a> Lexer<'a> {
    fn new(set: &'a SyntaxSet, syntax: &SyntaxReference) -> Lexer<'a> {
        Lexer { set, state: ParseState::new(syntax), stack: ScopeStack::new() }
    }

    /// `shown` (no newline) as `[class, text]` tokens that add up to it, neighbors of one class joined. None when the
    /// parser gave up on the line.
    fn line(&mut self, shown: &str) -> Option<Vec<(u8, String)>> {
        let ops = self.state.parse_line(&format!("{shown}\n"), self.set).ok()?;
        let mut tokens: Vec<(u8, String)> = Vec::new();
        let mut push = |class: Class, text: &str| join_token(&mut tokens, class, text);
        let mut last = 0;
        for (at, op) in ops {
            let at = at.min(shown.len());
            if at > last {
                push(class_of(&self.stack), &shown[last..at]);
                last = at;
            }
            if self.stack.apply(&op).is_err() {
                self.stack = ScopeStack::new();
            }
        }
        push(class_of(&self.stack), &shown[last..]);
        Some(tokens)
    }
}

/// `text` after the last token when it has the same class, else as a token of its own.
fn join_token(tokens: &mut Vec<(u8, String)>, class: Class, text: &str) {
    if text.is_empty() {
        return;
    }
    match tokens.last_mut() {
        Some((last, joined)) if *last == class as u8 => joined.push_str(text),
        _ => tokens.push((class as u8, text.to_string())),
    }
}

/// A line of tokens as the page gets it: a string when none has a color.
fn line_of(tokens: Vec<(u8, String)>, gone: usize) -> Line {
    let mut tokens = tokens;
    if gone > 0 {
        tokens.push(cut_mark(gone));
    }
    if tokens.iter().all(|(class, _)| *class == Class::Plain as u8) {
        Line::Plain(tokens.into_iter().map(|(_, text)| text).collect())
    } else {
        Line::Tokens(tokens)
    }
}

/// When to stop: the time, and whether the page chose something else.
struct Stop<'a> {
    deadline: Instant,
    cancel: &'a dyn Fn() -> bool,
}

/// Colors lines `from..to` of `lines` (all before `from` are parsed too, for the state they leave: an open comment). Gives
/// up when the deadline passes (the rest is plain; what it says is whether it got to the end), and with Cancelled when the
/// page chose something else, which it asks every `CANCEL_CHECK_LINES` lines.
fn highlight(set: &SyntaxSet, syntax: &SyntaxReference, lines: &[&str], from: usize, to: usize, stop: &Stop) -> Result<(Vec<Line>, bool), PreviewError> {
    let mut lexer = Lexer::new(set, syntax);
    let mut out = Vec::with_capacity(to - from);
    let mut finished = true;
    for (index, line) in lines.iter().enumerate().take(to) {
        if index % CANCEL_CHECK_LINES == 0 && (stop.cancel)() {
            return Err(PreviewError::Cancelled);
        }
        let (shown, gone) = cut(line);
        let shown = made_visible(shown);
        if finished && Instant::now() >= stop.deadline {
            finished = false;
        }
        let tokens = if finished { lexer.line(&shown) } else { None };
        if tokens.is_none() {
            finished = false;
        }
        if index >= from {
            out.push(match tokens {
                Some(tokens) => line_of(tokens, gone),
                None => plain_line(&shown, gone),
            });
        }
    }
    Ok((out, finished))
}

/// Razor colored by two syntaxes (razor.rs): the markup as HTML, the code as C#, the `@` words as keywords and variables.
/// Same contract as `highlight`. Every line's text comes out exactly as it went in.
fn highlight_razor(set: &SyntaxSet, lines: &[&str], from: usize, to: usize, stop: &Stop) -> Result<(Vec<Line>, bool), PreviewError> {
    use crate::razor::{regions, Kind};
    let (Some(html), Some(csharp)) = (set.find_syntax_by_extension("html"), set.find_syntax_by_extension("cs")) else {
        let sent = lines[from..to].iter().map(|line| { let (shown, gone) = cut(line); plain_line(&made_visible(shown), gone) });
        return Ok((sent.collect(), false));
    };
    let shown: Vec<(std::borrow::Cow<str>, usize)> = lines.iter().map(|line| { let (text, gone) = cut(line); (made_visible(text), gone) }).collect();
    let text = shown.iter().map(|(line, _)| line.as_ref()).collect::<Vec<_>>().join("\n");
    let (mut html_lexer, mut code_lexer) = (Lexer::new(set, html), Lexer::new(set, csharp));
    // The text as tokens in order, the line breaks among them as plain tokens of their own.
    let mut stream: Vec<(u8, String)> = Vec::new();
    let (mut finished, mut counted) = (true, 0usize);
    for region in regions(&text) {
        let piece = &text[region.start..region.end];
        let class = match region.kind {
            Kind::Keyword => Some(Class::Keyword),
            Kind::Variable => Some(Class::Variable),
            Kind::Comment => Some(Class::Comment),
            Kind::Html | Kind::Code => None,
        };
        if let Some(class) = class {
            join_token(&mut stream, class, piece);
            continue;
        }
        for sub in piece.split_inclusive('\n') {
            counted += 1;
            if counted % CANCEL_CHECK_LINES == 0 && (stop.cancel)() {
                return Err(PreviewError::Cancelled);
            }
            let (body, newline) = match sub.strip_suffix('\n') {
                Some(body) => (body, true),
                None => (sub, false),
            };
            if finished && Instant::now() >= stop.deadline {
                finished = false;
            }
            let lexer = if region.kind == Kind::Html { &mut html_lexer } else { &mut code_lexer };
            match if finished { lexer.line(body) } else { None } {
                Some(tokens) => {
                    for (class, text) in tokens {
                        stream.push((class, text));
                    }
                }
                None => {
                    finished = false;
                    join_token(&mut stream, Class::Plain, body);
                }
            }
            if newline {
                join_token(&mut stream, Class::Plain, "\n");
            }
        }
    }
    // Back into lines at the line breaks.
    let mut rows: Vec<Vec<(u8, String)>> = vec![Vec::new()];
    for (class, text) in stream {
        let mut parts = text.split('\n');
        if let Some(first) = parts.next() {
            if let (false, Some(row)) = (first.is_empty(), rows.last_mut()) {
                row.push((class, first.to_string()));
            }
        }
        for part in parts {
            rows.push(Vec::new());
            if let (false, Some(row)) = (part.is_empty(), rows.last_mut()) {
                row.push((class, part.to_string()));
            }
        }
    }
    let sent = (from..to).map(|index| {
        let mut tokens: Vec<(u8, String)> = Vec::new();
        for (class, text) in rows.get(index).into_iter().flatten() {
            match tokens.last_mut() {
                Some((last, joined)) if last == class => joined.push_str(text),
                _ => tokens.push((*class, text.clone())),
            }
        }
        line_of(tokens, shown[index].1)
    });
    Ok((sent.collect(), finished))
}

fn plain_line(shown: &str, gone: usize) -> Line {
    if gone == 0 {
        Line::Plain(shown.to_string())
    } else {
        Line::Tokens(vec![(Class::Plain as u8, shown.to_string()), cut_mark(gone)])
    }
}

/// Code in a Markdown block (```lang) as tokens, the line breaks among them; None when the language isn't one we have or
/// the time is up.
fn color_block(set: &SyntaxSet, lang: &str, code: &str, stop: &Stop) -> Option<Vec<(u8, String)>> {
    let lang = lang.to_lowercase();
    let word = BLOCK_ALIASES.iter().find(|(from, _)| *from == lang).map_or(lang.as_str(), |(_, to)| *to);
    let syntax = set.find_syntax_by_token(word).filter(|syntax| syntax.name != "Plain Text")?;
    let mut lexer = Lexer::new(set, syntax);
    let mut tokens: Vec<(u8, String)> = Vec::new();
    for (index, line) in code.lines().enumerate() {
        if Instant::now() >= stop.deadline || (index % CANCEL_CHECK_LINES == 0 && (stop.cancel)()) {
            return None;
        }
        let (shown, _) = cut(line);
        let shown = made_visible(shown);
        if index > 0 {
            join_token(&mut tokens, Class::Plain, "\n");
        }
        for (class, text) in lexer.line(&shown)? {
            match tokens.last_mut() {
                Some((last, joined)) if *last == class => joined.push_str(&text),
                _ => tokens.push((class, text)),
            }
        }
    }
    if code.ends_with('\n') {
        join_token(&mut tokens, Class::Plain, "\n");
    }
    Some(tokens)
}

/// What people write after the fence that isn't a name or an extension the syntaxes know.
const BLOCK_ALIASES: &[(&str, &str)] = &[
    ("csharp", "cs"), ("c#", "cs"), ("typescript", "ts"), ("python", "py"), ("rust", "rs"),
    ("js", "ts"), ("javascript", "ts"), ("mjs", "ts"), ("cjs", "ts"), ("jsx", "tsx"),
    ("shell", "sh"), ("bash", "sh"), ("zsh", "sh"), ("golang", "go"), ("kotlin", "kt"), ("yml", "yaml"), ("jsonc", "json"),
    ("c++", "cpp"), ("razor", "html"), ("cshtml", "html"),
];

// MARK: Formatting (for display only)

/// The deepest indent a formatted text gets, and the most it may grow: `a{` repeated, or brackets nested deeper, would
/// otherwise grow with the square of their number (32 KB of input made 520 MB), so past either limit the text is not
/// laid out.
const MAX_INDENT: usize = 32;
const MAX_FORMATTED_BYTES: usize = 2_000_000;

fn formatted_limit(text: &str) -> usize {
    text.len().saturating_mul(4).min(MAX_FORMATTED_BYTES)
}

/// Whether the Format button is offered for JSON: valid, and written in a few lines. Nothing is laid out to know.
fn can_format_json(text: &str, lines: &[&str]) -> bool {
    lines.len() <= 3 && !matches!(text.trim(), "{}" | "[]") && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// JSON laid out with two spaces. The text is walked, not parsed into values and written back: keys stay in the file's
/// order, a repeated key stays, and a number keeps its digits (1e400, 12345678901234567890). None when it isn't valid
/// JSON, or already looks like this.
pub fn pretty_json(text: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let limit = formatted_limit(text);
    let mut out = String::with_capacity(text.len().min(limit) * 2);
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    let mut chars = text.chars().peekable();
    let indent = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth.min(MAX_INDENT)));
    };
    while let Some(c) = chars.next() {
        if out.len() > limit {
            return None;
        }
        if in_string {
            out.push(c);
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                while chars.peek().is_some_and(|next| next.is_whitespace()) {
                    chars.next();
                }
                if chars.peek().is_some_and(|next| *next == if c == '{' { '}' } else { ']' }) {
                    out.extend(chars.next());
                } else {
                    depth += 1;
                    indent(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                indent(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                indent(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    (out.trim() != text.trim()).then_some(out)
}

/// CSS laid out one declaration to a line, two spaces deep. Strings, comments and parentheses (`url(data:…;base64,…)`)
/// are left whole. Written by hand: a formatter's crate would add more to the program than the preview is worth.
pub fn pretty_css(text: &str) -> Option<String> {
    let limit = formatted_limit(text);
    let mut out = String::with_capacity(text.len().min(limit) * 2);
    let (mut depth, mut parens) = (0usize, 0usize);
    let mut chars = text.chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        while out.ends_with(' ') {
            out.pop();
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.extend(std::iter::repeat_n("  ", depth.min(MAX_INDENT)));
    };
    while let Some(c) = chars.next() {
        if out.len() > limit {
            return None;
        }
        match c {
            '"' | '\'' => {
                out.push(c);
                while let Some(inner) = chars.next() {
                    out.push(inner);
                    if inner == '\\' {
                        out.extend(chars.next());
                    } else if inner == c {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                newline(&mut out, depth);
                out.push('/');
                let mut previous = '/';
                for inner in chars.by_ref() {
                    out.push(inner);
                    if previous == '*' && inner == '/' {
                        break;
                    }
                    previous = inner;
                }
                newline(&mut out, depth);
            }
            '(' => {
                parens += 1;
                out.push(c);
            }
            ')' => {
                parens = parens.saturating_sub(1);
                out.push(c);
            }
            '{' if parens == 0 => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push_str(" {");
                depth += 1;
                newline(&mut out, depth);
            }
            '}' if parens == 0 => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push('}');
                newline(&mut out, depth);
            }
            ';' if parens == 0 => {
                out.push(';');
                newline(&mut out, depth);
            }
            ':' if parens == 0 && depth > 0 => out.push_str(": "),
            c if c.is_whitespace() => {
                if !out.ends_with(|last: char| last.is_whitespace()) {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
    }
    let mut formatted = String::new();
    for line in out.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()) {
        // "a: " from `a :  b` and a space at a line's end are what the walk leaves; the rest is as written.
        formatted.push_str(&line.replace(":  ", ": "));
        formatted.push('\n');
        if formatted.len() > limit {
            return None;
        }
    }
    Some(formatted)
}

/// Whether CSS looks minified: a few very long lines.
fn looks_minified(lines: &[&str]) -> bool {
    lines.len() <= 3 && lines.iter().any(|line| line.len() > 300)
}

// MARK: Markdown

/// Whether this is Markdown (by its extension).
fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        ["md", "markdown", "mdown", "markdn"].iter().any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// A link's address, when it may be given to the opener: http, https or mailto, with nothing in it that a program could
/// take for more than the address. `javascript:`, `data:`, `file:` and relative ones are shown, not followed.
pub fn safe_href(url: &str) -> Option<String> {
    let url = url.trim();
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) || url.len() > 2_000 {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme)).then(|| url.to_string())
}

/// A line's or block's tokens: `(class, text)`.
type Tokens = Vec<(u8, String)>;

/// Markdown as a tree of the few nodes the page builds, the code blocks plain.
#[cfg(test)]
pub fn markdown_tree(source: &str) -> Option<Vec<Node>> {
    markdown_tree_colored(source, &mut |_, _| None)
}

/// Markdown as a tree of the few nodes the page builds. Raw HTML becomes a node whose text the page shows as it is; an
/// image becomes its description; a link keeps its address only when `safe_href` allows it. A fenced code block with a
/// language goes through `color` (language, code), which may give it as tokens.
pub fn markdown_tree_colored(source: &str, color: &mut dyn FnMut(&str, &str) -> Option<Tokens>) -> Option<Vec<Node>> {
    use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    // Open containers; None stands for one that is too deep to keep: its children go to the one outside.
    let mut stack: Vec<Option<Element>> = Vec::new();
    let mut roots: Vec<Node> = Vec::new();
    let mut nodes = 0usize;
    let mut sink = |stack: &mut Vec<Option<Element>>, node: Node| match stack.iter_mut().rev().find_map(|open| open.as_mut()) {
        Some(parent) => parent.c.push(node),
        None => roots.push(node),
    };
    for event in Parser::new_ext(source, options) {
        nodes += 1;
        if nodes > MAX_MARKDOWN_NODES {
            return None;
        }
        match event {
            Event::Start(tag) => {
                if stack.len() >= MAX_MARKDOWN_DEPTH {
                    stack.push(None);
                    continue;
                }
                let element = match tag {
                    Tag::Paragraph => Element::new("p"),
                    Tag::Heading { level, .. } => {
                        let mut element = Element::new("h");
                        element.n = Some(match level {
                            HeadingLevel::H1 => 1,
                            HeadingLevel::H2 => 2,
                            HeadingLevel::H3 => 3,
                            HeadingLevel::H4 => 4,
                            HeadingLevel::H5 => 5,
                            HeadingLevel::H6 => 6,
                        });
                        element
                    }
                    Tag::BlockQuote(_) => Element::new("blockquote"),
                    Tag::CodeBlock(kind) => {
                        let mut element = Element::new("pre");
                        if let CodeBlockKind::Fenced(info) = kind {
                            let lang: String = info.split_whitespace().next().unwrap_or("").chars().take(30).collect();
                            element.lang = (!lang.is_empty()).then_some(lang);
                        }
                        element
                    }
                    Tag::List(None) => Element::new("ul"),
                    Tag::List(Some(start)) => {
                        let mut element = Element::new("ol");
                        element.n = Some(start);
                        element
                    }
                    Tag::Item => Element::new("li"),
                    Tag::Emphasis => Element::new("em"),
                    Tag::Strong => Element::new("strong"),
                    Tag::Strikethrough => Element::new("del"),
                    Tag::Link { dest_url, title, .. } => {
                        let mut element = Element::new("a");
                        element.href = safe_href(&dest_url);
                        element.title = if element.href.is_some() {
                            (!title.is_empty()).then(|| title.to_string())
                        } else {
                            Some(dest_url.chars().take(200).collect())
                        };
                        element
                    }
                    Tag::Image { title, .. } => {
                        let mut element = Element::new("img");
                        element.title = (!title.is_empty()).then(|| title.to_string());
                        element
                    }
                    Tag::Table(_) => Element::new("table"),
                    Tag::TableHead => Element::new("thead"),
                    Tag::TableRow => Element::new("tr"),
                    Tag::TableCell => Element::new("td"),
                    Tag::HtmlBlock => {
                        let mut element = Element::new("html");
                        element.block = true;
                        element
                    }
                    // Footnotes, definition lists, metadata and the rest: their text, in the container outside.
                    _ => {
                        stack.push(None);
                        continue;
                    }
                };
                stack.push(Some(element));
            }
            Event::End(end) => {
                let Some(open) = stack.pop() else { continue };
                let Some(mut element) = open else { continue };
                if let (TagEnd::CodeBlock, Some(lang)) = (&end, element.lang.as_deref()) {
                    let code: String = element.c.iter().filter_map(|node| if let Node::Text(text) = node { Some(text.as_str()) } else { None }).collect();
                    if let Some(tokens) = color(lang, &code) {
                        element.c = tokens.into_iter().map(Node::Token).collect();
                    }
                }
                if matches!(end, TagEnd::TableHead) {
                    // The header's cells are th, in a thead with the row inside.
                    for cell in element.c.iter_mut() {
                        if let Node::Element(cell) = cell {
                            cell.t = "th";
                        }
                    }
                    let row = Element { t: "tr", c: std::mem::take(&mut element.c), ..Element::new("tr") };
                    element.c = vec![Node::Element(row)];
                }
                sink(&mut stack, Node::Element(element));
            }
            Event::Text(text) => sink(&mut stack, Node::Text(text.to_string())),
            Event::Code(text) => {
                let mut element = Element::new("code");
                element.c.push(Node::Text(text.to_string()));
                sink(&mut stack, Node::Element(element));
            }
            Event::Html(text) => sink(&mut stack, Node::Text(text.to_string())),
            Event::InlineHtml(text) => {
                let mut element = Element::new("html");
                element.c.push(Node::Text(text.to_string()));
                sink(&mut stack, Node::Element(element));
            }
            Event::SoftBreak => sink(&mut stack, Node::Text("\n".into())),
            Event::HardBreak => sink(&mut stack, Node::Element(Element::new("br"))),
            Event::Rule => sink(&mut stack, Node::Element(Element::new("hr"))),
            Event::TaskListMarker(checked) => {
                if let Some(item) = stack.iter_mut().rev().find_map(|open| open.as_mut()) {
                    item.checked = Some(checked);
                }
            }
            _ => {}
        }
    }
    Some(roots)
}

// MARK: The whole

/// A file read for a preview: what the parent process checks and reads, and sends on as text.
pub struct FileText {
    pub real: PathBuf,
    pub text: String,
    pub encoding: String,
    pub truncated: bool,
    pub length: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Reads the file at `path`, which must be inside `roots`: every safety rule is here, in the process that has the
/// app's other work. The colors are made from the text by another process that can be killed (preview_worker.rs).
pub fn read_for_preview(path: &str, roots: &[PathBuf], skipped: &[PathBuf]) -> Result<FileText, PreviewError> {
    let real = resolve_inside(Path::new(path), roots)?;
    let roots: Vec<PathBuf> = roots.iter().filter_map(|root| root.canonicalize().ok()).collect();
    let skipped: Vec<PathBuf> = skipped.iter().filter_map(|folder| folder.canonicalize().ok()).collect();
    if kept_out(&real, &roots, &skipped) {
        return Err(PreviewError::KeptOut);
    }
    let (bytes, length) = read_some(&real, &roots)?;
    let truncated = length > bytes.len() as u64;
    let (text, encoding) = decode(&bytes, truncated)?;
    let modified = std::fs::metadata(&real).ok().and_then(|metadata| metadata.modified().ok());
    Ok(FileText { real, text, encoding: encoding.to_string(), truncated, length, modified })
}

/// The preview with no colors at all, made without the syntaxes: what the shell answers when the worker could not be used
/// (not started, took too long, was stopped). The language is named by the extension. Nothing is formatted.
pub fn plain_preview(path: &Path, text: &str, encoding: &str, truncated: bool, options: &Options) -> Preview {
    let lines = split_lines(text);
    let (from, to) = window(lines.len(), options.around);
    let sent = lines[from..to].iter().map(|line| {
        let (shown, gone) = cut(line);
        plain_line(&made_visible(shown), gone)
    });
    let language = path.extension().map_or_else(|| "Plain text".to_string(), |extension| extension.to_string_lossy().to_uppercase());
    Preview {
        language,
        lines: sent.collect(),
        first: from + 1,
        total_lines: lines.len(),
        truncated,
        ticket: None,
        highlighted: false,
        encoding: encoding.to_string(),
        can_format: None,
        formatted: false,
        markdown: None,
    }
}

/// The preview of `bytes`, the start of a file named `path` that is `length` bytes long.
#[cfg(test)]
fn preview_bytes(path: &Path, bytes: &[u8], length: u64, options: &Options, budget: Duration) -> Result<Preview, PreviewError> {
    preview_bytes_with(path, bytes, length, options, budget, &|| false)
}

/// As `preview_bytes`, asking `cancel` now and then whether to stop.
#[cfg(test)]
fn preview_bytes_with(path: &Path, bytes: &[u8], length: u64, options: &Options, budget: Duration, cancel: &dyn Fn() -> bool)
    -> Result<Preview, PreviewError> {
    let truncated = length > bytes.len() as u64;
    let (text, encoding) = decode(bytes, truncated)?;
    compute(path, text, encoding, truncated, options, budget, cancel)
}

/// The preview of `text`, read from a file named `path`: the colors, the formatting, the Markdown. This is what the worker
/// process runs; `path` is only a name here (its extension picks the language), the file is not touched.
pub fn compute(path: &Path, text: String, encoding: &str, truncated: bool, options: &Options, budget: Duration, cancel: &dyn Fn() -> bool)
    -> Result<Preview, PreviewError> {
    let started = Instant::now();
    let mut text = text;
    let mut lines = split_lines(&text);
    let (mut can_format, mut formatted) = (None, false);
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_lowercase());
    // Laid out only when asked for (a cost that grows with the text), and then with limits (`pretty_json`, `pretty_css`).
    // Whether the button is there is worked out without laying anything out.
    let source = text.clone();
    match extension.as_deref() {
        Some("json") if !truncated => {
            can_format = can_format_json(&text, &lines).then_some("json");
            if let (true, Some(pretty)) = (options.format, pretty_json(&text)) {
                text = pretty;
                lines = split_lines(&text);
                formatted = true;
                can_format = Some("json");
            }
        }
        Some("css") if !truncated && looks_minified(&lines) => {
            can_format = Some("css");
            if let (true, Some(pretty)) = (options.format, pretty_css(&text)) {
                text = pretty;
                lines = split_lines(&text);
                formatted = true;
            }
        }
        _ => {}
    }
    let total_lines = lines.len();
    let (from, to) = window(total_lines, options.around);
    let set = syntaxes();
    let stop = Stop { deadline: started + budget, cancel };
    let is_razor = matches!(extension.as_deref(), Some("cshtml" | "razor"));
    let syntax = syntax_for(set, path, lines.first().copied().unwrap_or(""));
    let (sent, mut highlighted, language) = if is_razor {
        let (sent, finished) = highlight_razor(set, &lines, from, to, &stop)?;
        (sent, finished, "Razor".to_string())
    } else if let Some(syntax) = syntax {
        let (sent, finished) = highlight(set, syntax, &lines, from, to, &stop)?;
        let label = extension.as_deref().and_then(javascript_as).map_or_else(|| language_name(syntax), |(_, label)| label.to_string());
        (sent, finished, label)
    } else {
        let sent = lines[from..to].iter().map(|line| {
            let (shown, gone) = cut(line);
            plain_line(&made_visible(shown), gone)
        });
        (sent.collect(), true, "Plain text".to_string())
    };
    let markdown = if is_markdown(path) {
        // Code blocks are colored within the same time; one left plain for want of it says the colors stopped early.
        let mut left_plain = false;
        let tree = markdown_tree_colored(&source, &mut |lang, code| {
            let tokens = color_block(set, lang, code, &stop);
            left_plain |= tokens.is_none() && Instant::now() >= stop.deadline;
            tokens
        });
        highlighted &= !left_plain;
        if (stop.cancel)() {
            return Err(PreviewError::Cancelled);
        }
        tree
    } else {
        None
    };
    Ok(Preview {
        language,
        lines: sent,
        first: from + 1,
        total_lines,
        truncated,
        highlighted,
        encoding: encoding.to_string(),
        ticket: None,
        can_format,
        formatted,
        markdown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::razor;
    use std::sync::Mutex;

    fn temp(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("search-anything-preview-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder.canonicalize().unwrap()
    }

    fn preview_of(name: &str, text: &str) -> Preview {
        preview_bytes(Path::new(name), text.as_bytes(), text.len() as u64, &Options::default(), Duration::from_secs(5)).unwrap()
    }

    const CSHARP: &str = "using System;\n\n// Decides when an order may still be cancelled.\npublic class OrderService : IPriced\n{\n    private readonly int _limit = 42;\n\n    public bool CanCancel(Order order)\n    {\n        var note = \"too late\";\n        return order.Age < _limit;\n    }\n}\n";

    fn class_of_word(preview: &Preview, word: &str) -> Option<u8> {
        preview.lines.iter().find_map(|line| match line {
            Line::Tokens(tokens) => tokens.iter().find(|(_, text)| text.trim() == word).map(|(class, _)| *class),
            Line::Plain(_) => None,
        })
    }

    // The path

    #[test]
    fn a_file_inside_a_chosen_folder_is_allowed() {
        let root = temp("inside");
        std::fs::write(root.join("a.txt"), "hi").unwrap();
        assert_eq!(resolve_inside(&root.join("a.txt"), std::slice::from_ref(&root)), Ok(root.join("a.txt")));
    }

    #[test]
    fn a_file_outside_every_chosen_folder_is_refused() {
        let (root, other) = (temp("root"), temp("other"));
        std::fs::write(other.join("secret.txt"), "x").unwrap();
        assert_eq!(resolve_inside(&other.join("secret.txt"), &[root]), Err(PreviewError::Outside));
    }

    #[test]
    fn dot_dot_cannot_climb_out_of_a_chosen_folder() {
        let (root, other) = (temp("dots-root"), temp("dots-other"));
        std::fs::write(other.join("secret.txt"), "x").unwrap();
        let sneaky = root.join("..").join(other.file_name().unwrap()).join("secret.txt");
        assert_eq!(resolve_inside(&sneaky, &[root]), Err(PreviewError::Outside));
    }

    #[test]
    fn a_folder_whose_name_only_starts_like_a_chosen_one_is_outside() {
        let root = temp("prefix");
        let sibling = PathBuf::from(format!("{}-more", root.display()));
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("a.txt"), "x").unwrap();
        assert_eq!(resolve_inside(&sibling.join("a.txt"), &[root]), Err(PreviewError::Outside));
        std::fs::remove_dir_all(sibling).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_inside_that_points_outside_is_refused() {
        let (root, other) = (temp("link-root"), temp("link-other"));
        std::fs::write(other.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(other.join("secret.txt"), root.join("innocent.txt")).unwrap();
        std::os::unix::fs::symlink(&other, root.join("folder")).unwrap();
        assert_eq!(resolve_inside(&root.join("innocent.txt"), std::slice::from_ref(&root)), Err(PreviewError::Outside));
        assert_eq!(resolve_inside(&root.join("folder/secret.txt"), &[root]), Err(PreviewError::Outside));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_that_stays_inside_is_followed_to_its_real_file() {
        let root = temp("link-inside");
        std::fs::write(root.join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("real.txt"), root.join("alias.txt")).unwrap();
        assert_eq!(resolve_inside(&root.join("alias.txt"), std::slice::from_ref(&root)), Ok(root.join("real.txt")));
    }

    #[test]
    fn a_relative_path_a_folder_and_a_missing_file_are_refused() {
        let root = temp("kinds");
        std::fs::create_dir(root.join("sub")).unwrap();
        assert_eq!(resolve_inside(Path::new("a.txt"), std::slice::from_ref(&root)), Err(PreviewError::NotAbsolute));
        assert_eq!(resolve_inside(&root.join("sub"), std::slice::from_ref(&root)), Err(PreviewError::NotRegular));
        assert!(matches!(resolve_inside(&root.join("gone.txt"), &[root]), Err(PreviewError::Unreadable(_))));
    }

    #[test]
    fn with_no_chosen_folder_nothing_is_read() {
        let root = temp("none");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        assert_eq!(resolve_inside(&root.join("a.txt"), &[]), Err(PreviewError::Outside));
    }

    #[test]
    fn a_file_whose_content_is_in_the_cloud_is_recognized_by_its_flags() {
        assert!(flags_say_dataless(0x4000_0020));
        assert!(!flags_say_dataless(0x0000_0020));
        assert!(attributes_say_cloud(0x0040_0000));
        assert!(attributes_say_cloud(0x0004_0000 | 0x20));
        assert!(!attributes_say_cloud(0x20));
    }

    #[test]
    fn preview_file_reads_through_the_whole_path() {
        let root = temp("whole");
        std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
        let read = read_for_preview(&root.join("a.rs").display().to_string(), std::slice::from_ref(&root), &[]).unwrap();
        let ok = compute(&read.real, read.text, &read.encoding, read.truncated, &Options::default(), HIGHLIGHT_BUDGET, &|| false).unwrap();
        assert_eq!((ok.language.as_str(), ok.total_lines), ("Rust", 1));
        assert!(matches!(read_for_preview("/etc/hosts", &[root], &[]), Err(PreviewError::Outside)));
    }

    // The text

    #[test]
    fn a_nul_in_the_first_bytes_means_not_text() {
        assert_eq!(decode(b"abc\0def", false), Err(PreviewError::NotText));
    }

    #[test]
    fn a_nul_past_the_probe_is_still_text() {
        let mut bytes = vec![b'a'; NOT_TEXT_PROBE + 10];
        bytes[NOT_TEXT_PROBE + 5] = 0;
        assert!(decode(&bytes, false).is_ok());
    }

    #[test]
    fn text_that_is_not_utf8_is_read_as_latin_1() {
        assert_eq!(decode(b"caf\xE9 \xFC", false), Ok(("café ü".to_string(), "latin-1")));
    }

    #[test]
    fn a_utf8_byte_order_mark_is_dropped() {
        assert_eq!(decode(b"\xEF\xBB\xBFhi", false), Ok(("hi".to_string(), "utf-8")));
    }

    #[test]
    fn a_character_cut_by_the_read_limit_does_not_turn_the_file_into_latin_1() {
        let bytes = "aé".as_bytes();
        assert_eq!(decode(&bytes[..2], true), Ok(("a".to_string(), "utf-8")));
        // Without the limit the same bytes are bad UTF-8.
        assert_eq!(decode(&bytes[..2], false).unwrap().1, "latin-1");
    }

    #[test]
    fn crlf_lines_lose_their_carriage_returns_and_the_last_newline_adds_no_line() {
        assert_eq!(split_lines("one\r\ntwo\r\n"), ["one", "two"]);
        assert_eq!(split_lines("one\ntwo"), ["one", "two"]);
        assert_eq!(split_lines("a\n\nb\n"), ["a", "", "b"]);
        assert!(split_lines("").is_empty());
    }

    #[test]
    fn control_characters_and_bidi_overrides_are_made_visible() {
        assert_eq!(made_visible("a\u{7}b\u{1b}c\td"), "a\u{2407}b\u{241B}c\td");
        assert_eq!(made_visible("x\u{202E}y"), "x\u{FFFD}y");
        assert_eq!(made_visible("plain"), "plain");
    }

    // The limits

    #[test]
    fn at_most_the_limit_is_read_and_the_file_says_it_goes_on() {
        let root = temp("big");
        let line = "0123456789 abcdefghij klmnopqrst uvwxyz\n";
        std::fs::write(root.join("big.txt"), line.repeat(MAX_READ_BYTES / line.len() + 2000)).unwrap();
        let (bytes, length) = read_some(&root.join("big.txt"), std::slice::from_ref(&root)).unwrap();
        assert_eq!(bytes.len(), MAX_READ_BYTES);
        assert!(length > MAX_READ_BYTES as u64);
        let preview = preview_bytes(&root.join("big.txt"), &bytes, length, &Options::default(), Duration::from_secs(5)).unwrap();
        assert!(preview.truncated);
    }

    #[test]
    fn a_file_within_the_limit_is_not_truncated() {
        assert!(!preview_of("a.txt", "short\n").truncated);
    }

    #[test]
    fn more_lines_than_the_limit_send_a_window_centered_on_the_match() {
        let text: String = (1..=12_000).map(|n| format!("line {n}\n")).collect();
        let preview = preview_bytes(Path::new("a.txt"), text.as_bytes(), text.len() as u64,
                                    &Options { around: Some(6_000), ..Options::default() }, Duration::from_secs(5)).unwrap();
        assert_eq!(preview.lines.len(), MAX_LINES_SENT);
        assert_eq!(preview.total_lines, 12_000);
        assert_eq!(preview.first, 6_000 - MAX_LINES_SENT / 2);
        assert_eq!(preview.lines[6_000 - preview.first], Line::Plain("line 6000".into()));
    }

    #[test]
    fn the_window_stays_inside_the_file_at_its_ends() {
        assert_eq!(window(12_000, Some(1)), (0, MAX_LINES_SENT));
        assert_eq!(window(12_000, Some(12_000)), (12_000 - MAX_LINES_SENT, 12_000));
        assert_eq!(window(12_000, None), (0, MAX_LINES_SENT));
        assert_eq!(window(12_000, Some(99_999)), (12_000 - MAX_LINES_SENT, 12_000));
        assert_eq!(window(10, Some(5)), (0, 10));
    }

    #[test]
    fn a_long_line_is_cut_with_a_mark() {
        let text = format!("{}\nshort\n", "x".repeat(MAX_LINE_CHARS + 500));
        let preview = preview_of("a.txt", &text);
        let Line::Tokens(tokens) = &preview.lines[0] else { panic!("not cut: {:?}", preview.lines[0]) };
        assert_eq!(tokens[0].1.chars().count(), MAX_LINE_CHARS);
        assert_eq!(tokens[1], (Class::Cut as u8, "… 500 more characters".to_string()));
        assert_eq!(preview.lines[1], Line::Plain("short".into()));
    }

    #[test]
    fn a_line_of_emoji_is_cut_between_characters() {
        let text = "😀".repeat(MAX_LINE_CHARS + 3);
        let preview = preview_of("a.rs", &text);
        let Line::Tokens(tokens) = &preview.lines[0] else { panic!("not cut") };
        assert_eq!(tokens.iter().map(|(_, text)| text.chars().filter(|c| *c == '😀').count()).sum::<usize>(), MAX_LINE_CHARS);
        assert_eq!(tokens.last().unwrap().1, "… 3 more characters");
    }

    #[test]
    fn highlighting_that_runs_out_of_time_sends_every_line_plain() {
        let text = CSHARP.repeat(50);
        let preview = preview_bytes(Path::new("a.cs"), text.as_bytes(), text.len() as u64, &Options::default(), Duration::ZERO).unwrap();
        assert!(!preview.highlighted);
        assert_eq!(preview.lines.len(), split_lines(&text).len());
        assert!(preview.lines.iter().all(|line| matches!(line, Line::Plain(_))));
    }

    #[test]
    fn highlighting_that_finishes_says_so() {
        assert!(preview_of("a.cs", CSHARP).highlighted);
    }

    #[test]
    fn the_tokens_of_every_line_add_up_to_the_line() {
        let preview = preview_of("a.cs", CSHARP);
        let lines = split_lines(CSHARP);
        for (line, sent) in lines.iter().zip(&preview.lines) {
            assert_eq!(&sent.text(), line);
        }
    }

    #[test]
    fn emoji_and_tabs_survive_highlighting() {
        let preview = preview_of("a.cs", "var s = \"héllo 😀\"; // 😀\n\tint x = 1;\n");
        assert_eq!(preview.lines[0].text(), "var s = \"héllo 😀\"; // 😀");
        assert_eq!(preview.lines[1].text(), "\tint x = 1;");
    }

    // The colors

    #[test]
    fn a_csharp_sample_has_keywords_types_strings_and_comments() {
        let preview = preview_of("OrderService.cs", CSHARP);
        assert_eq!(preview.language, "C#");
        assert_eq!(class_of_word(&preview, "public"), Some(Class::Keyword as u8));
        assert_eq!(class_of_word(&preview, "class"), Some(Class::Keyword as u8));
        assert_eq!(class_of_word(&preview, "OrderService"), Some(Class::Type as u8));
        assert_eq!(class_of_word(&preview, "\"too late\""), Some(Class::String as u8));
        assert_eq!(class_of_word(&preview, "42"), Some(Class::Number as u8));
        let comment = preview.lines.iter().find(|line| line.text().starts_with("// Decides")).unwrap();
        let Line::Tokens(tokens) = comment else { panic!("comment is plain") };
        assert!(tokens.iter().all(|(class, _)| *class == Class::Comment as u8), "{tokens:?}");
    }

    #[test]
    fn a_comment_that_opens_before_the_window_is_still_a_comment() {
        let mut text = String::from("/*\n");
        text.extend((0..6_000).map(|n| format!("inside {n}\n")));
        text.push_str("*/\nint x;\n");
        let preview = preview_bytes(Path::new("a.c"), text.as_bytes(), text.len() as u64,
                                    &Options { around: Some(5_500), ..Options::default() }, Duration::from_secs(5)).unwrap();
        assert!(preview.first > 1);
        assert!(matches!(&preview.lines[0], Line::Tokens(tokens) if tokens[0].0 == Class::Comment as u8), "{:?}", preview.lines[0]);
    }

    /// The languages the brief names. Razor and PowerShell are not in the syntaxes (neither syntect's nor two-face's), so
    /// they are shown as plain text.
    #[test]
    fn the_languages_asked_for_resolve_except_razor_and_powershell() {
        let set = syntaxes();
        let name = |file: &str| syntax_for(set, Path::new(file), "").map(language_name);
        for (file, language) in [("a.cs", "C#"), ("a.ts", "TypeScript"), ("a.tsx", "TSX"), ("a.scss", "SCSS"), ("a.vue", "Vue"),
                                 ("a.svelte", "Svelte"), ("a.kt", "Kotlin"), ("a.swift", "Swift"), ("Dockerfile", "Dockerfile"),
                                 ("a.toml", "TOML"), ("a.yaml", "YAML"), ("a.yml", "YAML"), ("a.sql", "SQL"),
                                 ("App.csproj", "XML")] {
            assert_eq!(name(file).as_deref(), Some(language), "{file}");
        }
        // JavaScript is colored by the TypeScript syntaxes and called what it is.
        for (file, language) in [("a.js", "JavaScript"), ("a.mjs", "JavaScript"), ("a.cjs", "JavaScript"), ("a.jsx", "JSX")] {
            assert_eq!(preview_of(file, "let a = 1;\n").language, language, "{file}");
        }
        assert_eq!(name("page.cshtml"), None);
        assert_eq!(name("script.ps1"), None);
        assert_eq!(preview_of("script.ps1", "Write-Host 'hi'\n").language, "Plain text");
    }

    #[test]
    fn a_script_is_known_by_its_first_line() {
        let set = syntaxes();
        assert!(syntax_for(set, Path::new("run"), "#!/bin/bash").is_some());
        assert!(syntax_for(set, Path::new("notes.txt"), "hello").is_none());
    }

    #[test]
    fn every_class_the_page_knows_is_one_the_highlighter_can_send() {
        let classes = [Class::Plain, Class::Keyword, Class::String, Class::Comment, Class::Number, Class::Type, Class::Function,
                       Class::Constant, Class::Operator, Class::Tag, Class::Attribute, Class::Variable, Class::Cut];
        for (number, class) in classes.iter().enumerate() {
            assert_eq!(*class as usize, number);
        }
    }

    // Formatting

    #[test]
    fn json_is_laid_out_in_the_files_own_key_order() {
        let pretty = pretty_json(r#"{"zebra":1,"apple":{"b":[1,2],"a":[]},"mango":"x, y: {z}"}"#).unwrap();
        assert_eq!(pretty, "{\n  \"zebra\": 1,\n  \"apple\": {\n    \"b\": [\n      1,\n      2\n    ],\n    \"a\": []\n  },\n  \"mango\": \"x, y: {z}\"\n}");
        let keys: Vec<usize> = ["zebra", "apple", "mango"].iter().map(|key| pretty.find(key).unwrap()).collect();
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn json_keeps_repeated_keys_and_the_digits_of_numbers() {
        let pretty = pretty_json(r#"{"a":1,"a":2,"big":12345678901234567890,"e":1E400}"#).unwrap();
        assert!(pretty.contains("12345678901234567890") && pretty.contains("1E400"));
        assert_eq!(pretty.matches("\"a\"").count(), 2);
    }

    #[test]
    fn json_with_escaped_quotes_in_a_string_is_not_broken() {
        let pretty = pretty_json(r#"{"q":"say \"hi\", {ok}\\","n":null}"#).unwrap();
        assert!(pretty.contains(r#""say \"hi\", {ok}\\""#));
        assert!(serde_json::from_str::<serde_json::Value>(&pretty).is_ok());
    }

    #[test]
    fn text_that_is_not_json_or_is_laid_out_already_gets_no_format_offer() {
        assert_eq!(pretty_json("{\"a\": "), None);
        assert_eq!(pretty_json("{\n  \"a\": 1\n}"), None);
    }

    #[test]
    fn a_minified_json_file_offers_the_format_and_shows_it_when_asked() {
        let text = r#"{"b":1,"a":[true,null]}"#;
        let asked = |format: bool| preview_bytes(Path::new("x.json"), text.as_bytes(), text.len() as u64, &Options { format, ..Options::default() },
                                                 Duration::from_secs(5)).unwrap();
        let plain = asked(false);
        assert_eq!((plain.can_format, plain.formatted, plain.total_lines), (Some("json"), false, 1));
        let pretty = asked(true);
        assert_eq!((pretty.formatted, pretty.total_lines > 1), (true, true));
    }

    #[test]
    fn minified_css_is_laid_out_without_breaking_strings_comments_or_urls() {
        let css = "a{color:red;background:url(data:image/png;base64,AAA=)}/* x;{y} */.b>.c:hover{content:\"a;b{c}\";margin:0 1px}@media (min-width:1px){.d{top:0}}";
        let pretty = pretty_css(css).unwrap();
        assert!(pretty.contains("url(data:image/png;base64,AAA=)"), "{pretty}");
        assert!(pretty.contains("content: \"a;b{c}\";"), "{pretty}");
        assert!(pretty.contains("/* x;{y} */"), "{pretty}");
        assert!(pretty.contains("\n  color: red;\n"), "{pretty}");
        assert!(pretty.contains("@media (min-width:1px) {\n  .d {\n    top: 0\n  }\n}"), "{pretty}");
    }

    #[test]
    fn ordinary_css_gets_no_format_offer() {
        let text = "a {\n  color: red;\n}\n";
        assert_eq!(preview_of("a.css", text).can_format, None);
        let minified = format!("a{{color:red}}{}", ".b{top:0}".repeat(60));
        assert_eq!(preview_of("a.css", &minified).can_format, Some("css"));
    }

    // Markdown

    fn tree(source: &str) -> String {
        serde_json::to_string(&markdown_tree(source).unwrap()).unwrap()
    }

    #[test]
    fn markdown_becomes_a_tree_of_allowed_nodes() {
        let json = tree("# Title\n\nSome **bold** and `code`.\n\n- one\n- [x] two\n\n```rust\nfn x() {}\n```\n");
        assert!(json.contains(r#"{"t":"h","c":["Title"],"n":1}"#), "{json}");
        assert!(json.contains(r#"{"t":"strong","c":["bold"]}"#), "{json}");
        assert!(json.contains(r#"{"t":"pre","c":["fn x() {}\n"],"lang":"rust"}"#), "{json}");
        assert!(json.contains(r#""checked":true"#), "{json}");
    }

    #[test]
    fn raw_html_in_markdown_is_text_never_markup() {
        let json = tree("<script>alert(1)</script>\n\nhello <img src=x onerror=alert(1)> there\n");
        assert!(json.contains("<script>alert(1)</script>"));
        assert!(json.contains(r#"{"t":"html","c":["<img src=x onerror=alert(1)>"]}"#), "{json}");
        // No node of any other kind carries it.
        assert!(!json.contains(r#""t":"script""#) && !json.contains(r#""t":"img""#));
    }

    #[test]
    fn a_javascript_link_is_shown_but_has_no_address_to_follow() {
        let json = tree("[click](javascript:alert(1)) [ok](https://example.com/a) [mail](mailto:a@b.c) [rel](./other.md) [data](data:text/html,x) [JS](JaVaScRiPt:1)\n");
        assert!(!json.contains(r#""href":"javascript"#) && !json.contains(r#""href":"data"#) && !json.contains(r#""href":"./other"#));
        assert!(json.contains(r#""href":"https://example.com/a""#) && json.contains(r#""href":"mailto:a@b.c""#));
        assert_eq!(json.matches("\"href\"").count(), 2, "{json}");
        assert!(json.contains(r#""title":"javascript:alert(1)""#), "{json}");
    }

    #[test]
    fn only_http_https_and_mailto_addresses_are_followable() {
        for bad in ["javascript:alert(1)", " javascript:alert(1)", "\tjavascript:1", "JAVASCRIPT:1", "data:text/html,x", "file:///etc/passwd",
                    "vbscript:x", "//evil.com", "./a.md", "a.md", "http://a b", "https://a\nb", "x-bbedit://open", ""] {
            assert_eq!(safe_href(bad), None, "{bad:?}");
        }
        for good in ["http://a.b", "https://a.b/c?d=e#f", "HTTPS://A.B", "mailto:me@a.b"] {
            assert_eq!(safe_href(good).as_deref(), Some(good));
        }
    }

    #[test]
    fn an_image_in_markdown_has_no_address_in_the_tree() {
        let json = tree("![a cat](http://tracker.example/cat.png \"title\")\n");
        assert!(!json.contains("tracker.example"), "{json}");
        assert!(json.contains(r#""t":"img""#) && json.contains("a cat"));
    }

    #[test]
    fn markdown_tables_have_header_cells() {
        let json = tree("| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(json.contains(r#""t":"thead""#) && json.contains(r#""t":"th""#) && json.contains(r#""t":"td""#), "{json}");
    }

    #[test]
    fn deeply_nested_markdown_does_not_nest_the_tree_without_end() {
        let source = (0..200).map(|depth| format!("{}- item\n", "  ".repeat(depth))).collect::<String>();
        let json = tree(&source);
        assert!(json.matches("\"t\":\"ul\"").count() <= MAX_MARKDOWN_DEPTH, "too deep");
    }

    #[test]
    fn a_markdown_file_has_a_tree_and_source_lines_and_a_cs_file_has_no_tree() {
        let md = preview_of("README.md", "# Hi\n");
        assert!(md.markdown.is_some());
        assert_eq!(md.lines.len(), 1);
        assert!(preview_of("a.cs", "class A {}\n").markdown.is_none());
        assert!(preview_of("page.html", "<script>x</script>\n").markdown.is_none());
    }

    #[test]
    fn an_html_file_is_highlighted_source() {
        let preview = preview_of("page.html", "<p class=\"a\">x</p>\n");
        assert_eq!(preview.language, "HTML");
        assert_eq!(preview.lines[0].text(), "<p class=\"a\">x</p>");
    }

    #[test]
    fn the_preview_serializes_compactly() {
        let preview = preview_of("a.txt", "plain\n");
        let json = serde_json::to_string(&preview).unwrap();
        assert_eq!(json, r#"{"language":"Plain text","lines":["plain"],"first":1,"total_lines":1,"truncated":false,"highlighted":true,"encoding":"utf-8","formatted":false}"#);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_file_opened_somewhere_outside_the_chosen_folders_is_refused_after_the_open() {
        let root = temp("opened").canonicalize().unwrap();
        let elsewhere = temp("elsewhere").canonicalize().unwrap();
        std::fs::write(root.join("a.txt"), "hello\n").unwrap();
        assert!(read_some(&root.join("a.txt"), std::slice::from_ref(&root)).is_ok());
        assert_eq!(read_some(&root.join("a.txt"), &[elsewhere]).unwrap_err(), PreviewError::Outside);
    }

    // Formatting, bounded

    #[test]
    fn css_of_open_braces_does_not_grow_with_the_square_of_its_length() {
        let css = "a{".repeat(16_000);
        let started = Instant::now();
        let out = pretty_css(&css);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(out.is_none_or(|text| text.len() <= css.len() * 4), "output past 4 times the input");
    }

    #[test]
    fn deeply_nested_json_is_not_laid_out_into_gigabytes() {
        let json = format!("{}{}", "[".repeat(100), "]".repeat(100));
        let out = pretty_json(&json);
        assert!(out.is_none_or(|text| text.len() <= json.len() * 4 && text.lines().all(|line| line.len() - line.trim_start().len() <= 2 * MAX_INDENT)));
    }

    #[test]
    fn the_indent_stops_at_thirty_two_levels() {
        let css = format!("{}color:red;{}", "a{".repeat(40), "}".repeat(40));
        let out = pretty_css(&css).unwrap_or_default();
        assert!(out.lines().all(|line| line.len() - line.trim_start().len() <= 2 * MAX_INDENT), "{out}");
    }

    #[test]
    fn nothing_is_laid_out_unless_asked_and_the_button_is_still_offered() {
        let text = "{\"a\":[1,2,3],\"b\":{\"c\":null}}";
        let plain = preview_of("a.json", text);
        assert_eq!((plain.formatted, plain.can_format, plain.total_lines), (false, Some("json"), 1));
        let asked = preview_bytes(Path::new("a.json"), text.as_bytes(), text.len() as u64, &Options { format: true, ..Options::default() }, HIGHLIGHT_BUDGET).unwrap();
        assert!(asked.formatted && asked.total_lines > 1);
        let css = "a{color:red}".repeat(40);
        assert_eq!(preview_of("m.css", &css).can_format, Some("css"));
        assert!(!preview_of("m.css", &css).formatted);
    }

    // What search never reads

    fn p(text: &str) -> PathBuf {
        PathBuf::from(text)
    }

    #[test]
    fn hidden_and_developer_folders_below_a_chosen_folder_are_kept_out() {
        let roots = [p("/Users/me/Documents")];
        for path in ["/Users/me/Documents/.ssh/notes.txt", "/Users/me/Documents/a/.git/config", "/Users/me/Documents/web/node_modules/x/readme.md",
                     "/Users/me/Documents/Pods/a.md", "/Users/me/Documents/b.noindex/c.txt"] {
            assert!(kept_out(&p(path), &roots, &[]), "{path}");
        }
        for path in ["/Users/me/Documents/a/notes.txt", "/Users/me/Documents/.hidden-file.txt", "/Users/me/Documents/my.noindexed/c.txt"] {
            assert!(!kept_out(&p(path), &roots, &[]), "{path}");
        }
    }

    #[test]
    fn a_chosen_folder_that_is_itself_hidden_is_read() {
        assert!(!kept_out(&p("/Users/me/.config/notes/a.md"), &[p("/Users/me/.config/notes")], &[]));
    }

    #[test]
    fn key_and_password_files_are_kept_out_wherever_they_are() {
        let roots = [p("/r")];
        for name in ["id_rsa", "ID_ED25519.pub", ".env", ".env.local", "server.pem", "a.KEY", "cert.p12", "secrets.txt", "credentials.json", ".npmrc", "x.kdbx"] {
            assert!(kept_out(&p(&format!("/r/a/{name}")), &roots, &[]), "{name}");
        }
        for name in ["readme.md", "keyboard.md", "environment.txt", "a.rs"] {
            assert!(!kept_out(&p(&format!("/r/a/{name}")), &roots, &[]), "{name}");
        }
    }

    #[test]
    fn folders_the_person_left_out_are_kept_out_and_a_chosen_folder_inside_one_is_read_whole() {
        let roots = [p("/r"), p("/r/left/inside")];
        let skipped = [p("/r/left")];
        assert!(kept_out(&p("/r/left/a.txt"), &roots, &skipped));
        assert!(!kept_out(&p("/r/other/a.txt"), &roots, &skipped));
    }

    #[test]
    fn read_for_preview_refuses_what_search_would_skip() {
        let root = temp("keptout").canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::create_dir_all(root.join("left")).unwrap();
        for file in [".hidden/a.txt", "left/b.txt", "id_rsa", "c.txt"] {
            std::fs::write(root.join(file), "hello\n").unwrap();
        }
        let ask = |file: &str| read_for_preview(&root.join(file).display().to_string(), std::slice::from_ref(&root), &[root.join("left")]);
        for file in [".hidden/a.txt", "left/b.txt", "id_rsa"] {
            assert!(matches!(ask(file), Err(PreviewError::KeptOut)), "{file}");
        }
        assert!(ask("c.txt").is_ok());
    }

    // The hang

    const HANG_JS: &str = "function f(x) {\n  return x /* why\n  */ + 1;\n}\n";

    /// The preview of `text` as `name`, or None when it doesn't come back in `wait` (the thread is left behind).
    fn comes_back(name: &'static str, text: &'static str, wait: Duration) -> Option<Preview> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(preview_of(name, text));
        });
        receiver.recv_timeout(wait).ok()
    }

    #[test]
    fn a_javascript_file_with_a_comment_over_two_lines_comes_back() {
        for name in ["a.js", "a.jsx", "a.mjs", "a.cjs"] {
            let preview = comes_back(name, HANG_JS, Duration::from_secs(5)).unwrap_or_else(|| panic!("{name} never came back"));
            assert_eq!(preview.lines.iter().map(Line::text).collect::<Vec<_>>(), split_lines(HANG_JS));
        }
    }

    /// `cargo test --release preview::tests::fuzz_every_syntax -- --ignored --nocapture`: every syntax in the set is fed
    /// random cuts and splices of small samples (comments, strings, quotes, brackets, heredocs, tags), `ROUNDS` times each,
    /// and one that doesn't come back within a second is listed. A hung round can't be stopped, so its thread is left
    /// spinning; the listing is what this is for. Written 2026-12-11 after `x /* a` + `*/` hung the JavaScript syntax.
    #[test]
    #[ignore = "a fuzz run of minutes; run by hand in release"]
    fn fuzz_every_syntax() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::Arc;
        const SNIPPETS: &[&str] = &[
            "function f(x) {\n  return x /* why\n  */ + 1;\n}\n",
            "int main() {\n  /* a\n b */ return 0; // c\n}\n",
            "# comment\nx = \"a\\\"b\" + 'c'\nif x:\n    pass\n",
            "<div class=\"a\" id='b'>\n<!-- c\n -->\n<script>var a = 1; /* x */</script></div>\n",
            "{\"a\": [1, 2, {\"b\": null}], \"c\": \"d\\n\"}\n",
            "a { color: red; /* c */ } @media (x) { b { top: 0 } }\n",
            "cat <<EOF\nhello $x `date` $(ls)\nEOF\necho \"a\" 'b' # c\n",
            "SELECT a, 'b' FROM t -- c\n/* d */ WHERE x = \"e\";\n",
            "fn main() { let s = r#\"a\"#; /* x /* nested */ y */ 'a'; \"b\\\"\"; }\n",
            "public class A { string s = @\"a \"\"b\"; char c = '\\''; /// <summary>x</summary>\n}\n",
            "def f(a, b=\"\"\"doc\nstring\"\"\"):\n    return a  # c\n",
            "[section]\nkey = \"v\"\nlist = [1, 2]\n# c\n",
            "<?php echo \"a $b\"; /* c */ // d\n?>\n<p>x</p>\n",
            "`template ${a + `inner ${b}`} text`;\nvar r = /ab+c/gi.test(s);\n",
            "---\nkey: value\nlist:\n  - a\n  - \"b\"\n# c\n",
            "\\begin{document}\n% c\n$x^2$ \\textbf{a}\n\\end{document}\n",
            "(defun f (x) \"doc\" ; c\n  #| block |# (+ x 1))\n",
            "<?xml version=\"1.0\"?>\n<a b=\"c\"><![CDATA[ x ]]><!-- y --></a>\n",
            "use strict; my $x = \"a\"; # c\n=pod\ntext\n=cut\nprint <<\"END\";\nx\nEND\n",
            "'''\nmulti\n''' \"\"\"x\"\"\" /* */ // # -- <!-- -->\n",
        ];
        const ROUNDS: u64 = 3_000;
        let set = syntaxes();
        let names: Vec<String> = set.syntaxes().iter().map(|syntax| syntax.name.clone()).collect();
        let queue = Arc::new(Mutex::new(names.clone()));
        let hung = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let (queue, hung) = (queue.clone(), hung.clone());
            workers.push(std::thread::spawn(move || loop {
                let Some(name) = queue.lock().unwrap().pop() else { return };
                let progress = Arc::new(AtomicU64::new(0));
                let sample = Arc::new(Mutex::new(String::new()));
                let done = Arc::new(AtomicBool::new(false));
                let (p, smp, d, nm) = (progress.clone(), sample.clone(), done.clone(), name.clone());
                std::thread::spawn(move || {
                    let set = syntaxes();
                    let Some(syntax) = set.find_syntax_by_name(&nm) else { return };
                    let mut seed = nm.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |a, b| a.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x2545_F491_4F6C_DD1D) | 1;
                    let mut next = move || {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed
                    };
                    for round in 0..ROUNDS {
                        let mut text = String::new();
                        for _ in 0..1 + next() % 3 {
                            let snippet = SNIPPETS[(next() as usize) % SNIPPETS.len()];
                            let chars: Vec<usize> = snippet.char_indices().map(|(at, _)| at).chain([snippet.len()]).collect();
                            let (a, b) = (chars[(next() as usize) % chars.len()], chars[(next() as usize) % chars.len()]);
                            text.push_str(&snippet[a.min(b)..a.max(b)]);
                        }
                        *smp.lock().unwrap() = text.clone();
                        p.store(round, Ordering::SeqCst);
                        let mut state = ParseState::new(syntax);
                        for line in text.split_inclusive('\n') {
                            let _ = state.parse_line(line, set);
                        }
                    }
                    d.store(true, Ordering::SeqCst);
                });
                let (mut last, mut since) = (u64::MAX, Instant::now());
                while !done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(20));
                    let now = progress.load(Ordering::SeqCst);
                    if now != last {
                        (last, since) = (now, Instant::now());
                    } else if since.elapsed() > Duration::from_secs(1) {
                        hung.lock().unwrap().push((name.clone(), sample.lock().unwrap().clone()));
                        break;
                    }
                }
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        let hung = hung.lock().unwrap();
        println!("syntaxes fuzzed: {}, hung: {}", names.len(), hung.len());
        for (name, sample) in hung.iter() {
            println!("HUNG {name}: {sample:?}");
        }
    }

    // The coloring's own checks

    #[test]
    fn the_coloring_asks_whether_to_stop_at_least_every_fifty_lines() {
        let text = CSHARP.repeat(40);
        let lines = split_lines(&text);
        let asked = std::cell::Cell::new(0usize);
        let cancel = || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        };
        let set = syntaxes();
        let syntax = syntax_for(set, Path::new("a.cs"), "").unwrap();
        let stop = Stop { deadline: Instant::now() + Duration::from_secs(60), cancel: &cancel };
        assert_eq!(highlight(set, syntax, &lines, 0, lines.len(), &stop).unwrap_err(), PreviewError::Cancelled);
        // Asked at lines 0, 50 and 100: it stopped by the third question, 100 lines in.
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_razor_coloring_is_cancelled_too() {
        let text = razor::SAMPLE.repeat(30);
        let preview = preview_bytes_with(Path::new("a.cshtml"), text.as_bytes(), text.len() as u64, &Options::default(), Duration::from_secs(60), &|| true);
        assert_eq!(preview.unwrap_err(), PreviewError::Cancelled);
    }

    #[test]
    fn a_file_the_first_budget_cannot_finish_is_finished_by_the_second() {
        let text = CSHARP.repeat(30);
        let quick = preview_bytes(Path::new("a.cs"), text.as_bytes(), text.len() as u64, &Options::default(), Duration::ZERO).unwrap();
        let full = preview_bytes(Path::new("a.cs"), text.as_bytes(), text.len() as u64, &Options::default(), Duration::from_secs(60)).unwrap();
        assert!(!quick.highlighted && full.highlighted);
        assert_eq!((quick.first, quick.total_lines, quick.lines.len()), (full.first, full.total_lines, full.lines.len()));
        assert!(quick.lines.iter().zip(&full.lines).all(|(a, b)| a.text() == b.text()));
        assert!(full.lines.iter().any(|line| matches!(line, Line::Tokens(_))));
    }

    // Razor

    #[test]
    fn razor_is_shown_as_razor_with_every_character_of_the_source() {
        for name in ["Page.cshtml", "Widget.razor"] {
            let preview = preview_of(name, razor::SAMPLE);
            assert_eq!(preview.language, "Razor");
            let source = split_lines(razor::SAMPLE);
            assert_eq!(preview.lines.len(), source.len());
            for (sent, line) in preview.lines.iter().zip(&source) {
                assert_eq!(&sent.text(), line);
            }
        }
    }

    #[test]
    fn razor_colors_markup_as_html_code_as_csharp_and_the_at_words_as_keywords_and_variables() {
        let preview = preview_of("Page.cshtml", razor::SAMPLE);
        let class_in = |line_starting: &str, word: &str| {
            let line = preview.lines.iter().find(|line| line.text().trim_start().starts_with(line_starting)).unwrap_or_else(|| panic!("no line {line_starting}"));
            let Line::Tokens(tokens) = line else { panic!("{line_starting} is plain") };
            tokens.iter().find(|(_, text)| text.trim() == word).map(|(class, _)| *class)
        };
        assert_eq!(class_in("@model", "@model"), Some(Class::Keyword as u8));
        assert_eq!(class_in("@foreach", "@foreach"), Some(Class::Keyword as u8));
        assert_eq!(class_in("@if", "@if"), Some(Class::Keyword as u8));
        assert_eq!(class_in("@code", "@code"), Some(Class::Keyword as u8));
        // C# inside @{ … }
        assert_eq!(class_in("var total", "var"), Some(Class::Keyword as u8));
        assert_eq!(class_in("var label", "\"Total {\""), Some(Class::String as u8));
        assert_eq!(class_in("var total", "// \"not a brace }\""), Some(Class::Comment as u8));
        // C# inside @code { … }
        assert_eq!(class_in("private string verbatim", "private"), Some(Class::Keyword as u8));
        // Markup is HTML: a tag, and an expression a variable.
        let heading = preview.lines.iter().find(|line| line.text().starts_with("<h1")).unwrap();
        let Line::Tokens(tokens) = heading else { panic!("markup is plain") };
        assert!(tokens.iter().any(|(class, text)| *class == Class::Tag as u8 && text.contains("h1")), "{tokens:?}");
        assert!(tokens.iter().any(|(class, text)| *class == Class::Variable as u8 && text.contains("@Model.Title")), "{tokens:?}");
        // A comment is a comment, an address and @@ are markup.
        let comment = preview.lines.iter().find(|line| line.text().starts_with("@* the header")).unwrap();
        assert!(matches!(comment, Line::Tokens(tokens) if tokens.iter().all(|(class, _)| *class == Class::Comment as u8)));
    }

    #[test]
    fn every_random_cut_of_a_razor_page_keeps_its_text() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let offsets: Vec<usize> = razor::SAMPLE.char_indices().map(|(at, _)| at).chain([razor::SAMPLE.len()]).collect();
        for _ in 0..150 {
            let (a, b) = (offsets[(next() as usize) % offsets.len()], offsets[(next() as usize) % offsets.len()]);
            let text = &razor::SAMPLE[a.min(b)..a.max(b)];
            let preview = preview_of("Cut.cshtml", text);
            let source = split_lines(text);
            assert_eq!(preview.lines.iter().map(Line::text).collect::<Vec<_>>(), source, "cut {a}..{b}: {text:?}");
        }
    }

    #[test]
    fn an_unclosed_razor_block_loses_no_text() {
        let text = "<p>hi</p>\n@code {\n    void M() {\n        if (x) {\n    }\n// never closed\n";
        let preview = preview_of("a.razor", text);
        assert_eq!(preview.lines.iter().map(Line::text).collect::<Vec<_>>(), split_lines(text));
    }

    #[test]
    fn crlf_and_a_long_line_do_not_break_razor() {
        let text = format!("@{{\r\n var x = 1;\r\n}}\r\n<p>{}</p>\r\n", "a".repeat(MAX_LINE_CHARS + 10));
        let preview = preview_of("a.cshtml", &text);
        assert_eq!(preview.lines.len(), 4);
        assert!(matches!(&preview.lines[3], Line::Tokens(tokens) if tokens.last().unwrap().0 == Class::Cut as u8));
    }

    // Code in Markdown

    #[test]
    fn a_markdown_code_block_with_a_known_language_is_colored() {
        let preview = preview_of("a.md", "# T\n\n```csharp\npublic class A { }\n```\n\n```nonsense\nfoo\n```\n\n```\nplain\n```\n");
        let json = serde_json::to_string(&preview.markdown.unwrap()).unwrap();
        assert!(json.contains(r#"[1,"public"]"#), "{json}");
        assert!(json.contains(r#"{"t":"pre","c":["foo\n"],"lang":"nonsense"}"#), "{json}");
        assert!(json.contains(r#"{"t":"pre","c":["plain\n"]}"#), "{json}");
    }

    #[test]
    fn markdown_code_that_runs_out_of_time_stays_plain_and_says_the_colors_stopped() {
        let text = "```csharp\npublic class A { }\n```\n";
        let preview = preview_bytes(Path::new("a.md"), text.as_bytes(), text.len() as u64, &Options::default(), Duration::ZERO).unwrap();
        assert!(!preview.highlighted);
        assert!(!serde_json::to_string(&preview.markdown.unwrap()).unwrap().contains("[1,"));
    }

    #[test]
    fn the_colored_blocks_text_adds_up_to_the_code() {
        let code = "int a = 1; // x\n\"s\"\nlast";
        let set = syntaxes();
        let stop = Stop { deadline: Instant::now() + Duration::from_secs(5), cancel: &|| false };
        let tokens = color_block(set, "cs", code, &stop).unwrap();
        assert_eq!(tokens.iter().map(|(_, text)| text.as_str()).collect::<String>(), code);
    }

    /// `cargo test --release preview::tests::measure_footprint -- --ignored --nocapture`: the process's "physical footprint"
    /// (what Activity Monitor calls Memory) before the syntaxes are loaded and after a preview of a 2,600-line file.
    #[test]
    #[ignore]
    fn measure_footprint() {
        fn footprint() -> String {
            let out = std::process::Command::new("/usr/bin/footprint").args(["-p", &std::process::id().to_string()]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().find(|line| line.contains("Footprint:")).unwrap_or("?").trim().to_string()
        }
        let big = CSHARP.repeat(200);
        println!("before          : {}", footprint());
        let started = Instant::now();
        let preview = preview_of_with("Big.cs", &big, Duration::from_secs(60));
        println!("after first use : {}  ({} lines in {:?})", footprint(), preview.total_lines, started.elapsed());
    }

    fn preview_of_with(name: &str, text: &str, budget: Duration) -> Preview {
        preview_bytes(Path::new(name), text.as_bytes(), text.len() as u64, &Options::default(), budget).unwrap()
    }

    /// Writes `.dev/preview-demo/data.js`: the real output of `preview_file` for the demo's samples, with and without
    /// formatting, for the static page that draws them with the real page code. Run by hand:
    /// `cargo test preview::tests::write_demo_data -- --ignored`.
    #[test]
    #[ignore = "writes the demo's data under .dev/; run by hand"]
    fn write_demo_data() {
        let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.dev/preview-demo");
        let samples = demo.join("samples").canonicalize().unwrap();
        let mut data = serde_json::Map::new();
        // The first reply (the real 150 ms budget) and the page's follow-up (the 2 s one), each as the shell sends it. The key
        // is "false" or "true" for Format, then ":full" for the follow-up.
        for name in ["OrderService.cs", "BigService.cs", "Order.cshtml", "README.md", "package.json"] {
            let path = samples.join(name).display().to_string();
            let read = read_for_preview(&path, std::slice::from_ref(&samples), &[]).unwrap();
            let mut all = serde_json::Map::new();
            for format in [false, true] {
                for (full, budget) in [(false, HIGHLIGHT_BUDGET), (true, FULL_BUDGET)] {
                    let options = Options { around: Some(37), format };
                    let preview = compute(&read.real, read.text.clone(), &read.encoding, read.truncated, &options, budget, &|| false).unwrap();
                    all.insert(format!("{format}{}", if full { ":full" } else { "" }), serde_json::to_value(&preview).unwrap());
                }
            }
            data.insert(name.to_string(), serde_json::Value::Object(all));
        }
        // A file that stopped the coloring process: what the shell sends after killing it, the same for both requests.
        let path = samples.join("Hang.html").display().to_string();
        let read = read_for_preview(&path, std::slice::from_ref(&samples), &[]).unwrap();
        let plain = serde_json::to_value(plain_preview(&read.real, &read.text, &read.encoding, read.truncated, &Options::default())).unwrap();
        let both: serde_json::Map<String, serde_json::Value> =
            ["false", "false:full", "true", "true:full"].iter().map(|key| (key.to_string(), plain.clone())).collect();
        data.insert("Hang.html".to_string(), serde_json::Value::Object(both));
        let text = format!("// Written by preview.rs's write_demo_data test: the shell's real replies.\nwindow.DEMO_DATA = {};\n",
                           serde_json::to_string(&data).unwrap());
        std::fs::write(demo.join("data.js"), text).unwrap();
    }

    /// What loading the syntaxes costs, and how long a 3,000-line C# file takes in a release build. Run by hand:
    /// `cargo test --release preview::tests::measure -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement; run by hand in release"]
    fn measure_memory_and_time() {
        fn rss_kb() -> u64 {
            let output = std::process::Command::new("/bin/ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
            String::from_utf8_lossy(&output.stdout).trim().parse().unwrap_or(0)
        }
        let before = rss_kb();
        let started = Instant::now();
        let set = syntaxes();
        let loaded = started.elapsed();
        let after_load = rss_kb();
        let method = "    public decimal Total(IEnumerable<Line> lines, string currency)\n    {\n        // sum the lines\n        var total = 0m;\n        foreach (var line in lines)\n        {\n            if (line.Currency != currency) throw new InvalidOperationException(\"mixed currencies: \" + line.Currency);\n            total += line.Price * line.Quantity; /* exact */\n        }\n        return Math.Round(total, 2);\n    }\n\n";
        let text = format!("using System;\nnamespace Shop\n{{\n{}}}\n", method.repeat(3_000 / 12));
        let lines = split_lines(&text);
        let syntax = syntax_for(set, Path::new("a.cs"), "").unwrap();
        let run = || {
            let started = Instant::now();
            let (sent, finished) = highlight(set, syntax, &lines, 0, lines.len(), &Stop { deadline: Instant::now() + Duration::from_secs(60), cancel: &|| false }).unwrap();
            (started.elapsed(), sent.len(), finished)
        };
        let parse_only = || {
            let started = Instant::now();
            let mut state = ParseState::new(syntax);
            for line in &lines {
                let _ = state.parse_line(&format!("{line}\n"), set);
            }
            started.elapsed()
        };
        println!("parsing alone: {:?} then {:?}", parse_only(), parse_only());
        let (cold, sent, finished) = run();
        let after_cold = rss_kb();
        let (warm, _, _) = run();
        let (warm_again, _, _) = run();
        println!("syntax set loaded in {loaded:?}; resident {before} KB -> {after_load} KB (+{} KB)", after_load.saturating_sub(before));
        println!("{} lines of C#: first run {cold:?} (finished: {finished}, sent {sent}), then {warm:?} and {warm_again:?}", lines.len());
        println!("resident after the first run {after_cold} KB (+{} KB over the start), after three {} KB", after_cold.saturating_sub(before), rss_kb());
    }
}
