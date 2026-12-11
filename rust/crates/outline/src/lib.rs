//! What a code file is made of. Pure: text in, symbols out; no files, no index, no model, no threads, no `unsafe`.
//!
//! [`outline`] reads the text with tree-sitter and walks the tree once, with a stack of its own (nothing recurses), to
//! list what the file declares: namespaces, types, members, their base types, attributes and doc comments, and the
//! lines they sit on. Later steps use it to know that lines 40 to 62 are the body of `OrderService.Cancel` and that
//! `OrderService` implements `IPriced`; [`describe`] makes the words the search index gets for a symbol.
//!
//! # What each language gives
//!
//! * **C#**: block and file-scoped namespaces (nested too), classes, structs, interfaces, records (also
//!   `record struct`), enums with members, delegates, methods, constructors, finalizers, properties, indexers, events,
//!   operators and conversions, fields that are `const` or `static readonly`, local functions (children of their
//!   method), partial types (one symbol for each part), generic parameters and constraints and primary constructors
//!   (in the signature), top-level statements (one symbol), attributes with their arguments as text, XML doc
//!   comments as plain text, plain comments directly above a declaration, explicit interface implementations
//!   (`IPriced.Price`), `#region` (a symbol from `#region` to `#endregion`) and both sides of `#if` blocks.
//! * **TypeScript, TSX, JavaScript, JSX**: functions, classes and their methods, accessors and decorated or
//!   function-valued fields, interfaces, type aliases, enums with members, namespaces and `declare module`, constants
//!   that hold a function (and, when exported, an object), default exports, React components (a capitalized function
//!   that returns markup, also wrapped in `memo` or `forwardRef`), decorators, JSDoc, imports and `require`.
//! * **Python**: classes, functions and methods, decorators, docstrings, imports; definitions under `if` and `try`.
//! * **Rust**: functions, structs, unions, enums with variants, traits (their supertraits are bases), impl blocks
//!   named for their type with the trait as base (their methods are inside), modules, constants and statics, type
//!   aliases, `macro_rules!` by name, attributes, `///` docs, `use`.
//!
//! Not read: what is inside a function (except C# local functions), plain fields (except the C# ones above),
//! JavaScript `module.exports` and prototype assignments, Rust macro invocations, Python closures and loops.
//!
//! # Razor and `.cshtml`
//!
//! Not built. A `.cshtml` or `.razor` file is HTML with C# in it, and tree-sitter's C# grammar cannot read it. It would
//! take a Razor grammar (none of the crates here has one) or a splitter of our own that finds the `@code { }`,
//! `@functions { }` and `@{ }` blocks and the `@model`, `@using`, `@inject`, `@page` and `@inherits` directives, blanks
//! out the markup with spaces (keeping every line break, so line numbers stay true) and gives the C# that is left to
//! this crate. Without that, [`Language::of`] returns `None` for them.
//!
//! # Limits
//!
//! See [`Limits`] and the constants next to it. Over a limit the outline holds what was found so far,
//! `complete` is false and `why` says which. A file with only syntax errors is not an error and is complete: the parts
//! that parse are given, and `errors` says how many places did not.

mod csharp;
mod describe;
mod docs;
mod limits;
mod model;
mod python;
mod rust_code;
mod script;
mod text;
mod walk;

pub use describe::{DESCRIPTION_CHARS, describe};
pub use limits::*;
pub use model::*;
pub use text::words;

/// The version of what [`outline`] gives back. **Bump it with any change that changes an outline** for some input: a
/// new grammar version, a symbol kind, a field, a name or signature rule, a doc comment rule, a limit default. Whatever
/// stores outlines keys them by it (`symbols::Config::outline_version`), so a bump makes every file be read again and
/// the older rows are collected. A change that only makes the same outlines faster does not bump it.
pub const VERSION: u32 = 1;

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tree_sitter::{Node, ParseOptions, ParseState, Parser, Tree};
use walk::{Step, Walker};

/// Reads `text` as `language` and says what it declares. See the crate documentation.
///
/// A leading byte order mark is not part of the text. Text longer than `limits.max_text_bytes` is read as far as the
/// last line end before the limit. `cancel`, when it becomes true, ends the parse and the walk.
pub fn outline(
    language: Language,
    text: &str,
    limits: &Limits,
    cancel: Option<&AtomicBool>,
) -> Outline {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (text, cut) = fit(text, limits.max_text_bytes);
    let lines = count_lines(text);
    let incomplete = |why: Incomplete| Outline {
        why: Some(why),
        lines,
        ..Outline::default()
    };
    if is_cancelled(cancel) {
        return incomplete(Incomplete::Cancelled);
    }
    let tree = match parse(language, text, limits, cancel) {
        Ok(tree) => tree,
        Err(why) => return incomplete(why),
    };
    let mut outline = read(language, text, &tree, limits, cancel, lines);
    if cut {
        // The first limit met, in the order the text goes through them.
        outline.why = Some(Incomplete::TextTooLong);
    }
    outline.complete = outline.why.is_none();
    outline
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

/// The text up to `max` bytes, ended at a line end; and whether anything was cut off.
fn fit(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(at) => (&text[..=at], true),
        None => ("", true),
    }
}

/// Lines as the engine splits them for stretches: every line feed ends one, and the empty piece after the last does not
/// count (`cut::lines`; a lone carriage return is not a line end).
fn count_lines(text: &str) -> u32 {
    let feeds = text.bytes().filter(|&b| b == b'\n').count();
    let lines = if text.is_empty() || text.ends_with('\n') {
        feeds
    } else {
        feeds + 1
    };
    u32::try_from(lines).unwrap_or(u32::MAX)
}

fn grammar(language: Language) -> tree_sitter::Language {
    match language {
        Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::JavaScript | Language::Jsx => tree_sitter_javascript::LANGUAGE.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
    }
}

/// Parses with a clock and a cancel flag looked at through tree-sitter's progress callback.
fn parse(
    language: Language,
    text: &str,
    limits: &Limits,
    cancel: Option<&AtomicBool>,
) -> Result<Tree, Incomplete> {
    let mut parser = Parser::new();
    parser
        .set_language(&grammar(language))
        .map_err(|_| Incomplete::NoParser)?;
    let started = Instant::now();
    let mut reason: Option<Incomplete> = None;
    let mut progress = |_: &ParseState| {
        if is_cancelled(cancel) {
            reason = Some(Incomplete::Cancelled);
            ControlFlow::Break(())
        } else if started.elapsed() >= limits.parse_time {
            reason = Some(Incomplete::ParseTimeout);
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let bytes = text.as_bytes();
    let tree = parser.parse_with_options(
        &mut |offset, _| bytes.get(offset..).unwrap_or(&[]),
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    match (tree, reason) {
        (Some(tree), None) => Ok(tree),
        (_, Some(why)) => Err(why),
        (None, None) => Err(Incomplete::NoParser),
    }
}

/// Reads a parsed tree. `lines` is the number of lines of the text.
fn read(
    language: Language,
    text: &str,
    tree: &Tree,
    limits: &Limits,
    cancel: Option<&AtomicBool>,
    lines: u32,
) -> Outline {
    let (errors, error_bytes) = count_errors(tree.root_node());
    let mut walker = Walker::new(language, text, limits, cancel, lines);
    walker.run(tree.root_node());
    Outline {
        symbols: walker.symbols,
        imports: walker.imports,
        complete: walker.why.is_none(),
        why: walker.why,
        errors,
        error_bytes,
        lines,
    }
}

/// How many places the parser gave up on, and how many bytes they cover. An error inside an error is not counted
/// again. Looks only where the tree says there is one.
fn count_errors(root: Node) -> (u32, u32) {
    if !root.has_error() {
        return (0, 0);
    }
    let (mut errors, mut bytes) = (0u32, 0u32);
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        let enter = if node.is_error() {
            errors = errors.saturating_add(1);
            bytes =
                bytes.saturating_add(u32::try_from(node.byte_range().len()).unwrap_or(u32::MAX));
            false
        } else if node.is_missing() {
            errors = errors.saturating_add(1);
            false
        } else {
            node.has_error()
        };
        if enter && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return (errors, bytes);
            }
        }
    }
}

/// What one node is, by language.
pub(crate) fn visit<'t>(w: &mut Walker<'t, '_>, node: Node<'t>) -> Step {
    // Keywords and punctuation are tokens without a name; some are spelled like a node (`class`, `module`).
    if !node.is_named() {
        return Step::skip();
    }
    match w.language {
        Language::CSharp => csharp::visit(w, node),
        Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx => {
            script::visit(w, node)
        }
        Language::Python => python::visit(w, node),
        Language::Rust => rust_code::visit(w, node),
    }
}

/// An attribute or decorator written above a declaration, without `@` or `#[ ]`, on one line.
pub(crate) fn attribute_text(language: Language, raw: &str) -> String {
    let text = text::collapse(raw);
    match language {
        Language::Rust => text
            .strip_prefix("#[")
            .map(|t| t.strip_suffix(']').unwrap_or(t))
            .unwrap_or(&text)
            .trim()
            .to_owned(),
        _ => text.strip_prefix('@').unwrap_or(&text).trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const SOURCE: &str = "namespace A { class B { void M() { int L() => 1; } } }\n";

    fn parsed(limits: &Limits) -> Tree {
        match parse(Language::CSharp, SOURCE, limits, None) {
            Ok(tree) => tree,
            Err(why) => panic!("the source did not parse: {why:?}"),
        }
    }

    #[test]
    fn the_walk_stops_when_cancelled_and_says_so() {
        let limits = Limits::default();
        let tree = parsed(&limits);
        let cancel = AtomicBool::new(true);
        let o = read(Language::CSharp, SOURCE, &tree, &limits, Some(&cancel), 1);
        assert_eq!(o.why, Some(Incomplete::Cancelled));
        assert!(o.symbols.is_empty());
    }

    #[test]
    fn the_walk_stops_when_it_runs_out_of_time_and_says_so() {
        let limits = Limits {
            walk_time: Duration::ZERO,
            ..Limits::default()
        };
        let tree = parsed(&limits);
        let o = read(Language::CSharp, SOURCE, &tree, &limits, None, 1);
        assert_eq!(o.why, Some(Incomplete::WalkTimeout));
        assert!(!o.complete);
    }

    #[test]
    fn the_parse_stops_when_cancelled() {
        let limits = Limits::default();
        let text = "class A { void M() { } }\n".repeat(20_000);
        let cancel = AtomicBool::new(true);
        let result = parse(Language::CSharp, &text, &limits, Some(&cancel));
        assert_eq!(result.err(), Some(Incomplete::Cancelled));
    }

    #[test]
    fn the_parse_stops_when_it_runs_out_of_time() {
        let limits = Limits {
            parse_time: Duration::ZERO,
            ..Limits::default()
        };
        let text = "class A { void M() { } }\n".repeat(20_000);
        let result = parse(Language::CSharp, &text, &limits, None);
        assert_eq!(result.err(), Some(Incomplete::ParseTimeout));
    }

    #[test]
    fn text_is_cut_at_a_line_end_on_a_character_boundary() {
        assert_eq!(fit("ab\ncd\nef", 5), ("ab\n", true));
        assert_eq!(fit("ab\ncd\nef", 6), ("ab\ncd\n", true));
        assert_eq!(fit("ab\n日本", 5), ("ab\n", true));
        assert_eq!(fit("日本語", 4), ("", true));
        assert_eq!(fit("ab", 2), ("ab", false));
    }

    #[test]
    fn lines_are_counted_as_the_engine_splits_them() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a"), 1);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\r\nb\r\n"), 2);
        assert_eq!(count_lines("a\rb\rc"), 1);
        assert_eq!(count_lines("a\n\n"), 2);
    }
}
