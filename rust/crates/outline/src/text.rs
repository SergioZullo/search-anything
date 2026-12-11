//! Small text helpers. Lengths are counted in `char`s (Unicode scalar values): no grapheme crate is available, and
//! every limit here is a bound on size, not a match with the engine's counting.

/// Whitespace runs of any kind become one space; nothing at the ends.
pub(crate) fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(1024));
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// At most `max` characters; a cut one ends in `…` (which counts).
pub(crate) fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_owned(),
        Some(_) if max == 0 => String::new(),
        Some(_) => {
            let end = s.char_indices().nth(max - 1).map_or(s.len(), |(i, _)| i);
            let mut out = s[..end].to_owned();
            out.push('…');
            out
        }
    }
}

/// `OrderService.CancelAsync` becomes `order service cancel async`: split at anything that is not a letter or digit,
/// between a lower-case letter or digit and a capital, and before the last capital of a run of capitals that is
/// followed by lower case (`HTTPServer` is `http server`). Lower case, single spaces. Public so that what searches an
/// outline (the `symbols` crate) splits a name the same way [`crate::describe`] wrote it.
pub fn words(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    let mut word_started = false;
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            word_started = false;
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let boundary = word_started
            && c.is_uppercase()
            && prev.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && next.is_some_and(char::is_lowercase))
            });
        if !word_started || boundary {
            if !out.is_empty() {
                out.push(' ');
            }
            word_started = true;
        }
        out.extend(c.to_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_squeezes_every_kind_of_space() {
        assert_eq!(collapse("  a \t b\r\n\n c "), "a b c");
    }

    #[test]
    fn truncate_counts_the_ellipsis() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abcd", 4), "abcd");
        assert_eq!(truncate("日本語です", 3), "日本…");
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn words_split_names_the_way_a_person_reads_them() {
        assert_eq!(
            words("OrderService.CancelAsync"),
            "order service cancel async"
        );
        assert_eq!(words("HTTPServer"), "http server");
        assert_eq!(words("get_user_id"), "get user id");
        assert_eq!(words("IPriced<T>.Price"), "i priced t price");
        assert_eq!(words("Utf8Decoder"), "utf8 decoder");
        assert_eq!(words("operator +"), "operator");
    }
}
