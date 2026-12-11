//! Names in code: `CodeLookup` of the Swift engine. A query that's a name finds it exactly, and the place that defines it
//! rather than every place that uses it.
//!
//! Swift notions reproduced (see `swift`): the identifier test is an ICU regex over UTF-16 (here, ASCII only);
//! `isUppercase`, `isLowercase`, `isLetter`, `isNumber` are about characters, by their first scalar; `String.range(of:)`
//! without options is by character and by canonical equivalence, with `.caseInsensitive` it folds case fully;
//! `trimmingCharacters(in: .whitespaces)` is by scalar; `Set<String>.contains` is canonical equivalence.

use crate::swift::{self, search};

/// A word that starts a definition (`CodeLookup.definers`).
const DEFINERS: &[&str] = &[
    "def",
    "func",
    "fn",
    "fun",
    "function",
    "class",
    "struct",
    "enum",
    "protocol",
    "interface",
    "trait",
    "type",
    "typealias",
    "actor",
    "extension",
    "impl",
    "module",
    "namespace",
    "object",
    "record",
    "macro",
    "const",
    "let",
    "var",
    "val",
    "union",
    "mod",
    "sub",
    "@interface",
    "@implementation",
    "@protocol",
    "#define",
    "function*",
];

/// Words before a name that mean it's being used, not defined (`CodeLookup.users`).
const USERS: &[&str] = &[
    "return", "await", "yield", "throw", "new", "else", "case", "print", "echo", "assert", "not",
    "and", "or", "in", "is", "do", "go", "defer", "try", "catch", "if", "while", "for", "typeof",
    "delete", "raise", "import", "from",
];

/// How comments and docstrings start (`CodeLookup.commentStarts`).
const COMMENT_STARTS: &[&str] = &["//", "#", "/*", "*", "--", "\"\"\"", "'''", "<!--", ";"];

/// `ASCII identifier, then any number of ".", "::", "->" or "#" and another`: the regex of `identifier`, by hand.
fn is_identifier_chain(name: &str) -> bool {
    let bytes = name.as_bytes();
    let start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b'$';
    let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut at = 0;
    loop {
        if at >= bytes.len() || !start(bytes[at]) {
            return false;
        }
        while at < bytes.len() && part(bytes[at]) {
            at += 1;
        }
        if at == bytes.len() {
            return true;
        }
        let rest = &bytes[at..];
        at += if rest.starts_with(b"::") || rest.starts_with(b"->") {
            2
        } else if rest[0] == b'.' || rest[0] == b'#' {
            1
        } else {
            return false;
        };
    }
}

/// The words keyword search keeps a name from code as ("quantize_row_q8_0_ref" → quantize row q8 0 ref, as one
/// phrase), when the query is one: snake_case, camelCase, dotted, or with digits. `None` for words anyone would say
/// ("retry", "Renamer"), which are searched as words and by meaning.
pub fn identifier(query: &str) -> Option<Vec<String>> {
    let mut name = swift::trim_whitespaces_and_newlines(query);
    // `name.removeLast(2)` after `hasSuffix("()")`: the last two characters.
    let mut last_two = swift::graphemes(name).rev();
    if last_two.next() == Some(")") && last_two.next() == Some("(") {
        name = &name[..name.len() - 2];
    }
    if !is_identifier_chain(name) {
        return None;
    }
    // From here on the name is ASCII with no line break.
    let bytes = name.as_bytes();
    let camel =
        bytes[1..].iter().any(u8::is_ascii_uppercase) && bytes.iter().any(u8::is_ascii_lowercase);
    if !(camel
        || bytes
            .iter()
            .any(|b| b"_.:#$".contains(b) || b.is_ascii_digit()))
    {
        return None;
    }
    Some(
        swift::split_non_alphanumerics(&name.to_ascii_lowercase())
            .into_iter()
            .map(str::to_owned)
            .collect(),
    )
}

/// The keyword search pattern for an identifier's words: one phrase, so they match only side by side, as written.
pub fn phrase(words: &[String]) -> String {
    format!("\"{}\"", words.join(" "))
}

/// Where `name` is defined in `text` (a stretch whose first line is `first`): the line, and how surely. 2 after a word
/// that defines something (def, func, class, function, struct, #define, @implementation…) or as a C-style definition
/// (a type before it, its parameters after it, no "=" or call around it); 1 for a declaration (the same, ending in
/// ";"). `None` when the stretch only uses it.
pub fn definition(name: &str, text: &str, first: usize) -> Option<(usize, u8)> {
    let mut best: Option<(usize, u8)> = None;
    for (offset, line) in swift::split_lines(text).into_iter().enumerate() {
        for (from, to) in occurrences(name, line) {
            let before = swift::trim_whitespaces(&line[..from]);
            let after = swift::trim_whitespaces(&line[to..]);
            let strength = definition_strength(before, after, line);
            if strength > best.map_or(0, |b| b.1) {
                best = Some((first + offset, strength));
            }
            if strength == 2 {
                return best;
            }
        }
    }
    best
}

/// A word that starts a definition ("def", "func", "class", "@implementation"…).
pub fn defines_something(word: &str) -> bool {
    swift::set_contains(DEFINERS, word)
        && !["let", "var", "const", "val"]
            .iter()
            .any(|w| swift::canonical_eq(word, w))
}

fn definition_strength(before: &str, after: &str, line: &str) -> u8 {
    let previous = swift::split_whitespace_characters(before)
        .last()
        .copied()
        .unwrap_or("");
    if swift::set_contains(DEFINERS, previous) {
        return 2;
    }
    if swift::has_prefix(before, "func (") && swift::has_suffix(before, ")") {
        return 2; // a Go method
    }
    if swift::has_prefix(before, "- (") || swift::has_prefix(before, "+ (") {
        // an Objective-C method
        return if swift::has_prefix(after, ":")
            || after.is_empty()
            || swift::has_prefix(after, "{")
            || swift::has_prefix(after, ";")
        {
            2
        } else {
            0
        };
    }
    // C-style: "static void name(…) {", "struct gguf_context * name(…)", not a call or an assignment.
    let last = swift::graphemes(before).next_back();
    let ends_like_a_type = last.is_some_and(|l| {
        swift::is_letter(l)
            || swift::is_number(l)
            || ["*", "&", ">", "_", "]"]
                .iter()
                .any(|c| swift::canonical_eq(l, c))
    });
    if !swift::has_prefix(after, "(")
        || before.is_empty()
        || swift::set_contains(USERS, previous)
        || swift::graphemes(before).any(|c| {
            ["=", "(", ",", ".", "!", "?"]
                .iter()
                .any(|x| swift::canonical_eq(c, x))
        })
        || swift::contains(before, "->")
        || !ends_like_a_type
    {
        return 0;
    }
    if swift::has_suffix(swift::trim_whitespaces(line), ";") {
        1
    } else {
        2
    }
}

/// The line (from `first`) to open at for `words`: the first line with one of them that defines something ("def
/// retry_with_backoff"), else the first such line of code (not a comment), else the first such line. A word counts as
/// itself or as a part of a name (the "retry" of retryWithBackoff and retry_with_backoff). `None` when none is there.
pub fn first_line(words: &[String], text: &str, first: usize) -> Option<usize> {
    let words: Vec<String> = words
        .iter()
        .filter(|w| swift::count(w) >= 2)
        .map(|w| swift::lowercased(w))
        .collect();
    if words.is_empty() {
        return None;
    }
    let (mut first_code, mut first_any): (Option<usize>, Option<usize>) = (None, None);
    for (offset, line) in swift::split_lines(text).into_iter().enumerate() {
        if !words.iter().any(|w| has(w, line)) {
            continue;
        }
        let trimmed = swift::trim_whitespaces(line);
        if swift::split_whitespace_characters(trimmed)
            .iter()
            .take(4)
            .any(|w| defines_something(w))
        {
            return Some(first + offset);
        }
        if first_code.is_none() && !COMMENT_STARTS.iter().any(|c| swift::has_prefix(trimmed, c)) {
            first_code = Some(offset);
        }
        if first_any.is_none() {
            first_any = Some(offset);
        }
    }
    first_code.or(first_any).map(|o| first + o)
}

/// Whether `line` has `word` (lowercased) as a word or as the start of a name's part.
fn has(word: &str, line: &str) -> bool {
    let lower = swift::lowercased(line);
    let mut from = 0;
    while let Some((found, upper)) = search::range_of(&lower, word, false, from) {
        // A word or a name's part starts here: at the line's start, after something that isn't a letter or a digit, or
        // at a capital letter (camelCase). `start` is the same number of characters into `line`.
        let skipped = swift::count(&lower[..found]);
        let capital = swift::graphemes(line)
            .nth(skipped)
            .is_some_and(swift::is_uppercase);
        let after_a_separator = match swift::graphemes(&lower[..found]).next_back() {
            None => true,
            Some(before) => !swift::is_letter(before) && !swift::is_number(before),
        };
        if after_a_separator || capital {
            return true;
        }
        from = upper;
    }
    false
}

/// Where `name` is in `line` as a whole name (not a part of a longer one), whatever its case.
fn occurrences(name: &str, line: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some((lower, upper)) = search::range_of(line, name, true, from) {
        let clear_before = lower == 0
            || swift::graphemes(&line[..lower])
                .next_back()
                .is_none_or(|c| !is_name_character(c));
        let clear_after = upper == line.len()
            || swift::graphemes(&line[upper..])
                .next()
                .is_none_or(|c| !is_name_character(c));
        if clear_before && clear_after {
            found.push((lower, upper));
        }
        from = upper;
    }
    found
}

fn is_name_character(c: &str) -> bool {
    swift::is_letter(c) || swift::is_number(c) || c == "_" || c == "$"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn names_from_code() {
        assert_eq!(
            identifier("quantize_row_q8_0_ref"),
            Some(words(&["quantize", "row", "q8", "0", "ref"]))
        );
        assert_eq!(
            identifier("refreshAccessToken"),
            Some(words(&["refreshaccesstoken"]))
        );
        assert_eq!(
            identifier("DuplicateFinder"),
            Some(words(&["duplicatefinder"]))
        );
        assert_eq!(
            identifier("os.path.join"),
            Some(words(&["os", "path", "join"]))
        );
        assert_eq!(
            identifier("llama_sampler_top_k_impl()"),
            Some(words(&["llama", "sampler", "top", "k", "impl"]))
        );
    }

    #[test]
    fn words_anyone_would_say_are_not_names() {
        assert_eq!(identifier("retry"), None);
        assert_eq!(identifier("Renamer"), None);
        assert_eq!(identifier("retry with backoff"), None);
        assert_eq!(identifier("hamming distance"), None);
    }

    #[test]
    fn a_name_is_ascii_and_whole() {
        assert_eq!(identifier("  a_b \n"), Some(words(&["a", "b"])));
        assert_eq!(identifier("a_b\u{301}"), None);
        assert_eq!(identifier("a_b()\u{301}"), None);
        assert_eq!(identifier("a_b."), None);
        assert_eq!(identifier("1a_b"), None);
        assert_eq!(identifier("a::b->c#d"), Some(words(&["a", "b", "c", "d"])));
        assert_eq!(identifier("()"), None);
        assert_eq!(identifier(""), None);
    }

    fn defined(name: &str, text: &str) -> Option<usize> {
        definition(name, text, 10).map(|d| d.0)
    }

    #[test]
    fn definitions_over_uses() {
        assert_eq!(
            defined(
                "retry_with_backoff",
                "x = retry_with_backoff(f)\n\ndef retry_with_backoff(attempts=5):"
            ),
            Some(12)
        );
        assert_eq!(
            defined(
                "isMPEGTransportStream",
                "    static func isMPEGTransportStream(_ url: URL) -> Bool {"
            ),
            Some(10)
        );
        assert_eq!(
            defined(
                "refreshAccessToken",
                "  token = await refreshAccessToken();\nexport async function refreshAccessToken() {"
            ),
            Some(11)
        );
        let c = "struct gguf_context * result = gguf_init_from_reader(gr, params);\nstatic struct gguf_context * \
                 gguf_init_from_reader(const struct gguf_reader & gr, struct gguf_init_params p) {";
        assert_eq!(defined("gguf_init_from_reader", c), Some(11));
        assert_eq!(
            defined(
                "llama_sampler_top_k_impl",
                "    llama_sampler_top_k_impl(cur_p, ctx->k);\n    return;"
            ),
            None
        );
        assert_eq!(
            defined(
                "SUStandardVersionComparator",
                "@implementation SUStandardVersionComparator"
            ),
            Some(10)
        );
        assert_eq!(
            defined("Name", "func (s *Server) Name() string {"),
            Some(10)
        );
    }

    #[test]
    fn a_declaration_counts_less_than_a_definition() {
        let header =
            "GGML_API void quantize_row_q8_0_ref(const float * x, block_q8_0 * y, int64_t k);";
        assert_eq!(
            definition("quantize_row_q8_0_ref", header, 1).map(|d| d.1),
            Some(1)
        );
    }

    #[test]
    fn the_line_to_open_at() {
        let text = "import time\n\n\ndef retry_with_backoff(attempts=5):\n    pass\n";
        assert_eq!(first_line(&words(&["retry"]), text, 40), Some(43));
        assert_eq!(
            first_line(
                &words(&["backoff"]),
                "let a = 1\nfunc retryWithBackoff() {}",
                1
            ),
            Some(2)
        );
        assert_eq!(first_line(&words(&["zebra"]), text, 1), None);
        let module = "\"\"\"Retrying calls to flaky services.\"\"\"\n\nimport random\n\ndef retry_with_backoff(f):\n    pass\n";
        assert_eq!(
            first_line(&words(&["retry", "backoff"]), module, 1),
            Some(5)
        );
        assert_eq!(
            first_line(&words(&["calls"]), &format!("{module}x = calls()\n"), 1),
            Some(7)
        );
    }

    #[test]
    fn what_defines_something() {
        assert!(defines_something("def"));
        assert!(defines_something("@implementation"));
        assert!(!defines_something("let"));
        assert!(!defines_something("const"));
        assert!(!defines_something("retry"));
    }

    #[test]
    fn a_name_is_found_in_a_line_by_character() {
        assert_eq!(
            occurrences("Foo", "x foo y FOO_bar FOO"),
            vec![(2, 5), (16, 19)]
        );
        assert_eq!(
            occurrences("foo", "foo\u{301}"),
            Vec::<(usize, usize)>::new()
        );
    }
}
