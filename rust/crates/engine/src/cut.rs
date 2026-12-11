//! Cutting a file into stretches: `CodeExtractor` of the Swift engine, bugs included.
//!
//! Swift notions reproduced (see `swift`): lengths are `String.count`, in characters, not bytes (`"\r\n"` is one, a
//! family emoji is one, `e` + accent is one); `lines` splits at `"\n"` and `"\r\n"` but not at a lone `"\r"`;
//! `prefix(n)` and `text.contains(...)` go by character; `hasSuffix("\n")` is false for text that ends in `"\r\n"`, so a
//! CRLF file counts one more line than it has; the text of a file is UTF-8 with a Latin-1 fallback, and a leading byte
//! order mark disappears.

use crate::kinds;
use crate::swift::{self, path};
use serde_json::Value;

/// A stretch of a file: its text, and its first and last lines (or cells), from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    /// The stretch.
    pub text: String,
    /// Its first line (cell), from 1.
    pub first: usize,
    /// Its last line (cell).
    pub last: usize,
}

/// A file read for the code index (`CodeExtractor.File`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Its stretches.
    pub pieces: Vec<Piece>,
    /// For the model, the file's title: its path in its repo.
    pub title: String,
    /// The repo (or code project) it's in, if any.
    pub repo: Option<String>,
    /// How many lines the file has, as the original counts them.
    pub lines: usize,
    /// A notebook's cells; `None` for anything else.
    pub cells: Option<usize>,
}

/// Why a file is not read, with the words the Swift engine shows (`ExtractError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractError {
    /// Left out on purpose.
    LeftOut(String),
    /// Could not be read.
    Unreadable(String),
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LeftOut(why) => f.write_str(why),
            Self::Unreadable(why) => write!(f, "unreadable: {why}"),
        }
    }
}

impl std::error::Error for ExtractError {}

/// The settings that shape the cut (`IndexOptions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Characters a stretch holds at most.
    pub code_stretch: usize,
    /// A bigger source file was made by a program.
    pub max_code_bytes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            code_stretch: 1800,
            max_code_bytes: 1 << 20,
        }
    }
}

/// The model reads 2,048 tokens of an input at most; a single line longer than this is cut here.
pub const LONGEST_PIECE: usize = 4000;

/// Lines that close a block (shell, Ruby, Lua, Objective-C, the C preprocessor).
const CLOSERS: &[&str] = &[
    "end", "fi", "done", "esac", "@end", "#endif", "end;", "end)",
];

/// What `CodeExtractor.read` does with the bytes of a file at `path` (its text, cut). `home` is the person's home
/// folder, where the search for a repo stops (`FileManager.homeDirectoryForCurrentUser`).
pub fn read(path: &str, data: &[u8], options: &Options, home: &str) -> Result<File, ExtractError> {
    let (repo, title) = place_of(path, home);
    let ext = kinds::extension_of(path);
    if ext == "ipynb" {
        let cells_text = notebook_cells(data)?;
        let text = cells_text.join("\n");
        // As for any code: more than this was written by a program (data pasted into a cell).
        if text.len() > options.max_code_bytes {
            return Err(ExtractError::LeftOut(format!(
                "cells over {} MB",
                options.max_code_bytes >> 20
            )));
        }
        check(&text, true)?;
        return Ok(File {
            pieces: cells(&cells_text, options.code_stretch),
            title,
            repo,
            lines: line_count(&text),
            cells: Some(cells_text.len()),
        });
    }
    let text = decode(data)?;
    check(&text, kinds::is_source_extension(&ext))?;
    Ok(File {
        pieces: lines(&text, options.code_stretch),
        title,
        repo,
        lines: line_count(&text),
        cells: None,
    })
}

/// The bytes of a file as text: `data.prefix(8000).contains(0)` is not text; UTF-8, else Latin-1 (every byte is the
/// scalar of the same value). A byte order mark at the start is dropped, as `String(data:encoding:)` drops it.
pub fn decode(data: &[u8]) -> Result<String, ExtractError> {
    if data[..data.len().min(8000)].contains(&0) {
        return Err(ExtractError::LeftOut("not text".into()));
    }
    Ok(match std::str::from_utf8(data) {
        Ok(text) => text.strip_prefix('\u{FEFF}').unwrap_or(text).to_owned(),
        Err(_) => data.iter().map(|&b| char::from(b)).collect(),
    })
}

/// Code that's no use to read: it holds a private key, or (`source`: code, not a repo's notes) a program wrote it or
/// it's minified.
pub fn check(text: &str, source: bool) -> Result<(), ExtractError> {
    if swift::contains(text, "PRIVATE KEY-----") {
        return Err(ExtractError::LeftOut("holds a private key".into()));
    }
    if !source {
        return Ok(());
    }
    let top = swift::prefix(text, 1000);
    for mark in [
        "DO NOT EDIT",
        "@generated",
        "Code generated by",
        "Autogenerated by",
        "Generated by the protocol",
    ] {
        if swift::contains(top, mark) {
            return Err(ExtractError::LeftOut(format!(
                "made by a program (\u{201C}{mark}\u{201D})"
            )));
        }
    }
    // Minified: few lines, and long ones (a bundle can be one line of 100,000 characters).
    let lines = line_count(text).max(1);
    let characters = swift::count(text);
    if characters / lines > 300 && has_long_line(text, 3000) {
        return Err(ExtractError::LeftOut(format!(
            "minified ({} characters a line)",
            characters / lines
        )));
    }
    Ok(())
}

/// `text.split(separator: "\n").contains { $0.count > limit }`: the pieces between Characters equal to `"\n"`, so a
/// `"\r\n"` does not end one.
fn has_long_line(text: &str, limit: usize) -> bool {
    let mut start = 0;
    let bytes = text.as_bytes();
    for (at, _) in text.match_indices('\n') {
        if at > start && bytes[at - 1] == b'\r' {
            continue;
        }
        if swift::count(&text[start..at]) > limit {
            return true;
        }
        start = at + 1;
    }
    swift::count(&text[start..]) > limit
}

/// How many lines the text has, as the original counts them: its line feeds, and one more unless the last character is
/// a line feed (a `"\r\n"` is not).
pub fn line_count(text: &str) -> usize {
    let feeds = text.bytes().filter(|&b| b == b'\n').count();
    if text.is_empty() || swift::has_suffix(text, "\n") {
        feeds
    } else {
        feeds + 1
    }
}

// MARK: Stretches of lines

fn is_blank(line: &str) -> bool {
    if line.is_ascii() {
        line.bytes().all(|b| matches!(b, 9..=13 | 32))
    } else {
        swift::graphemes(line).all(swift::is_whitespace)
    }
}

fn starts_block(line: &str) -> bool {
    let Some(first) = swift::graphemes(line).next() else {
        return false;
    };
    if swift::is_whitespace(first) {
        return false;
    }
    // A closing line belongs to the block above it.
    let trimmed = swift::trim_whitespaces(line);
    !["}", ")", "]"]
        .iter()
        .any(|c| swift::canonical_eq(first, c))
        && !swift::set_contains(CLOSERS, trimmed)
}

/// Stretches of whole lines, each at most `size` characters (a longer line is a stretch of its own). A stretch ends,
/// when it can, where the code does: before a line that starts a new block at the left margin, or after a blank line,
/// in its last 60%. One that had to stop in the middle of a block hands its last two lines on to the next, so whatever
/// spans the cut is read whole once.
pub fn lines(text: &str, size: usize) -> Vec<Piece> {
    // Swift reads "\r\n" as one character: both end a line, as they do in an editor.
    let mut ls = swift::split_lines(text);
    if ls.last().is_some_and(|l| l.is_empty()) {
        ls.pop(); // the final newline
    }
    let count = ls.len();
    let mut offsets = Vec::with_capacity(count + 1); // characters before each line (each with its newline)
    offsets.push(0usize);
    for line in &ls {
        let before = offsets[offsets.len() - 1];
        offsets.push(before + swift::count(line) + 1);
    }
    let blank: Vec<bool> = ls.iter().map(|l| is_blank(l)).collect();

    let mut pieces = Vec::new();
    let mut start = 0;
    while start < count {
        while start < count && blank[start] {
            start += 1;
        }
        if start >= count {
            break;
        }
        let mut end = start + 1; // the stretch is lines[start..end]
        while end < count && offsets[end + 1] - offsets[start] <= size {
            end += 1;
        }
        let mut natural = end >= count;
        if !natural {
            // Where the code breaks by itself, keeping at least 40% of a stretch: a new block after a blank line
            // first, then any blank line or new block.
            let floor = offsets[start] + size * 2 / 5;
            let last_break = |is_break: &dyn Fn(usize) -> bool| -> Option<usize> {
                let mut line = end;
                while line > start + 1 && offsets[line] >= floor {
                    if is_break(line) {
                        return Some(line);
                    }
                    line -= 1;
                }
                None
            };
            let cut = last_break(&|l| starts_block(ls[l]) && blank[l - 1])
                .or_else(|| last_break(&|l| blank[l - 1] || starts_block(ls[l])));
            if let Some(cut) = cut {
                end = cut;
                natural = true;
            }
        }
        let mut last = end;
        while last > start + 1 && blank[last - 1] {
            last -= 1; // blank lines at its end don't count
        }
        let mut body = ls[start..last].join("\n");
        if swift::count(&body) > LONGEST_PIECE {
            body = swift::prefix(&body, LONGEST_PIECE).to_owned();
        }
        pieces.push(Piece {
            text: body,
            first: start + 1,
            last,
        });
        start = if natural {
            end
        } else {
            end.saturating_sub(2).max(start + 1)
        };
    }
    pieces
}

/// A stretch in one line, for result lists: its first line that defines something ("def retry_with_backoff(…"), else
/// its first line of code (not a comment, an import or a closing brace).
pub fn summary(text: &str) -> String {
    const NOT_CODE: &[&str] = &[
        "//", "#", "/*", "*", "--", "\"\"\"", "import ", "from ", "#include", "using ", "package ",
        "}", ")", "@",
    ];
    let lines: Vec<&str> = swift::split_lines(text)
        .into_iter()
        .map(swift::trim_whitespaces)
        .filter(|l| !l.is_empty())
        .collect();
    let definition = lines.iter().find(|line| {
        swift::split_whitespace_characters(line)
            .iter()
            .take(4)
            .any(|w| crate::lookup::defines_something(w))
    });
    let code = lines
        .iter()
        .find(|line| !NOT_CODE.iter().any(|p| swift::has_prefix(line, p)));
    let line = definition.or(code).or(lines.first()).copied().unwrap_or("");
    if swift::count(line) > 160 {
        format!("{}…", swift::prefix(line, 160))
    } else {
        line.to_owned()
    }
}

// MARK: Notebooks

/// A JSON value in which the first of two equal keys wins, as `JSONSerialization` has it (`serde_json` keeps the last).
struct FirstWins(Value);

impl<'de> serde::Deserialize<'de> for FirstWins {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::String(v.to_owned()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(FirstWins(v)) = seq.next_element()? {
                    items.push(v);
                }
                Ok(Value::Array(items))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Value, A::Error> {
                let mut out = serde_json::Map::new();
                while let Some((k, FirstWins(v))) = map.next_entry::<String, FirstWins>()? {
                    out.entry(k).or_insert(v);
                }
                Ok(Value::Object(out))
            }
        }
        d.deserialize_any(V).map(FirstWins)
    }
}

/// The cells of a Jupyter notebook, code and notes alike, as their text. Outputs (pictures, tables, logs) aren't read.
pub fn notebook_cells(data: &[u8]) -> Result<Vec<String>, ExtractError> {
    let not_a_notebook = || ExtractError::Unreadable("not a notebook".into());
    let FirstWins(notebook): FirstWins =
        serde_json::from_slice(data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data))
            .map_err(|_| not_a_notebook())?;
    let Value::Object(notebook) = notebook else {
        return Err(not_a_notebook());
    };
    // `as? [[String: Any]]` takes the array only when every element is an object.
    let objects = |value: Option<&Value>| -> Option<Vec<serde_json::Map<String, Value>>> {
        value?
            .as_array()?
            .iter()
            .map(|v| v.as_object().cloned())
            .collect()
    };
    // nbformat 4 keeps its cells at the top; nbformat 3 inside worksheets, with code in "input".
    let cells = objects(notebook.get("cells")).or_else(|| {
        let worksheets = objects(notebook.get("worksheets"))?;
        objects(worksheets.first()?.get("cells"))
    });
    Ok(cells
        .unwrap_or_default()
        .iter()
        .map(|cell| {
            // `cell["source"] ?? cell["input"]`: a key that is there with null in it still wins.
            let source = cell.get("source").or_else(|| cell.get("input"));
            match source {
                Some(Value::Array(parts)) => {
                    let strings: Option<Vec<&str>> = parts.iter().map(Value::as_str).collect();
                    strings.map(|s| s.concat()).unwrap_or_default()
                }
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            }
        })
        .collect())
}

/// Whole cells to a stretch, up to `size` characters; a longer cell is cut into stretches of lines that all point at
/// it. Empty cells are passed over.
pub fn cells(cells: &[String], size: usize) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let (mut text, mut first, mut last) = (String::new(), 0, 0);
    let flush = |text: &mut String, first: usize, last: usize, pieces: &mut Vec<Piece>| {
        if !text.is_empty() {
            pieces.push(Piece {
                text: std::mem::take(text),
                first,
                last,
            });
        }
    };
    for (index, cell) in cells.iter().enumerate() {
        let body = swift::trim_whitespaces_and_newlines(cell);
        if body.is_empty() {
            continue;
        }
        let number = index + 1;
        let body_count = swift::count(body);
        if body_count > size {
            flush(&mut text, first, last, &mut pieces);
            pieces.extend(lines(body, size).into_iter().map(|p| Piece {
                text: p.text,
                first: number,
                last: number,
            }));
            continue;
        }
        if !text.is_empty() && swift::count(&text) + 2 + body_count > size {
            flush(&mut text, first, last, &mut pieces);
        }
        if text.is_empty() {
            first = number;
            text = body.to_owned();
        } else {
            text.push_str("\n\n");
            text.push_str(body);
        }
        last = number;
    }
    flush(&mut text, first, last, &mut pieces);
    pieces
}

// MARK: Where it is

/// The repo (or code project) `path` is in, and the file's title: its path from the repo's folder, the repo's name
/// first. Outside any: its folder's name and its own. `home` stops the search upwards.
pub fn place_of(file_path: &str, home: &str) -> (Option<String>, String) {
    let mut folder = path::deleting_last_component(file_path);
    let mut repo: Option<String> = None;
    while swift::count(&folder) > 1 && !swift::canonical_eq(&folder, home) {
        if std::path::Path::new(&format!("{folder}/.git")).exists()
            || is_project_root_folder(&folder)
        {
            repo = Some(folder);
            break;
        }
        folder = path::deleting_last_component(&folder);
    }
    if let Some(repo) = repo {
        let parent = path::deleting_last_component(&repo);
        let title = swift::drop_first(file_path, swift::count(&parent) + 1).to_owned();
        return (Some(repo), title);
    }
    let components = path::components(file_path);
    (
        None,
        components[components.len().saturating_sub(2)..].join("/"),
    )
}

/// `Rules.isProjectRoot`: the folder's names, read from disk.
fn is_project_root_folder(folder: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    let names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    kinds::is_project_root(names.iter().map(String::as_str))
}

/// "Swift", "Python", "Markdown": what a file's extension says it's written in.
pub fn language_of(file_path: &str) -> String {
    let name = path::last_component(file_path);
    let ext = swift::lowercased(path::extension(name));
    if let Some((_, language)) = LANGUAGES
        .iter()
        .find(|(key, _)| swift::canonical_eq(key, &ext))
    {
        return (*language).to_owned();
    }
    if swift::set_contains(kinds::CODE_FILE_NAMES, name) || swift::has_prefix(name, "Dockerfile") {
        return name.to_owned();
    }
    if ext.is_empty() {
        "Text".to_owned()
    } else {
        swift::uppercased(&ext)
    }
}

const LANGUAGES: &[(&str, &str)] = &[
    ("py", "Python"),
    ("pyi", "Python"),
    ("pyx", "Cython"),
    ("ipynb", "Notebook"),
    ("c", "C"),
    ("h", "C header"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("cxx", "C++"),
    ("hpp", "C++ header"),
    ("hh", "C++ header"),
    ("hxx", "C++ header"),
    ("m", "Objective-C"),
    ("mm", "Objective-C++"),
    ("swift", "Swift"),
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("mts", "TypeScript"),
    ("cts", "TypeScript"),
    ("js", "JavaScript"),
    ("jsx", "JavaScript"),
    ("mjs", "JavaScript"),
    ("cjs", "JavaScript"),
    ("go", "Go"),
    ("rs", "Rust"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("kts", "Kotlin"),
    ("scala", "Scala"),
    ("groovy", "Groovy"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("cs", "C#"),
    ("fs", "F#"),
    ("sh", "Shell"),
    ("bash", "Shell"),
    ("zsh", "Shell"),
    ("fish", "Shell"),
    ("ps1", "PowerShell"),
    ("lua", "Lua"),
    ("pl", "Perl"),
    ("pm", "Perl"),
    ("r", "R"),
    ("jl", "Julia"),
    ("dart", "Dart"),
    ("sql", "SQL"),
    ("vue", "Vue"),
    ("svelte", "Svelte"),
    ("astro", "Astro"),
    ("html", "HTML"),
    ("htm", "HTML"),
    ("css", "CSS"),
    ("scss", "SCSS"),
    ("sass", "Sass"),
    ("less", "Less"),
    ("gradle", "Gradle"),
    ("cmake", "CMake"),
    ("mk", "Makefile"),
    ("proto", "Protocol Buffers"),
    ("graphql", "GraphQL"),
    ("gql", "GraphQL"),
    ("tf", "Terraform"),
    ("hcl", "HCL"),
    ("nix", "Nix"),
    ("zig", "Zig"),
    ("hs", "Haskell"),
    ("ex", "Elixir"),
    ("exs", "Elixir"),
    ("erl", "Erlang"),
    ("clj", "Clojure"),
    ("cljs", "ClojureScript"),
    ("elm", "Elm"),
    ("ml", "OCaml"),
    ("mli", "OCaml"),
    ("vim", "Vim script"),
    ("el", "Emacs Lisp"),
    ("lisp", "Lisp"),
    ("asm", "Assembly"),
    ("s", "Assembly"),
    ("metal", "Metal"),
    ("glsl", "GLSL"),
    ("hlsl", "HLSL"),
    ("wgsl", "WGSL"),
    ("cu", "CUDA"),
    ("cuh", "CUDA"),
    ("ino", "Arduino"),
    ("v", "Verilog"),
    ("sv", "SystemVerilog"),
    ("tex", "LaTeX"),
    ("md", "Markdown"),
    ("markdown", "Markdown"),
    ("rst", "reStructuredText"),
    ("adoc", "AsciiDoc"),
    ("org", "Org"),
    ("txt", "Text"),
    ("yaml", "YAML"),
    ("yml", "YAML"),
    ("toml", "TOML"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(text: &str, first: usize, last: usize) -> Piece {
        Piece {
            text: text.to_owned(),
            first,
            last,
        }
    }

    fn function(name: &str, body: usize) -> String {
        let lines: Vec<String> = (1..=body)
            .map(|i| format!("    let v{i} = \"{}\"", "x".repeat(40)))
            .collect();
        format!("func {name}() {{\n{}\n}}\n", lines.join("\n"))
    }

    #[test]
    fn a_short_file_is_one_stretch() {
        assert_eq!(
            lines("import Foundation\n\nfunc a() {}\n", 1800),
            [piece("import Foundation\n\nfunc a() {}", 1, 3)]
        );
    }

    #[test]
    fn stretches_end_where_the_code_does() {
        let text = [
            function("first", 22),
            function("second", 22),
            function("third", 22),
        ]
        .join("\n");
        let pieces = lines(&text, 1800);
        assert_eq!(pieces.len(), 3);
        let firsts: Vec<&str> = pieces
            .iter()
            .map(|p| p.text.split('\n').next().unwrap_or(""))
            .collect();
        assert_eq!(
            firsts,
            ["func first() {", "func second() {", "func third() {"]
        );
        assert!(
            pieces
                .iter()
                .all(|p| p.text.ends_with('}') && swift::count(&p.text) <= 1800)
        );
        assert_eq!(
            (
                pieces[0].first,
                pieces[0].last,
                pieces[1].first,
                pieces[1].last
            ),
            (1, 24, 26, 49)
        );
    }

    #[test]
    fn a_block_too_long_for_one_stretch_overlaps_by_two_lines() {
        let pieces = lines(&function("huge", 100), 1800);
        assert!(pieces.len() > 2);
        for pair in pieces.windows(2) {
            assert_eq!(pair[1].first, pair[0].last - 1);
        }
        assert_eq!(pieces.last().map(|p| p.last), Some(102));
    }

    #[test]
    fn a_very_long_line_is_cut_for_the_model() {
        let pieces = lines(
            &format!("let a = 1\n{}\nlet b = 2\n", "y".repeat(9000)),
            1800,
        );
        assert_eq!(
            pieces.iter().map(|p| p.first).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(swift::count(&pieces[1].text), LONGEST_PIECE);
    }

    #[test]
    fn a_single_5000_character_line_is_one_stretch_of_4000() {
        let pieces = lines(&"é".repeat(5000), 1800);
        assert_eq!(pieces.len(), 1);
        assert_eq!(swift::count(&pieces[0].text), 4000);
    }

    #[test]
    fn windows_line_endings_and_blank_edges() {
        assert_eq!(
            lines("\r\n\r\nfunc a() {\r\n}\r\n\r\n", 1800),
            [piece("func a() {\n}", 3, 4)]
        );
    }

    #[test]
    fn a_lone_cr_does_not_end_a_line() {
        assert_eq!(lines("a\rb\rc", 1800), [piece("a\rb\rc", 1, 1)]);
    }

    #[test]
    fn empty_and_blank_files_have_no_stretches() {
        assert!(lines("", 1800).is_empty());
        assert!(lines("\n\n\n", 1800).is_empty());
        assert!(lines("  \t\n\u{A0}\n\u{3000}", 1800).is_empty());
    }

    #[test]
    fn a_file_without_a_final_newline_keeps_its_last_line() {
        assert_eq!(lines("a\nb", 1800), [piece("a\nb", 1, 2)]);
        assert_eq!(line_count("a\nb"), 2);
    }

    #[test]
    fn crlf_files_count_one_line_more_than_they_have() {
        // `hasSuffix("\n")` is false when the last character is "\r\n": the original's count, kept.
        assert_eq!(line_count("a\r\nb\r\n"), 3);
        assert_eq!(line_count("a\nb\n"), 2);
        assert_eq!(line_count(""), 0);
        assert_eq!(line_count("\n"), 1);
    }

    #[test]
    fn emoji_and_accents_count_as_one_character() {
        let text = format!("{}\n{}", "👩‍👩‍👧".repeat(1000), "e\u{301}".repeat(1000));
        let pieces = lines(&text, 1800);
        assert_eq!(pieces.len(), 2);
        assert_eq!(swift::count(&pieces[0].text), 1000);
    }

    #[test]
    fn a_stretch_may_hold_up_to_size_characters_counting_each_newline_as_one() {
        let text = vec!["x".repeat(9); 400].join("\r\n");
        let pieces = lines(&text, 1800);
        assert!(pieces.iter().all(|p| swift::count(&p.text) <= 1800));
        assert!(pieces.len() > 1);
    }

    #[test]
    fn notebook_cells_without_their_outputs() {
        let json = r##"{"cells":[{"cell_type":"markdown","source":["# Class balance"]},
            {"cell_type":"code","source":["counts = df.label.value_counts()"],"outputs":[{"data":{"image/png":"AAAAAAAA"}}]},
            {"cell_type":"code","source":[]},{"cell_type":"raw","source":"notes"}]}"##;
        let found = notebook_cells(json.as_bytes()).unwrap_or_default();
        assert_eq!(found.len(), 4);
        assert!(!found.concat().contains("AAAA"));
        let pieces = cells(&found, 1800);
        assert_eq!(pieces.len(), 1);
        assert_eq!((pieces[0].first, pieces[0].last), (1, 4));
        assert!(pieces[0].text.starts_with("# Class balance\n\ncounts"));
    }

    #[test]
    fn notebook_stretches_hold_whole_cells() {
        let cell = "x = 1\n".repeat(100);
        let list = [cell.clone(), cell.clone(), cell, "y = 2\n".repeat(500)];
        let pieces = cells(&list, 1800);
        assert_eq!(
            pieces.iter().map(|p| p.first).collect::<Vec<_>>(),
            [1, 3, 4, 4]
        );
        assert_eq!(
            pieces.iter().map(|p| p.last).collect::<Vec<_>>(),
            [2, 3, 4, 4]
        );
    }

    #[test]
    fn a_notebook_that_is_not_json_is_unreadable() {
        assert_eq!(
            notebook_cells(b"[1]"),
            Err(ExtractError::Unreadable("not a notebook".into()))
        );
        assert_eq!(
            notebook_cells(b"{\"cells\":[1,{\"source\":\"a\"}]}"),
            Ok(vec![])
        );
    }

    #[test]
    fn left_out_once_read() {
        let left_out =
            |text: &str, source| matches!(check(text, source), Err(ExtractError::LeftOut(_)));
        assert!(left_out(
            "// Code generated by protoc. DO NOT EDIT.\nx",
            true
        ));
        assert!(left_out(
            "KEY = \"\"\"\n-----BEGIN RSA PRIVATE KEY-----\nabc\n\"\"\"",
            true
        ));
        assert!(left_out(
            &format!("!function(){{{}}}();", "var a=1;".repeat(1000)),
            true
        ));
        // A repo's notes may say "do not edit" anywhere, and run paragraphs on one line.
        assert!(!left_out(
            "# Notes\n\nDO NOT EDIT the generated files by hand.\n",
            false
        ));
        assert!(!left_out(&"word ".repeat(2000), false));
        assert!(!left_out("func a() {}\n", true));
    }

    #[test]
    fn the_mark_is_only_looked_for_in_the_first_thousand_characters() {
        let late = format!("{}DO NOT EDIT", "a\n".repeat(600));
        assert!(check(&late, true).is_ok());
        let early = format!("{}DO NOT EDIT", "a\n".repeat(400));
        assert!(check(&early, true).is_err());
    }

    #[test]
    fn a_crlf_minified_line_is_not_split_at_its_crlf() {
        // "\r\n" is not a "\n" character, so one 3,100-character line with CRLFs inside counts as one line.
        let text = format!("{}\r\n{}", "a".repeat(1500), "b".repeat(1600));
        assert!(has_long_line(&text, 3000));
    }

    #[test]
    fn bytes_become_text_as_the_original_reads_them() {
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, b'a']), Ok("a".to_owned()));
        assert_eq!(decode(&[b'a', 0xE9, 0x41]), Ok("a\u{E9}A".to_owned()));
        assert_eq!(decode(b""), Ok(String::new()));
        assert_eq!(
            decode(&[b'a', 0, b'b']),
            Err(ExtractError::LeftOut("not text".into()))
        );
        let mut late_nul = vec![b'a'; 8000];
        late_nul.push(0);
        assert!(decode(&late_nul).is_ok());
    }

    #[test]
    fn a_stretch_in_one_line() {
        assert_eq!(
            summary("import os\n\n# Retry things\ndef retry_with_backoff(attempts=5):\n    pass"),
            "def retry_with_backoff(attempts=5):"
        );
        assert_eq!(
            summary("// header\nlet total = items.reduce(0, +)\n"),
            "let total = items.reduce(0, +)"
        );
        assert_eq!(summary(""), "");
        assert_eq!(swift::count(&summary(&"x".repeat(500))), 161);
    }

    #[test]
    fn languages_by_extension() {
        assert_eq!(language_of("/a/b.PY"), "Python");
        assert_eq!(language_of("/a/Makefile"), "Makefile");
        assert_eq!(language_of("/a/Dockerfile.dev"), "Dockerfile.dev");
        assert_eq!(language_of("/a/README"), "Text");
        assert_eq!(language_of("/a/x.weird"), "WEIRD");
    }

    #[test]
    fn a_file_is_placed_in_its_repo() {
        let root = std::env::temp_dir().join(format!("engine-cut-{}", std::process::id()));
        let repo = root.join("billing");
        let _ = std::fs::create_dir_all(repo.join(".git"));
        let _ = std::fs::create_dir_all(repo.join("payments"));
        let _ = std::fs::create_dir_all(root.join("scripts"));
        let inside = repo.join("payments/retry.py");
        let (found, title) = place_of(&inside.to_string_lossy(), "/nowhere");
        assert_eq!(found.as_deref(), Some(repo.to_string_lossy().as_ref()));
        assert_eq!(title, "billing/payments/retry.py");
        let loose = root.join("scripts/backup.sh");
        let (found, title) = place_of(&loose.to_string_lossy(), "/nowhere");
        assert_eq!((found, title.as_str()), (None, "scripts/backup.sh"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_notebook_takes_a_byte_order_mark_and_the_first_of_two_equal_keys() {
        assert_eq!(
            notebook_cells(b"\xEF\xBB\xBF{\"cells\":[{\"source\":\"a\"}]}"),
            Ok(vec!["a".to_owned()])
        );
        let twice = br#"{"cells":[{"source":"a"}],"cells":[{"source":"dup"}]}"#;
        assert_eq!(notebook_cells(twice), Ok(vec!["a".to_owned()]));
    }
}
