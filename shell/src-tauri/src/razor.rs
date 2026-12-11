//! Razor (.cshtml, .razor) split into the parts the two syntaxes we have can color: HTML for the markup, C# for the code
//! in `@{ … }`, `@code { … }`, `@functions { … }`, in `@(…)` and in the parentheses of `@if (…)`, and a class of their own
//! for the `@` words. Neither syntect nor two-face has a Razor syntax; this is a small hand-written splitter over those
//! two, and it colors what a reader looks for, not everything Razor can express (the body of `@if { … }` stays markup, and
//! the C# inside it is colored only where `@` says so).
//!
//! The regions always cover the whole text, in order, with no gaps: whatever the splitter can't make sense of (an unclosed
//! block, a lone `@`) ends up as markup or as code to the end, and nothing is ever lost.

/// What a region is colored as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Markup: the HTML syntax.
    Html,
    /// Code: the C# syntax.
    Code,
    /// `@if`, `@foreach`, `@model`, `@code`… as a keyword.
    Keyword,
    /// `@Model.Name`, `@item` as a variable.
    Variable,
    /// `@* … *@`.
    Comment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

/// Directives that are followed by a block of C# members.
const BLOCK_DIRECTIVES: &[&str] = &["code", "functions"];
/// Statements: the keyword, then C# in parentheses if there are any; the body stays markup.
const STATEMENTS: &[&str] = &["if", "else", "foreach", "for", "while", "switch", "do", "try", "catch", "finally", "lock", "using", "section"];
/// Directives that take the rest of their line as C#.
const LINE_DIRECTIVES: &[&str] = &[
    "model", "using", "inject", "page", "inherits", "implements", "layout", "namespace", "attribute", "typeparam", "rendermode",
    "preservewhitespace",
];

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The index just after the bracket that closes the one at `open` (a `{`, `(` or `[`), or the end of the text when it is
/// never closed. Strings (regular, verbatim `@"…"`, interpolated, raw `"""…"""`), characters and comments are skipped, so
/// a brace inside one doesn't count.
pub fn match_close(text: &str, open: usize) -> usize {
    let bytes = text.as_bytes();
    let mut expected: Vec<u8> = Vec::new();
    let mut at = open;
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b'{' => expected.push(b'}'),
            b'(' => expected.push(b')'),
            b'[' => expected.push(b']'),
            b'}' | b')' | b']' => {
                if expected.last() == Some(&byte) {
                    expected.pop();
                    if expected.is_empty() {
                        return at + 1;
                    }
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at += 2;
                while at < bytes.len() && !(bytes[at] == b'*' && bytes.get(at + 1) == Some(&b'/')) {
                    at += 1;
                }
                at += 2;
                continue;
            }
            b'"' => {
                if bytes[at..].starts_with(b"\"\"\"") {
                    // Raw string: to the next three quotes.
                    at += 3;
                    while at < bytes.len() && !bytes[at..].starts_with(b"\"\"\"") {
                        at += 1;
                    }
                    at += 3;
                    continue;
                }
                let verbatim = at > 0 && (bytes[at - 1] == b'@' || (at > 1 && bytes[at - 2] == b'@' && bytes[at - 1] == b'$'));
                at += 1;
                while at < bytes.len() {
                    match bytes[at] {
                        b'\\' if !verbatim => at += 1,
                        b'"' if verbatim && bytes.get(at + 1) == Some(&b'"') => at += 1,
                        b'"' => break,
                        _ => {}
                    }
                    at += 1;
                }
            }
            b'\'' => {
                // A character literal is 'x' or '\x'; anything else (an apostrophe in markup) is just an apostrophe.
                if bytes.get(at + 1) == Some(&b'\\') && bytes.get(at + 3) == Some(&b'\'') {
                    at += 3;
                } else if let Some(next) = text[at + 1..].chars().next() {
                    if text[at + 1 + next.len_utf8()..].starts_with('\'') {
                        at += 1 + next.len_utf8();
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

/// Where the line that `from` is in ends (at its "\n", or the end of the text).
fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |at| from + at)
}

/// The word of letters, digits and underscores at `from`.
fn word_at(text: &str, from: usize) -> &str {
    let end = text.as_bytes()[from..].iter().position(|byte| !is_ident(*byte)).map_or(text.len(), |at| from + at);
    &text[from..end]
}

/// (kind, start, end) of each part.
type Parts = Vec<(Kind, usize, usize)>;

/// The parts of the Razor that starts with the `@` at `at`: (kind, start, end) in order, from `at` on, and where the Razor
/// ends. None when this `@` is not one (a space, a digit or the end follows it).
fn razor_at(text: &str, at: usize) -> Option<(Parts, usize)> {
    let bytes = text.as_bytes();
    let next = *bytes.get(at + 1)?;
    match next {
        b'*' => {
            let end = text[at + 2..].find("*@").map_or(text.len(), |found| at + 2 + found + 2);
            Some((vec![(Kind::Comment, at, end)], end))
        }
        b'{' => {
            let end = match_close(text, at + 1);
            Some((vec![(Kind::Keyword, at, at + 1), (Kind::Code, at + 1, end)], end))
        }
        b'(' => {
            let end = match_close(text, at + 1);
            Some((vec![(Kind::Variable, at, at + 1), (Kind::Code, at + 1, end)], end))
        }
        b':' => {
            Some((vec![(Kind::Keyword, at, at + 2)], at + 2))
        }
        byte if byte.is_ascii_alphabetic() || byte == b'_' => {
            let word = word_at(text, at + 1);
            let after = at + 1 + word.len();
            if BLOCK_DIRECTIVES.contains(&word) {
                let mut open = after;
                while bytes.get(open).is_some_and(|byte| byte.is_ascii_whitespace()) {
                    open += 1;
                }
                if bytes.get(open) == Some(&b'{') {
                    let end = match_close(text, open);
                    let mut parts = vec![(Kind::Keyword, at, after)];
                    if open > after {
                        parts.push((Kind::Html, after, open));
                    }
                    parts.push((Kind::Code, open, end));
                    return Some((parts, end));
                }
                return Some((vec![(Kind::Keyword, at, after)], after));
            }
            // `@using (…)` is a statement, `@using Ns` a directive.
            let mut paren = after;
            while bytes.get(paren).is_some_and(|byte| *byte == b' ' || *byte == b'\t') {
                paren += 1;
            }
            let has_paren = bytes.get(paren) == Some(&b'(');
            if STATEMENTS.contains(&word) && (has_paren || !LINE_DIRECTIVES.contains(&word)) {
                if has_paren && word != "else" && word != "do" && word != "try" && word != "finally" && word != "section" {
                    let end = match_close(text, paren);
                    let mut parts = vec![(Kind::Keyword, at, after)];
                    if paren > after {
                        parts.push((Kind::Html, after, paren));
                    }
                    parts.push((Kind::Code, paren, end));
                    return Some((parts, end));
                }
                return Some((vec![(Kind::Keyword, at, after)], after));
            }
            if LINE_DIRECTIVES.contains(&word) {
                let end = line_end(text, after);
                return Some((vec![(Kind::Keyword, at, after), (Kind::Code, after, end)], end));
            }
            // An implicit expression: @name, @Model.Name, @item.Items[0], @Html.Raw(x).
            let mut parts = vec![(Kind::Variable, at, after)];
            let mut end = after;
            loop {
                match bytes.get(end) {
                    Some(b'(') | Some(b'[') => {
                        let closed = match_close(text, end);
                        parts.push((Kind::Code, end, closed));
                        end = closed;
                    }
                    Some(b'.') if bytes.get(end + 1).is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_') => {
                        let name = word_at(text, end + 1);
                        parts.push((Kind::Variable, end, end + 1 + name.len()));
                        end += 1 + name.len();
                    }
                    _ => break,
                }
            }
            Some((parts, end))
        }
        _ => None,
    }
}

/// The text as regions: contiguous, in order, covering it all.
pub fn regions(text: &str) -> Vec<Region> {
    let bytes = text.as_bytes();
    let mut out: Vec<Region> = Vec::new();
    let mut push = |kind: Kind, start: usize, end: usize| {
        if end <= start {
            return;
        }
        match out.last_mut() {
            Some(last) if last.kind == kind && last.end == start => last.end = end,
            _ => out.push(Region { kind, start, end }),
        }
    };
    let (mut html_from, mut at) = (0, 0);
    while at < bytes.len() {
        if bytes[at] != b'@' {
            at += 1;
            continue;
        }
        // An address (a@b.c) and a doubled @@ are markup.
        if (at > 0 && bytes[at - 1].is_ascii_alphanumeric()) || bytes.get(at + 1) == Some(&b'@') {
            at += if bytes.get(at + 1) == Some(&b'@') { 2 } else { 1 };
            continue;
        }
        let Some((parts, end)) = razor_at(text, at) else {
            at += 1;
            continue;
        };
        push(Kind::Html, html_from, at);
        for (kind, start, stop) in parts {
            push(kind, start, stop);
        }
        html_from = end;
        at = end.max(at + 1);
    }
    push(Kind::Html, html_from, bytes.len());
    out
}

/// A Razor page with the constructs the splitter knows (for the tests here and in preview.rs).
#[cfg(test)]
pub const SAMPLE: &str = r#"@page "/orders/{Id:int}"
@using Shop.Billing
@model OrderViewModel
@inject IClock Clock

@* the header *@
<h1 class="title">@Model.Title</h1>
<p>Contact: sales@example.com (not Razor) and @@escaped</p>

@{
    var total = Model.Lines.Sum(l => l.Price * l.Quantity); // "not a brace }"
    var label = "Total {" + total + "}";
}

@if (Model.CanCancel)
{
    <button onclick="cancel('@Model.Id')">Cancel</button>
}
else
{
    <span>@(Model.Status + 1)</span>
}

@foreach (var line in Model.Lines)
{
    <li>@line.Name: @line.Price.ToString("C")</li>
}

@code {
    [Parameter] public int Id { get; set; }
    private string verbatim = @"a ""quoted"" {brace";

    protected override async Task OnInitializedAsync()
    {
        /* } */
        await Task.Delay(10);
    }
}

@functions {
    int Twice(int x) => x * 2;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;


    fn kinds_of(text: &str, wanted: Kind) -> Vec<&str> {
        regions(text).into_iter().filter(|region| region.kind == wanted).map(|region| &text[region.start..region.end]).collect()
    }

    #[test]
    fn regions_cover_the_text_exactly_in_order() {
        for text in [SAMPLE, "", "@", "plain", "@{", "@code", "@if (", "a@b", "@@x", "@*"] {
            let all = regions(text);
            let mut at = 0;
            for region in &all {
                assert_eq!(region.start, at, "{text:?}");
                assert!(region.end > region.start, "{text:?}");
                assert!(text.is_char_boundary(region.start) && text.is_char_boundary(region.end), "{text:?}");
                at = region.end;
            }
            assert_eq!(at, text.len(), "{text:?}");
        }
    }

    #[test]
    fn every_random_cut_of_the_sample_is_covered_without_loss_or_panic() {
        // A small deterministic generator: no dependency, the same cuts every run.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let chars: Vec<usize> = SAMPLE.char_indices().map(|(at, _)| at).chain([SAMPLE.len()]).collect();
        for _ in 0..600 {
            let (a, b) = (chars[(next() as usize) % chars.len()], chars[(next() as usize) % chars.len()]);
            let text = &SAMPLE[a.min(b)..a.max(b)];
            let rebuilt: String = regions(text).iter().map(|region| &text[region.start..region.end]).collect();
            assert_eq!(rebuilt, text);
        }
    }

    #[test]
    fn the_code_blocks_are_code() {
        let code = kinds_of(SAMPLE, Kind::Code);
        assert!(code.iter().any(|part| part.starts_with('{') && part.contains("var total") && part.trim_end().ends_with('}')));
        assert!(code.iter().any(|part| part.contains("OnInitializedAsync") && part.contains("/* } */")));
        assert!(code.iter().any(|part| part.contains("Twice")));
        assert!(code.contains(&"(Model.CanCancel)"));
        assert!(code.contains(&"(var line in Model.Lines)"));
    }

    #[test]
    fn braces_in_strings_and_comments_do_not_end_a_block() {
        let text = "@{ var s = \"}\"; var v = @\"a \"\"}\"\" b\"; // }\n /* } */ var c = '}'; }after";
        let code = kinds_of(text, Kind::Code);
        assert_eq!(code.len(), 1);
        assert!(code[0].ends_with("var c = '}'; }"), "{:?}", code[0]);
    }

    #[test]
    fn an_apostrophe_in_markup_inside_a_block_is_not_a_character() {
        let text = "@{ <p>don't stop</p> var x = 1; }tail";
        assert!(kinds_of(text, Kind::Code)[0].ends_with("var x = 1; }"));
    }

    #[test]
    fn an_unclosed_block_runs_to_the_end_and_loses_nothing() {
        let text = "<p>a</p>@code { void M() { if (x) {\n  y();\n";
        let all = regions(text);
        assert_eq!(all.last().unwrap().kind, Kind::Code);
        assert_eq!(all.last().unwrap().end, text.len());
    }

    #[test]
    fn directives_and_expressions_are_keywords_and_variables() {
        let keywords = kinds_of(SAMPLE, Kind::Keyword);
        for word in ["@page", "@using", "@model", "@inject", "@if", "@foreach", "@code", "@functions", "@"] {
            assert!(keywords.contains(&word), "{word}: {keywords:?}");
        }
        let variables = kinds_of(SAMPLE, Kind::Variable);
        assert!(variables.contains(&"@Model.Title"), "{variables:?}");
        assert!(variables.contains(&"@line.Name"), "{variables:?}");
    }

    #[test]
    fn comments_addresses_and_doubled_ats_are_not_code() {
        assert_eq!(kinds_of(SAMPLE, Kind::Comment), ["@* the header *@"]);
        let html = kinds_of(SAMPLE, Kind::Html).join("");
        assert!(html.contains("sales@example.com") && html.contains("@@escaped"));
    }

    #[test]
    fn a_directive_line_is_keyword_then_code() {
        let text = "@model Shop.OrderViewModel\n<p/>";
        assert_eq!(kinds_of(text, Kind::Keyword), ["@model"]);
        assert_eq!(kinds_of(text, Kind::Code), [" Shop.OrderViewModel"]);
    }

    #[test]
    fn using_is_a_statement_with_parentheses_and_a_directive_without() {
        assert_eq!(kinds_of("@using (var x = y) { }", Kind::Code), ["(var x = y)"]);
        assert_eq!(kinds_of("@using Foo.Bar\n", Kind::Code), [" Foo.Bar"]);
    }

    #[test]
    fn an_at_that_is_nothing_stays_markup() {
        assert_eq!(regions("a @ b 5@6 @"), vec![Region { kind: Kind::Html, start: 0, end: 11 }]);
    }

    #[test]
    fn match_close_skips_strings_and_comments() {
        assert_eq!(match_close("{ \"}\" }x", 0), 7);
        assert_eq!(match_close("( a ( b ) // )\n )x", 0), 17);
        assert_eq!(match_close("{ never", 0), 7);
    }
}
