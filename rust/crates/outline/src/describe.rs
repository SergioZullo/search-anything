//! The text a search index gets for a symbol.

use crate::model::{Outline, Symbol};
use crate::text::{truncate, words};

/// The most characters [`describe`] gives.
pub const DESCRIPTION_CHARS: usize = 1_200;

// Shares of that, by part. They add up to a little more than the whole, so a symbol that has everything is cut at the
// end, in the signature, which the name and doc already say most of.
const HEADER_CHARS: usize = 260;
const BASES_CHARS: usize = 160;
const ATTRIBUTES_CHARS: usize = 220;
const DOC_CHARS: usize = 480;

/// One to a few lines for a symbol: its kind and qualified name, the name split into words, its base types, attributes
/// and doc comment, and its signature. At most [`DESCRIPTION_CHARS`] characters; the same symbol gives the same text.
pub fn describe(outline: &Outline, symbol: &Symbol) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut header = format!(
        "{} {}: {}",
        symbol.kind.name(),
        symbol.qualified_name,
        words(&symbol.qualified_name)
    );
    if let Some(parent) = symbol.parent.and_then(|p| outline.symbols.get(p as usize)) {
        header.push_str(&format!(" (in {})", parent.name));
    }
    lines.push(truncate(&header, HEADER_CHARS));
    if !symbol.bases.is_empty() {
        lines.push(truncate(
            &format!("bases: {}", symbol.bases.join(", ")),
            BASES_CHARS,
        ));
    }
    if !symbol.attributes.is_empty() {
        lines.push(truncate(
            &format!("attributes: {}", symbol.attributes.join(", ")),
            ATTRIBUTES_CHARS,
        ));
    }
    if !symbol.doc.is_empty() {
        lines.push(truncate(&symbol.doc, DOC_CHARS));
    }
    if !symbol.signature.is_empty() {
        lines.push(symbol.signature.clone());
    }
    truncate(&lines.join("\n"), DESCRIPTION_CHARS)
}
