//! The words a symbol is searched by, and the query made of a person's words.
//!
//! The index has the store's tokenizer (`porter unicode61`, letters and digits make a token; `_`, `.` and the like end
//! one), so a snake_case name is already several tokens and a camelCase name is one. `engine`'s lookup
//! (`lookup::identifier`) does the same for a query: lowercase, split at what is not a letter or digit, search the pieces as one
//! phrase; camelCase is **not** split there. Splitting it here as well is an addition for this index: the `words`
//! column has `CancelOrderAsync` as `cancel order async`, so both the name as one word and its parts find it.

/// `OrderService.CancelAsync` becomes `order service cancel async`: `outline`'s own rule, the one `describe` writes the
/// header of a symbol with, so a name and its query are split alike. A test here pins it through `describe`.
pub(crate) fn split_words(s: &str) -> String {
    outline::words(s)
}

/// The most words a query is made of; the rest are ignored and the result says so.
pub const MAX_QUERY_WORDS: usize = 16;
/// The most characters of one query word that are used.
pub const MAX_WORD_CHARS: usize = 64;

/// The FTS5 `MATCH` text for these words, and whether some were left out. Every piece is a quoted phrase of letters and
/// digits only, so nothing a person types (`AND`, `*`, `a:b`, `-x`, quotes) can mean syntax. For each word two phrases,
/// when they differ: the word as written (lowercase, cut at non-alphanumerics: a phrase over the pieces of a
/// snake_case name) and the camelCase split of it; all joined by `OR`, so a symbol with more of them ranks higher.
/// `None` when there is nothing to search for.
pub(crate) fn match_text(words: &[&str]) -> (Option<String>, bool) {
    let cut = words.len() > MAX_QUERY_WORDS;
    let mut phrases: Vec<String> = Vec::new();
    for word in words.iter().take(MAX_QUERY_WORDS) {
        let word: String = word.chars().take(MAX_WORD_CHARS).collect();
        let whole = word
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if whole.is_empty() {
            continue;
        }
        let split = split_words(&word);
        for phrase in [whole, split] {
            let quoted = format!("\"{phrase}\"");
            if !phrases.contains(&quoted) {
                phrases.push(quoted);
            }
        }
    }
    if phrases.is_empty() {
        (None, cut)
    } else {
        (Some(phrases.join(" OR ")), cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_the_way_a_person_reads_them() {
        assert_eq!(
            split_words("OrderService.CancelAsync"),
            "order service cancel async"
        );
        assert_eq!(split_words("HTTPServer"), "http server");
        assert_eq!(split_words("get_user_id"), "get user id");
        assert_eq!(split_words("Utf8Decoder"), "utf8 decoder");
    }

    #[test]
    fn a_query_word_gives_the_word_and_its_parts() {
        let (text, cut) = match_text(&["CancelOrderAsync"]);
        assert_eq!(
            text.as_deref(),
            Some("\"cancelorderasync\" OR \"cancel order async\"")
        );
        assert!(!cut);
    }

    #[test]
    fn a_snake_case_word_is_one_phrase() {
        let (text, _) = match_text(&["quantize_row_q8_0_ref"]);
        assert_eq!(text.as_deref(), Some("\"quantize row q8 0 ref\""));
    }

    #[test]
    fn syntax_characters_are_dropped_not_obeyed() {
        let (text, _) = match_text(&["AND", "a:b", "-x", "x*", "\"quo\"te", "(", "NEAR(a b)"]);
        let text = text.unwrap();
        assert!(!text.contains('*') && !text.contains(':') && !text.contains('('));
        assert!(text.matches('"').count() % 2 == 0);
        assert_eq!(match_text(&["", "...", "()"]).0, None);
    }

    #[test]
    fn more_than_the_limit_of_words_is_cut_and_says_so() {
        let many: Vec<String> = (0..MAX_QUERY_WORDS + 3).map(|i| format!("w{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (text, cut) = match_text(&refs);
        assert!(cut);
        assert!(!text.unwrap().contains(&format!("w{MAX_QUERY_WORDS}")));
    }
}

#[cfg(test)]
mod pinned_to_outline {
    use super::split_words;
    use outline::{Kind, Outline, Symbol, describe};

    /// `outline::describe` writes the split name into its header with the crate's own private `words`. The two are held
    /// equal here, for names in every shape the languages give.
    #[test]
    fn the_split_is_the_one_describe_makes() {
        for qualified in [
            "OrderService.CancelAsync",
            "HTTPServer",
            "get_user_id",
            "Utf8Decoder",
            "Acme.Orders.IPriced.Price",
            "IPriced<T>.Price",
            "XMLHttpRequest2",
            "a.b.c",
            "日本語Name",
            "_private_Thing",
        ] {
            let symbol = Symbol {
                kind: Kind::Method,
                name: qualified.rsplit('.').next().unwrap().to_owned(),
                qualified_name: qualified.to_owned(),
                parent: None,
                signature: String::new(),
                bases: vec![],
                attributes: vec![],
                modifiers: vec![],
                doc: String::new(),
                first_line: 1,
                last_line: 1,
                body_first_line: None,
            };
            let text = describe(&Outline::default(), &symbol);
            let header = text.lines().next().unwrap();
            assert_eq!(
                header,
                format!("method {qualified}: {}", split_words(qualified)),
                "{qualified}"
            );
        }
    }
}
