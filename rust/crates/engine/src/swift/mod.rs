//! What Swift means by "text", so the ports behave like the original, bugs included.
//!
//! Swift's `String` is a sequence of `Character`s, and a `Character` is an extended grapheme cluster: `"\r\n"` is one,
//! so is a family emoji, so is `e` with a combining accent. `count`, `prefix(n)`, `dropFirst(n)`, `first`, `last`,
//! `hasPrefix`, `hasSuffix`, `contains` and `==` all work on those, and `==` compares by canonical equivalence (`é`
//! equals `e` + U+0301; U+037E GREEK QUESTION MARK equals `;`; U+212A KELVIN SIGN equals `K`). Foundation adds its own
//! definitions, each different: `CharacterSet.whitespaces` and `.alphanumerics` are by scalar and have their own
//! members, `trimmingCharacters` works by scalar, `lowercased()` has no context (no final sigma).
//!
//! | Rust here | Swift |
//! |---|---|
//! | [`count`] | `String.count` |
//! | [`prefix`] | `String.prefix(_:)` |
//! | [`graphemes`] | iterating a `String` |
//! | [`is_whitespace`], [`is_letter`], [`is_number`], [`is_uppercase`], [`is_lowercase`] | `Character.isWhitespace` etc. |
//! | [`trim_whitespaces`], [`trim_whitespaces_and_newlines`] | `trimmingCharacters(in: .whitespaces)` etc. |
//! | [`lowercased`], [`uppercased`] | `String.lowercased()`, `.uppercased()` |
//! | [`canonical_eq`], [`has_prefix`], [`has_suffix`], [`contains`] | `==`, `hasPrefix`, `hasSuffix`, `contains` |
//! | [`split_non_alphanumerics`] | `components(separatedBy: CharacterSet.alphanumerics.inverted)` |
//! | [`path`] | `NSString`'s path functions |
//!
//! The scalar tables in [`tables`] are copied from Swift (`tools/gen_tables.swift`); Rust's own are another Unicode
//! version. Strings that are pure ASCII never meet the grapheme tables: only `"\r\n"` is a cluster there, and every
//! helper has a path for it.

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

pub mod path;
pub mod search;
pub(crate) mod tables;

fn in_ranges(table: &[(u32, u32)], c: char) -> bool {
    let value = c as u32;
    table
        .binary_search_by(|&(low, high)| {
            if value < low {
                std::cmp::Ordering::Greater
            } else if value > high {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The characters of `s`, as Swift iterates a `String`.
pub fn graphemes(s: &str) -> unicode_segmentation::Graphemes<'_> {
    s.graphemes(true)
}

/// `String.count`: characters, not bytes or scalars. ASCII is its length less one per `"\r\n"`.
pub fn count(s: &str) -> usize {
    if s.is_ascii() {
        s.len() - crlf_pairs(s.as_bytes())
    } else {
        s.graphemes(true).count()
    }
}

fn crlf_pairs(bytes: &[u8]) -> usize {
    if !bytes.contains(&b'\r') {
        return 0;
    }
    bytes.windows(2).filter(|w| w == b"\r\n").count()
}

/// `String.prefix(n)`: the first `n` characters.
pub fn prefix(s: &str, n: usize) -> &str {
    if s.is_ascii() && !s.as_bytes().contains(&b'\r') {
        return &s[..n.min(s.len())];
    }
    match s.grapheme_indices(true).nth(n) {
        Some((at, _)) => &s[..at],
        None => s,
    }
}

/// `String.dropFirst(n)`.
pub fn drop_first(s: &str, n: usize) -> &str {
    if s.is_ascii() && !s.as_bytes().contains(&b'\r') {
        return &s[n.min(s.len())..];
    }
    match s.grapheme_indices(true).nth(n) {
        Some((at, _)) => &s[at..],
        None => "",
    }
}

/// The first scalar of a character: what `Character.isLetter` and friends ask about.
fn first_scalar(g: &str) -> Option<char> {
    g.chars().next()
}

/// `Character.isWhitespace` (by the first scalar: `"\r\n"` and a space with an accent on it both are).
pub fn is_whitespace(g: &str) -> bool {
    first_scalar(g).is_some_and(|c| in_ranges(tables::WHITESPACE, c))
}

/// `Character.isLetter`.
pub fn is_letter(g: &str) -> bool {
    first_scalar(g).is_some_and(|c| in_ranges(tables::LETTER, c))
}

/// `Character.isNumber`: any scalar with a numeric type, so CJK numerals and fractions too.
pub fn is_number(g: &str) -> bool {
    first_scalar(g).is_some_and(|c| in_ranges(tables::NUMBER, c))
}

/// `Character.isUppercase`. One scalar: Swift's answer for it. A longer character (a letter with accents on it) is
/// uppercase when it equals its own uppercased form and not its lowercased one, as Swift measured it.
pub fn is_uppercase(g: &str) -> bool {
    let mut scalars = g.chars();
    match (scalars.next(), scalars.next()) {
        (None, _) => false,
        (Some(c), None) => in_ranges(tables::UPPERCASE, c),
        _ => canonical_eq(g, &uppercased(g)) && !canonical_eq(g, &lowercased(g)),
    }
}

/// `Character.isLowercase`.
pub fn is_lowercase(g: &str) -> bool {
    let mut scalars = g.chars();
    match (scalars.next(), scalars.next()) {
        (None, _) => false,
        (Some(c), None) => in_ranges(tables::LOWERCASE, c),
        _ => canonical_eq(g, &lowercased(g)) && !canonical_eq(g, &uppercased(g)),
    }
}

/// Scalar `c` is in `CharacterSet.whitespaces` (spaces and tab, no newlines; U+200B too).
pub fn in_whitespaces(c: char) -> bool {
    in_ranges(tables::SET_WHITESPACES, c)
}

/// `CharacterSet.whitespacesAndNewlines`.
pub fn in_whitespaces_and_newlines(c: char) -> bool {
    in_ranges(tables::SET_WHITESPACES_AND_NEWLINES, c)
}

/// `CharacterSet.alphanumerics`: letters, marks and numbers.
pub fn in_alphanumerics(c: char) -> bool {
    in_ranges(tables::SET_ALPHANUMERICS, c)
}

/// `CharacterSet.letters`.
pub fn in_letters(c: char) -> bool {
    in_ranges(tables::SET_LETTERS, c)
}

/// `trimmingCharacters(in: .whitespaces)`: by scalar, so a combining mark left behind stays.
pub fn trim_whitespaces(s: &str) -> &str {
    s.trim_matches(in_whitespaces)
}

/// `trimmingCharacters(in: .whitespacesAndNewlines)`.
pub fn trim_whitespaces_and_newlines(s: &str) -> &str {
    s.trim_matches(in_whitespaces_and_newlines)
}

fn map_scalar(table: &'static [(u32, &'static str)], c: char, out: &mut String) {
    match table.binary_search_by_key(&(c as u32), |&(scalar, _)| scalar) {
        Ok(at) => out.push_str(table[at].1),
        Err(_) => out.push(c),
    }
}

/// `String.lowercased()`: scalar by scalar, with no knowledge of the word around it (Σ is σ at the end of a word too).
pub fn lowercased(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        map_scalar(tables::LOWERCASE_MAP, c, &mut out);
    }
    out
}

/// `String.uppercased()`.
pub fn uppercased(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_uppercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        map_scalar(tables::UPPERCASE_MAP, c, &mut out);
    }
    out
}

/// `precomposedStringWithCompatibilityMapping`: NFKC.
pub fn nfkc(s: &str) -> String {
    if s.is_ascii() {
        s.to_owned()
    } else {
        s.nfkc().collect()
    }
}

/// `==` on two Swift strings: canonical equivalence.
pub fn canonical_eq(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a == b;
    }
    a.nfd().eq(b.nfd())
}

/// `set.contains(word)` for a `Set<String>` whose members are the given words.
pub fn set_contains(words: &[&str], word: &str) -> bool {
    if word.is_ascii() {
        return words.contains(&word);
    }
    words.iter().any(|w| canonical_eq(w, word))
}

/// `hasPrefix`: character by character, each pair canonically equal.
pub fn has_prefix(s: &str, prefix: &str) -> bool {
    if s.is_ascii() && prefix.is_ascii() && !s.contains('\r') {
        return s.starts_with(prefix);
    }
    let mut mine = s.graphemes(true);
    prefix
        .graphemes(true)
        .all(|p| mine.next().is_some_and(|m| canonical_eq(m, p)))
}

/// `hasSuffix`: `"abc\r\n".hasSuffix("\n")` is false, the last character being `"\r\n"`.
pub fn has_suffix(s: &str, suffix: &str) -> bool {
    if s.is_ascii() && suffix.is_ascii() && !s.contains('\r') {
        return s.ends_with(suffix);
    }
    let mut mine = s.graphemes(true).rev();
    suffix
        .graphemes(true)
        .rev()
        .all(|p| mine.next().is_some_and(|m| canonical_eq(m, p)))
}

/// `text.contains("needle")` (a substring, character by character, canonically equal).
pub fn contains(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    // An ASCII needle with no CR or LF in it can only start and stop on character boundaries of ASCII text.
    if hay.is_ascii() && needle.is_ascii() && !needle.contains(['\r', '\n']) {
        return hay.contains(needle);
    }
    let needle: Vec<&str> = needle.graphemes(true).collect();
    let mut candidates = hay.graphemes(true);
    loop {
        let mut here = candidates.clone();
        if needle
            .iter()
            .all(|n| here.next().is_some_and(|h| canonical_eq(h, n)))
        {
            return true;
        }
        if candidates.next().is_none() {
            return false;
        }
    }
}

/// `string.components(separatedBy: CharacterSet.alphanumerics.inverted)`: the runs of alphanumeric scalars, and the
/// empty ones Swift keeps between neighbours are left out (every caller filters them).
pub fn split_non_alphanumerics(s: &str) -> Vec<&str> {
    s.split(|c| !in_alphanumerics(c))
        .filter(|w| !w.is_empty())
        .collect()
}

/// `str.split(whereSeparator: \.isWhitespace)`: runs of characters that are not whitespace.
pub fn split_whitespace_characters(s: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (at, g) in s.grapheme_indices(true) {
        if is_whitespace(g) {
            if let Some(from) = start.take() {
                words.push(&s[from..at]);
            }
        } else if start.is_none() {
            start = Some(at);
        }
    }
    if let Some(from) = start {
        words.push(&s[from..]);
    }
    words
}

/// Splits as `split(omittingEmptySubsequences: false, whereSeparator: { $0 == "\n" || $0 == "\r\n" })`: every LF ends a
/// line, and a CR in front of it goes with it. A CR alone is not a separator.
pub fn split_lines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (at, _) in s.match_indices('\n') {
        let end = if at > start && s.as_bytes()[at - 1] == b'\r' {
            at - 1
        } else {
            at
        };
        lines.push(&s[start..end]);
        start = at + 1;
    }
    lines.push(&s[start..]);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_is_in_characters() {
        assert_eq!(count("a\r\nb"), 3);
        assert_eq!(count("👩‍👩‍👧"), 1);
        assert_eq!(count("e\u{301}"), 1);
        assert_eq!(count("\n\u{301}"), 2);
        assert_eq!(count(""), 0);
    }

    #[test]
    fn prefix_cuts_between_characters() {
        assert_eq!(prefix("ab\r\ncd", 3), "ab\r\n");
        assert_eq!(prefix("e\u{301}x", 1), "e\u{301}");
        assert_eq!(prefix("abc", 10), "abc");
    }

    #[test]
    fn equality_is_canonical() {
        assert!(canonical_eq("caf\u{e9}", "cafe\u{301}"));
        assert!(canonical_eq("end\u{37E}", "end;"));
        assert!(!canonical_eq("a", "A"));
    }

    #[test]
    fn suffix_and_prefix_work_on_characters() {
        assert!(!has_suffix("abc\r\n", "\n"));
        assert!(!has_suffix("\u{e9}\r\n", "\n"));
        assert!(has_suffix("abc\n", "\n"));
        assert!(!has_prefix("//\u{301}x", "//"));
        assert!(has_prefix("end\u{37E}", "end;"));
    }

    #[test]
    fn contains_is_by_character() {
        assert!(!contains(
            "xx PRIVATE KEY-----\u{301} yy",
            "PRIVATE KEY-----"
        ));
        assert!(contains("PRIVATE \u{212A}EY-----", "PRIVATE KEY-----"));
        assert!(contains("caf\u{e9}", "cafe\u{301}"));
        assert!(!contains("cafe\u{301}", "cafe"));
    }

    #[test]
    fn character_questions_follow_swift() {
        assert!(is_letter("e\u{301}"));
        assert!(!is_letter("\u{301}"));
        assert!(!is_letter("\u{600}\u{627}"));
        assert!(is_whitespace(" \u{301}"));
        assert!(is_whitespace("\r\n"));
        assert!(!is_whitespace("\u{200B}"));
        assert!(is_number("1\u{301}"));
        assert!(is_number("\u{4E00}"));
        assert!(is_uppercase("A\u{301}"));
        assert!(!is_uppercase("A\u{345}"));
        assert!(!is_uppercase("1\u{301}"));
        assert!(is_uppercase("\u{210C}") && is_lowercase("\u{210C}"));
        assert!(is_lowercase("a\u{301}"));
        assert!(!is_uppercase("\u{1C5}"));
    }

    #[test]
    fn trimming_is_by_scalar() {
        assert_eq!(trim_whitespaces("\u{A0}x\u{A0}\n"), "x\u{A0}\n");
        assert_eq!(trim_whitespaces(" \u{301}x"), "\u{301}x");
        assert_eq!(trim_whitespaces("\u{200B}x"), "x");
        assert_eq!(trim_whitespaces("\u{180E}x\u{2003}"), "\u{180E}x");
        assert_eq!(
            trim_whitespaces_and_newlines("\u{A0}\nx\u{85}\u{2028}"),
            "x"
        );
    }

    #[test]
    fn case_has_no_context() {
        assert_eq!(lowercased("ΑΣ"), "ασ");
        assert_eq!(lowercased("İ"), "i\u{307}");
        assert_eq!(uppercased("ß"), "SS");
    }

    #[test]
    fn alphanumeric_split_keeps_marks_inside_words() {
        assert_eq!(split_non_alphanumerics("a_b"), ["a", "b"]);
        assert_eq!(split_non_alphanumerics("a\u{301}b"), ["a\u{301}b"]);
        assert_eq!(split_non_alphanumerics("a😀b"), ["a", "b"]);
    }

    #[test]
    fn lines_split_at_lf_and_crlf_only() {
        assert_eq!(split_lines("a\r\nb\rc\n"), ["a", "b\rc", ""]);
        assert_eq!(split_lines(""), [""]);
        assert_eq!(split_lines("\r\n\r\n"), ["", "", ""]);
    }
}
