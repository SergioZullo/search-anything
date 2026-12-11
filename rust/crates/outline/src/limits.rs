//! Every limit the reader keeps, with the number it has by default. Each is a field of [`Limits`] so a test can lower
//! it to reach the path without building a huge file; each default is a constant of its own so the number is written
//! once and next to what it limits.

use std::time::Duration;

/// Text longer than this is cut at the last line end before it and read as far as that goes (1 MiB: a 1 MB file fits).
/// The cut is made on bytes, at a character boundary; the engine counts characters, which no limit here needs to match.
pub const MAX_TEXT_BYTES: usize = 1 << 20;
/// More symbols than this in one file stops the walk. Real files have a few hundred; generated ones can have tens of
/// thousands, and each symbol is stored and searched.
pub const MAX_SYMBOLS: usize = 5_000;
/// Declarations inside declarations (namespace, type, member, local function). Not the depth of the syntax tree: a long
/// chain of `a + b + c` is deep in the tree and is not nesting.
pub const MAX_DEPTH: u32 = 64;
/// A symbol's doc comment, as plain text, in characters (Unicode scalar values, not graphemes).
pub const MAX_DOC_CHARS: usize = 2_000;
/// A symbol's signature, in characters.
pub const MAX_SIGNATURE_CHARS: usize = 400;
/// One attribute or decorator with its arguments, in characters.
pub const MAX_ATTRIBUTE_CHARS: usize = 300;
/// A symbol's name, and each base type's name, in characters.
pub const MAX_NAME_CHARS: usize = 200;
/// How long tree-sitter may take to parse; checked through its progress callback.
pub const PARSE_TIME: Duration = Duration::from_millis(500);
/// How long reading the tree may take, checked every few nodes.
pub const WALK_TIME: Duration = Duration::from_millis(500);

/// Base types, attributes and modifiers kept for one symbol. More are dropped, not an error: no real type has more.
pub const MAX_BASES: usize = 32;
/// See [`MAX_BASES`].
pub const MAX_ATTRIBUTES: usize = 32;
/// See [`MAX_BASES`].
pub const MAX_MODIFIERS: usize = 16;
/// Imports kept for one file. More are dropped and the outline says so.
pub const MAX_IMPORTS: usize = 1_000;
/// A qualified name, in characters. Longer ones are cut at the end.
pub const MAX_QUALIFIED_CHARS: usize = 600;
/// Comment lines kept above one symbol while looking for its doc comment. Older ones are dropped.
pub const MAX_COMMENT_RUN: usize = 400;
/// Nodes looked at in one function to find out whether it returns markup (React). More counts as no.
pub const MAX_MARKUP_SCAN: usize = 20_000;
/// How deep the walk goes into the syntax tree. It uses memory of its own, a little for each level; this is far more
/// than any written code needs and stops runaway input (100,000 opening braces).
pub const MAX_TREE_DEPTH: usize = 20_000;

/// The limits [`crate::outline`] works within. `Default` is what the app uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// See [`MAX_TEXT_BYTES`].
    pub max_text_bytes: usize,
    /// See [`MAX_SYMBOLS`].
    pub max_symbols: usize,
    /// See [`MAX_DEPTH`].
    pub max_depth: u32,
    /// See [`MAX_DOC_CHARS`].
    pub max_doc_chars: usize,
    /// See [`MAX_SIGNATURE_CHARS`].
    pub max_signature_chars: usize,
    /// See [`MAX_ATTRIBUTE_CHARS`].
    pub max_attribute_chars: usize,
    /// See [`MAX_NAME_CHARS`].
    pub max_name_chars: usize,
    /// See [`PARSE_TIME`].
    pub parse_time: Duration,
    /// See [`WALK_TIME`].
    pub walk_time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_text_bytes: MAX_TEXT_BYTES,
            max_symbols: MAX_SYMBOLS,
            max_depth: MAX_DEPTH,
            max_doc_chars: MAX_DOC_CHARS,
            max_signature_chars: MAX_SIGNATURE_CHARS,
            max_attribute_chars: MAX_ATTRIBUTE_CHARS,
            max_name_chars: MAX_NAME_CHARS,
            parse_time: PARSE_TIME,
            walk_time: WALK_TIME,
        }
    }
}
