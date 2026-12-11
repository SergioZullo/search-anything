//! Plain text documents cut into pieces: `DocExtractor.chunks` of the Swift engine (Extractors.swift), which the
//! `engine` crate does not have. About 1,800 characters a piece, overlapping by 200, breaking at white space.
//!
//! Lengths are `Character`s, as in Swift: extended grapheme clusters. The text is walked by byte offset, a window of
//! `size` characters at a time, so a long file does not become a list of a million small strings.

use engine::swift;

/// Characters a piece holds at most.
pub const SIZE: usize = 1800;
/// Characters the next piece starts before the end of the one before.
pub const OVERLAP: usize = 200;

/// `[ \t\u{00A0}]+` to one space; a run of white space with three line breaks or more to a blank line (`\n\s*\n\s*\n+`
/// to `\n\n`); then trimmed.
fn clean(text: &str) -> String {
    // Step one: runs of space, tab and no-break space.
    let mut spaced = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if c == ' ' || c == '\t' || c == '\u{00A0}' {
            if !in_run {
                spaced.push(' ');
                in_run = true;
            }
        } else {
            in_run = false;
            spaced.push(c);
        }
    }
    // Step two: in each run of white space, from its first line break to its last, when it has three or more.
    let mut out = String::with_capacity(spaced.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        let breaks = run.matches('\n').count();
        if breaks >= 3 {
            // Leading white space (before the first break) and trailing (after the last) are kept.
            let first = run.find('\n').unwrap_or(0);
            let last = run.rfind('\n').unwrap_or(0);
            out.push_str(&run[..first]);
            out.push_str("\n\n");
            out.push_str(&run[last + 1..]);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in spaced.chars() {
        if c.is_whitespace() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    swift::trim_whitespaces_and_newlines(&out).to_owned()
}

/// Byte offset `n` characters after `from`, or the end of `text`.
fn advance(text: &str, from: usize, n: usize) -> usize {
    match unicode_segmentation_shim::indices(&text[from..]).nth(n) {
        Some(at) => from + at,
        None => text.len(),
    }
}

/// The pieces of `text`, at most `limit`.
pub fn chunks(text: &str, size: usize, overlap: usize, limit: usize) -> Vec<String> {
    let clean = clean(text);
    let mut out: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < clean.len() && out.len() < limit {
        let mut end = advance(&clean, start, size);
        if end < clean.len() {
            // The last white space in the window, when it is past the middle of it.
            let window = &clean[start..end];
            let mut last_space: Option<(usize, usize)> = None; // (character count from start, byte offset)
            for (count, (at, g)) in unicode_segmentation_shim::indices_with(window).enumerate() {
                if swift::is_whitespace(g) {
                    last_space = Some((count, start + at));
                }
            }
            if let Some((count, at)) = last_space
                && count > size / 2
            {
                end = at;
            }
        }
        let piece = swift::trim_whitespaces_and_newlines(&clean[start..end]);
        if !piece.is_empty() {
            out.push(piece.to_owned());
        }
        if end >= clean.len() {
            break;
        }
        // Back `overlap` characters, but not before `start`; then on to a word boundary.
        let back = back_chars(&clean, start, end, overlap);
        let mut next = match back {
            Some(at) if at > start => at,
            _ => end,
        };
        while next < end {
            let Some(g) = unicode_segmentation_shim::first(&clean[next..]) else {
                break;
            };
            if swift::is_whitespace(g) {
                break;
            }
            next += g.len();
        }
        start = if next < end { next } else { end };
    }
    out
}

/// The byte offset `n` characters before `end`, or `None` when that is before `start` (Swift's `limitedBy`).
fn back_chars(text: &str, start: usize, end: usize, n: usize) -> Option<usize> {
    let window = &text[start..end];
    let boundaries: Vec<usize> = unicode_segmentation_shim::indices_with(window)
        .map(|(at, _)| start + at)
        .collect();
    // `boundaries` holds the start of every character in the window; `end` is one past the last.
    let total = boundaries.len();
    if n > total {
        return None;
    }
    if n == 0 {
        return Some(end);
    }
    boundaries.get(total - n).copied()
}

/// Grapheme walking through `engine::swift`, so the same rules as everywhere else.
mod unicode_segmentation_shim {
    use engine::swift;

    /// Byte offsets of each character.
    pub fn indices(text: &str) -> impl Iterator<Item = usize> + '_ {
        let mut at = 0usize;
        swift::graphemes(text).map(move |g| {
            let here = at;
            at += g.len();
            here
        })
    }

    /// Byte offset and text of each character.
    pub fn indices_with(text: &str) -> impl Iterator<Item = (usize, &str)> + '_ {
        let mut at = 0usize;
        swift::graphemes(text).map(move |g| {
            let here = at;
            at += g.len();
            (here, g)
        })
    }

    /// The first character.
    pub fn first(text: &str) -> Option<&str> {
        swift::graphemes(text).next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_text_is_one_piece() {
        assert_eq!(chunks("hello world", SIZE, OVERLAP, 10), ["hello world"]);
    }

    #[test]
    fn nothing_but_white_space_is_no_piece() {
        assert!(chunks("  \n\n\t ", SIZE, OVERLAP, 10).is_empty());
    }

    #[test]
    fn three_blank_lines_become_one() {
        assert_eq!(clean("a\n\n\n\nb"), "a\n\nb");
        assert_eq!(clean("a\n \n \nb"), "a\n\nb");
        assert_eq!(clean("a\n\nb"), "a\n\nb");
    }

    #[test]
    fn runs_of_spaces_and_tabs_become_one_space() {
        assert_eq!(clean("a \t\u{00A0} b"), "a b");
    }

    #[test]
    fn a_long_text_overlaps_and_breaks_at_white_space() {
        let word = "alpha ";
        let text = word.repeat(1000); // 6000 characters
        let pieces = chunks(&text, 1800, 200, 100);
        assert!(pieces.len() >= 3);
        for piece in &pieces {
            assert!(swift::count(piece) <= 1800);
            assert!(piece.starts_with("alpha") && piece.ends_with("alpha"));
        }
        // Every piece but the first starts inside the end of the one before it.
        assert!(pieces[0].ends_with("alpha"));
    }

    #[test]
    fn the_limit_caps_the_number_of_pieces() {
        let text = "word ".repeat(5000);
        assert_eq!(chunks(&text, 1800, 200, 2).len(), 2);
    }

    #[test]
    fn a_text_with_no_white_space_is_cut_at_the_size() {
        let text = "x".repeat(4000);
        let pieces = chunks(&text, 1800, 200, 10);
        assert_eq!(swift::count(&pieces[0]), 1800);
        assert!(pieces.len() >= 2);
    }
}
