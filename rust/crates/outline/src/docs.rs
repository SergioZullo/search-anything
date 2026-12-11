//! Comments turned into plain text: XML doc comments (C#), JSDoc and `///` text, Python docstrings, and the plain
//! comments above a declaration.

use crate::model::Language;
use crate::text::collapse;

/// What the comments directly above a declaration say, as plain text.
///
/// `comments` are their raw texts, nearest last. When some are doc comments only those are used; otherwise the plain
/// ones are, joined into one line. Empty when there is nothing.
pub(crate) fn from_comments(language: Language, comments: &[&str]) -> String {
    let mut doc_lines: Vec<String> = Vec::new();
    let mut plain_lines: Vec<String> = Vec::new();
    let mut any_doc = false;
    for text in comments {
        let (is_doc, lines) = comment_lines(text);
        if is_doc {
            any_doc = true;
            doc_lines.extend(lines);
        } else {
            plain_lines.extend(lines);
        }
    }
    if any_doc {
        if language == Language::CSharp {
            xml_to_text(&doc_lines.join("\n"))
        } else {
            tidy_lines(&doc_lines)
        }
    } else {
        collapse(&plain_lines.join(" "))
    }
}

/// Whether the comment is a doc comment, and its lines without the comment marks.
fn comment_lines(text: &str) -> (bool, Vec<String>) {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("/*") {
        let is_doc = rest.starts_with('*') && !rest.starts_with("*/");
        let body = rest.strip_suffix("*/").unwrap_or(rest);
        let body = body.strip_prefix('*').unwrap_or(body);
        let lines = body
            .lines()
            .map(|line| {
                let line = line.trim();
                let line = line.strip_prefix('*').unwrap_or(line);
                strip_one_space(line).trim_end().to_owned()
            })
            .collect();
        return (is_doc, lines);
    }
    if let Some(rest) = text.strip_prefix("//") {
        let is_doc = rest.starts_with('/') && !rest.starts_with("//");
        let body = if is_doc {
            &rest[1..]
        } else {
            rest.trim_start_matches('/')
        };
        return (is_doc, vec![strip_one_space(body).trim_end().to_owned()]);
    }
    if let Some(rest) = text.strip_prefix('#') {
        return (
            false,
            vec![
                strip_one_space(rest.trim_start_matches('#'))
                    .trim_end()
                    .to_owned(),
            ],
        );
    }
    (false, vec![text.to_owned()])
}

fn strip_one_space(s: &str) -> &str {
    s.strip_prefix(' ').unwrap_or(s)
}

/// Lines with the blank ones at both ends dropped and runs of blank ones made one.
fn tidy_lines(lines: &[String]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in lines {
        let line = line.trim_end();
        if line.is_empty() && out.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// A Python string literal's text without its prefix and quotes, indentation removed as `inspect.cleandoc` does.
pub(crate) fn docstring(literal: &str) -> String {
    let literal = literal.trim_start_matches(['r', 'R', 'u', 'U', 'b', 'B', 'f', 'F']);
    let inner = ["\"\"\"", "'''"]
        .iter()
        .find_map(|q| {
            literal
                .strip_prefix(q)
                .map(|rest| rest.strip_suffix(q).unwrap_or(rest))
        })
        .or_else(|| {
            ['"', '\''].iter().find_map(|q| {
                literal
                    .strip_prefix(*q)
                    .map(|rest| rest.strip_suffix(*q).unwrap_or(rest))
            })
        })
        .unwrap_or(literal);
    let mut lines = inner.lines();
    let first = lines.next().unwrap_or("").trim().to_owned();
    let rest: Vec<&str> = lines.collect();
    let indent = rest
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut all = vec![first];
    all.extend(rest.iter().map(|l| {
        l.get(indent.min(l.len())..)
            .unwrap_or("")
            .trim_end()
            .to_owned()
    }));
    tidy_lines(&all)
}

// MARK: XML documentation

/// C# XML doc text as plain text: the summary first, then one line for each parameter, type parameter, return value,
/// exception and remark, in the order written. `<see cref="A.B(int)"/>` is shown as `B`; `<inheritdoc/>` as
/// "inherits documentation".
pub(crate) fn xml_to_text(xml: &str) -> String {
    let mut out = XmlText::default();
    let mut rest = xml;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            out.text(rest);
            break;
        };
        out.text(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('>') {
            Some(close) if looks_like_tag(&after[..close]) => {
                out.tag(&after[..close]);
                rest = &after[close + 1..];
            }
            _ => {
                out.text("<");
                rest = after;
            }
        }
    }
    out.finish()
}

fn looks_like_tag(inner: &str) -> bool {
    let name = inner.trim_start_matches('/');
    name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

#[derive(Default)]
struct XmlText {
    lines: Vec<String>,
    current: String,
    /// Written before the first text of the line in progress.
    prefix: Option<String>,
    /// Open tags that start a line of their own, to end it again when they close.
    open_blocks: u32,
}

impl XmlText {
    fn text(&mut self, raw: &str) {
        let decoded = decode_entities(raw);
        let starts_space = decoded.starts_with(char::is_whitespace);
        let ends_space = decoded.ends_with(char::is_whitespace);
        let words = collapse(&decoded);
        if words.is_empty() {
            if !self.current.is_empty() && !self.current.ends_with(' ') && !decoded.is_empty() {
                self.current.push(' ');
            }
            return;
        }
        self.begin_text();
        if starts_space && !self.current.is_empty() && !self.current.ends_with(' ') {
            self.current.push(' ');
        }
        self.current.push_str(&words);
        if ends_space {
            self.current.push(' ');
        }
    }

    fn begin_text(&mut self) {
        if self.current.is_empty()
            && let Some(prefix) = self.prefix.take()
        {
            self.current.push_str(&prefix);
        }
    }

    fn end_line(&mut self) {
        let line = collapse(&self.current);
        if !line.is_empty() {
            self.lines.push(line);
        }
        self.current.clear();
        self.prefix = None;
    }

    fn inline(&mut self, shown: &str) {
        self.begin_text();
        if !self.current.is_empty() && !self.current.ends_with(' ') {
            self.current.push(' ');
        }
        self.current.push_str(shown);
    }

    fn tag(&mut self, inner: &str) {
        let closing = inner.starts_with('/');
        let self_closing = inner.ends_with('/');
        let body = inner.trim_start_matches('/').trim_end_matches('/');
        let (name, attrs) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let name = name.to_ascii_lowercase();
        let attr = |key: &str| attribute(attrs, key);
        match name.as_str() {
            "summary" => self.block(closing, String::new()),
            "remarks" => self.block(closing, "remarks: ".into()),
            "returns" => self.block(closing, "returns: ".into()),
            "value" => self.block(closing, "value: ".into()),
            "example" => self.block(closing, "example: ".into()),
            "param" => self.block(
                closing,
                format!("parameter {}: ", attr("name").unwrap_or_default()),
            ),
            "typeparam" => self.block(
                closing,
                format!("type parameter {}: ", attr("name").unwrap_or_default()),
            ),
            "exception" => self.block(
                closing,
                format!("throws {}: ", cref_name(&attr("cref").unwrap_or_default())),
            ),
            "item" => self.block(closing, "- ".into()),
            "para" | "term" | "description" => self.inline_break(),
            "see" | "seealso" if !closing => {
                if let Some(cref) = attr("cref") {
                    self.inline(&cref_name(&cref));
                } else if let Some(word) = attr("langword") {
                    self.inline(&word);
                } else if self_closing && let Some(href) = attr("href") {
                    self.inline(&href);
                }
            }
            "paramref" | "typeparamref" if !closing => {
                if let Some(n) = attr("name") {
                    self.inline(&n);
                }
            }
            "inheritdoc" => {
                self.end_line();
                let line = match attr("cref") {
                    Some(c) => format!("inherits documentation from {}", cref_name(&c)),
                    None => "inherits documentation".to_owned(),
                };
                self.lines.push(line);
            }
            _ => {}
        }
        if self_closing
            && matches!(
                name.as_str(),
                "summary" | "remarks" | "returns" | "param" | "typeparam"
            )
        {
            self.end_line();
        }
    }

    fn block(&mut self, closing: bool, prefix: String) {
        self.end_line();
        if closing {
            self.open_blocks = self.open_blocks.saturating_sub(1);
        } else {
            self.open_blocks = self.open_blocks.saturating_add(1);
            self.prefix = if prefix.is_empty() {
                None
            } else {
                Some(prefix)
            };
        }
    }

    fn inline_break(&mut self) {
        if !self.current.is_empty() && !self.current.ends_with(' ') {
            self.current.push(' ');
        }
    }

    fn finish(mut self) -> String {
        self.end_line();
        self.lines.join("\n")
    }
}

/// The value of `key="..."` or `key='...'` in the text of a tag.
fn attribute(attrs: &str, key: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let value_and_rest = &after[1..];
        let end = value_and_rest.find(quote)?;
        if name.eq_ignore_ascii_case(key) {
            return Some(decode_entities(&value_and_rest[..end]));
        }
        rest = &value_and_rest[end + 1..];
    }
    None
}

/// `T:Acme.Orders.OrderService.Find``1(System.Collections.Generic.IEnumerable{``0})` is shown as `Find`.
fn cref_name(cref: &str) -> String {
    let without_prefix = match cref.as_bytes() {
        [_, b':', ..] => &cref[2..],
        _ => cref,
    };
    let without_params = without_prefix.split('(').next().unwrap_or(without_prefix);
    let without_generics = without_params
        .split(['{', '`'])
        .next()
        .unwrap_or(without_params);
    let last = without_generics
        .rsplit('.')
        .next()
        .unwrap_or(without_generics);
    if last.is_empty() {
        without_generics.to_owned()
    } else {
        last.to_owned()
    }
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_summary_and_parameters() {
        let xml = "<summary>Does it.</summary>\n<param name=\"x\">The x.</param>\n<returns>Nothing.</returns>";
        assert_eq!(
            xml_to_text(xml),
            "Does it.\nparameter x: The x.\nreturns: Nothing."
        );
    }

    #[test]
    fn xml_cref_shows_the_last_name() {
        assert_eq!(cref_name("T:Acme.Orders.Order"), "Order");
        assert_eq!(cref_name("M:Acme.A.Find``1(System.Int32)"), "Find");
        assert_eq!(cref_name("List{T}"), "List");
    }

    #[test]
    fn xml_broken_input_is_kept_as_text() {
        assert_eq!(xml_to_text("a < b and <summary>c"), "a < b and\nc");
        assert_eq!(xml_to_text("<<<>>>"), "<<<>>>");
    }

    #[test]
    fn xml_entities_are_decoded() {
        assert_eq!(
            xml_to_text("<summary>a &lt; b &amp;&amp; c</summary>"),
            "a < b && c"
        );
    }

    #[test]
    fn docstring_is_dedented_like_inspect_cleandoc() {
        let raw = "\"\"\"Handles.\n\n    More text.\n        Indented.\n    \"\"\"";
        assert_eq!(docstring(raw), "Handles.\n\nMore text.\n    Indented.");
    }

    #[test]
    fn docstring_prefixes_and_single_quotes() {
        assert_eq!(docstring("r'raw'"), "raw");
        assert_eq!(docstring("'''x'''"), "x");
    }

    #[test]
    fn plain_comments_join_into_one_line() {
        assert_eq!(
            from_comments(Language::Rust, &["// one", "// two"]),
            "one two"
        );
    }

    #[test]
    fn doc_comments_win_over_plain_ones() {
        assert_eq!(
            from_comments(Language::Rust, &["// note", "/// the doc"]),
            "the doc"
        );
    }

    #[test]
    fn jsdoc_keeps_its_lines() {
        let doc = "/**\n * Joins things.\n * @param {string} x\n */";
        assert_eq!(
            from_comments(Language::JavaScript, &[doc]),
            "Joins things.\n@param {string} x"
        );
    }
}
