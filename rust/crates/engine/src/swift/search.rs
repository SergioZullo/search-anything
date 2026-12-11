//! Foundation's `range(of:)` in the three forms the engine uses, as far as they were measured against Swift:
//!
//! * [`range_of`] is `String.range(of:options:range:)` with `[]` or `.caseInsensitive`: the match starts and ends
//!   between characters (a family emoji is not found by its first member, `cafe` is not found in `café` written with a
//!   combining accent), strings are equal when canonically equivalent, and case folding is full (`ß` is `ss`).
//! * [`ns_range_of`] is `NSString.range(of:options: [.caseInsensitive, .diacriticInsensitive])`: it works on scalars
//!   (UTF-16 in the original) and ignores marks in both strings, and a match may not start on a mark or stop in front
//!   of a mark that is ignored.
//!
//! The tables behind it (`FOLD_MAP`, `NONBASE`, `MARKS`) come from sweeping all scalars through Foundation. Where
//! Foundation does something no table explains (a Bengali consonant with a vowel sign at the very start of the text is
//! not matched by the consonant alone) this does not follow it, and the differential run lists the cases.

use super::{in_ranges, lowercased, tables};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

fn fold_into(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    let table = |t: &'static [(u32, &'static str)]| {
        t.binary_search_by_key(&(c as u32), |&(s, _)| s)
            .ok()
            .map(|at| t[at].1)
    };
    match table(tables::FOLD_MAP).or_else(|| table(tables::LOWERCASE_MAP)) {
        Some(mapped) => out.push_str(mapped),
        None => out.push(c),
    }
}

/// Case folded, then decomposed: what two strings are compared by.
fn key(text: &str, case_insensitive: bool) -> String {
    if !case_insensitive {
        return text.nfd().collect();
    }
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        fold_into(c, &mut folded);
    }
    folded.nfd().collect()
}

/// `text.range(of: needle, options: case_insensitive ? .caseInsensitive : [], range: from..<text.endIndex)`, as byte
/// offsets. `from` is where the search starts (a character boundary). An empty needle is never found.
pub fn range_of(
    text: &str,
    needle: &str,
    case_insensitive: bool,
    from: usize,
) -> Option<(usize, usize)> {
    if needle.is_empty() || from > text.len() {
        return None;
    }
    // ASCII on both sides, and the needle has no CR or LF: bytes are characters.
    if text.is_ascii() && needle.is_ascii() && !needle.contains(['\r', '\n']) {
        let hay = &text[from..];
        let found = if case_insensitive {
            let (h, n) = (hay.to_ascii_lowercase(), needle.to_ascii_lowercase());
            h.find(&n)
        } else {
            hay.find(needle)
        };
        return found.map(|at| (from + at, from + at + needle.len()));
    }
    let wanted = key(needle, case_insensitive);
    let mut keys = String::new();
    // (offset in `keys`, byte offset in `text`) of every character start, and the end.
    let mut bounds: Vec<(usize, usize)> = Vec::new();
    for (at, g) in text[from..].grapheme_indices(true) {
        bounds.push((keys.len(), from + at));
        keys.push_str(&key(g, case_insensitive));
    }
    bounds.push((keys.len(), text.len()));
    for (index, &(key_at, byte_at)) in bounds.iter().enumerate() {
        if index + 1 == bounds.len() {
            break;
        }
        if !keys[key_at..].starts_with(&wanted) {
            continue;
        }
        let end = key_at + wanted.len();
        if let Ok(stop) = bounds.binary_search_by_key(&end, |&(k, _)| k) {
            // Several characters can have an empty key; the match ends at the first boundary with that key offset.
            let first = bounds[..=stop].partition_point(|&(k, _)| k < end);
            return Some((byte_at, bounds[first].1));
        }
    }
    None
}

/// One scalar of a folded text: its key scalar and the index of the scalar of the text it came from.
fn ns_keys(text: &[char], strip_from_start: bool) -> Vec<(char, usize)> {
    let _ = strip_from_start;
    let mut out = Vec::with_capacity(text.len());
    let mut buffer = String::new();
    for (index, &c) in text.iter().enumerate() {
        buffer.clear();
        fold_into(c, &mut buffer);
        for k in buffer.chars().nfd() {
            if !in_ranges(tables::NONBASE, k) {
                out.push((k, index));
            }
        }
    }
    out
}

/// `(text as NSString).range(of: needle, options: [.caseInsensitive, .diacriticInsensitive], range:)`, in scalar
/// indices of `text` (`from` is the first to look at). Marks are skipped in both strings.
pub fn ns_range_of(text: &[char], needle: &str, from: usize) -> Option<(usize, usize)> {
    let needle_chars: Vec<char> = needle.chars().collect();
    // A needle that starts with a mark has nothing to attach to: Foundation finds nothing.
    if needle_chars
        .first()
        .is_some_and(|&c| in_ranges(tables::MARKS, c) || in_ranges(tables::NONBASE, c))
    {
        return None;
    }
    let wanted: Vec<char> = ns_keys(&needle_chars, false)
        .into_iter()
        .map(|(c, _)| c)
        .collect();
    if wanted.is_empty() || from > text.len() {
        return None;
    }
    // Foundation searches short ranges (under 65 UTF-16 units) in a way that never starts a match right after a virama
    // (the rest of a conjunct); longer ones it does not. Measured, not understood.
    let short = text[from..].iter().map(|c| c.len_utf16()).sum::<usize>() < 65;
    let keys = ns_keys(&text[from..], false);
    for start in 0..keys.len() {
        if keys.len() - start < wanted.len() {
            break;
        }
        if keys[start..start + wanted.len()]
            .iter()
            .map(|&(c, _)| c)
            .ne(wanted.iter().copied())
        {
            continue;
        }
        let first = from + keys[start].1;
        // A match starts at the first key of a scalar, and not on a mark.
        if (start > 0 && keys[start - 1].1 == keys[start].1)
            || in_ranges(tables::MARKS, text[first])
            || (short
                && first > from
                && unicode_normalization::char::canonical_combining_class(text[first - 1]) == 9)
        {
            continue;
        }
        let last = keys[start + wanted.len() - 1].1;
        // It stops after the whole of a scalar, then takes the marks that are ignored.
        if keys
            .get(start + wanted.len())
            .is_some_and(|&(_, next)| next == last)
        {
            continue;
        }
        let mut end = from + last + 1;
        while end < text.len() && in_ranges(tables::NONBASE, text[end]) {
            end += 1;
        }
        return Some((first, end));
    }
    None
}

/// `String.lowercased()` of `text` compared as Foundation's `.caseInsensitive` does, for tests that need to know a
/// case-insensitive equality: the folded forms are equal.
pub fn case_insensitive_eq(a: &str, b: &str) -> bool {
    key(a, true) == key(b, true) || lowercased(a) == lowercased(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_search_is_by_character() {
        assert_eq!(range_of("xcafe\u{301}", "cafe", false, 0), None);
        assert_eq!(range_of("caf\u{e9}", "cafe\u{301}", false, 0), Some((0, 5)));
        assert_eq!(range_of("a\u{301}", "a", false, 0), None);
        assert_eq!(range_of("👩‍👩‍👧", "👩", false, 0), None);
        assert_eq!(range_of("ab", "", false, 0), None);
    }

    #[test]
    fn string_search_folds_case_fully() {
        assert_eq!(range_of("xHeLLo", "hello", true, 0), Some((1, 6)));
        assert_eq!(range_of("Straße", "STRASSE", true, 0), Some((0, 7)));
        assert_eq!(range_of("STRASSE", "straße", true, 0), Some((0, 7)));
        assert_eq!(range_of("\u{212A}", "k", true, 0), Some((0, 3)));
        assert_eq!(range_of("ſ", "s", true, 0), Some((0, 2)));
        assert_eq!(range_of("İ", "i", true, 0), None);
        assert_eq!(range_of("I", "ı", true, 0), None);
    }

    #[test]
    fn ns_search_ignores_marks_and_case() {
        let t = |s: &str| s.chars().collect::<Vec<_>>();
        assert_eq!(ns_range_of(&t("café"), "cafe", 0), Some((0, 4)));
        assert_eq!(ns_range_of(&t("xcafe\u{301}"), "cafe", 0), Some((1, 6)));
        assert_eq!(ns_range_of(&t("ñandú"), "andu", 0), Some((1, 5)));
        assert_eq!(ns_range_of(&t("কুমিরের"), "কুমির", 0), Some((0, 5)));
        assert_eq!(ns_range_of(&t("কুমিরের"), "ির", 0), None);
        assert_eq!(ns_range_of(&t("الْمَكْتَبَةَ"), "المكتبة", 0), Some((0, 13)));
    }
}
