//! HTML as text, a port of Swift's `DocExtractor.plainText(fromHTML:)`: "good enough for search". It drops scripts,
//! styles and comments, turns block ends into line breaks, strips the remaining tags and decodes common entities.
//! The bugs are the original's (listed in `docs/DOCUMENTS-PORT.md` section 7): entities are decoded after tags are
//! stripped, so `&lt;b&gt;` survives as `<b>`; numeric entities are decoded after named ones, so `&amp;#39;` becomes
//! `'`; `&#X41;` is not decoded; a bare `<` swallows text up to the next `>`; every blank line goes.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::{NoExpand, Regex};

use crate::error::DocError;

/// ICU's `\s`, which is what NSRegularExpression means by it: `[\t\n\f\r\p{Z}]`. The `regex` crate's `\s` is the
/// White_Space property, which also has U+000B and U+0085; ICU's does not (DOCUMENTS-PORT.md section 7, item 16).
const SPACE: &str = r"[\t\n\x0C\r\p{Z}]";

/// The named entities Swift replaces by iterating a `Dictionary`, whose order differs from run to run. Here the order
/// is fixed, and `&amp;` is last: `&amp;lt;` becomes `&lt;` (what the page said) and not `<`. With Swift's other
/// orders the same input can become `<`. The rest don't interact, so their order doesn't matter.
const ENTITIES: [(&str, &str); 10] = [
    ("&nbsp;", " "),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&quot;", "\""),
    ("&#39;", "'"),
    ("&apos;", "'"),
    ("&mdash;", "\u{2014}"),
    ("&ndash;", "\u{2013}"),
    ("&hellip;", "\u{2026}"),
    ("&amp;", "&"),
];

pub(crate) struct Patterns {
    cut: [Regex; 4],
    breaks: Regex,
    tags: Regex,
    numeric: Regex,
    inline_space: Regex,
    lines: Regex,
    /// For `word::as_html`, which shares this module's regex handling.
    pub(crate) docx_breaks: [Regex; 2],
    pub(crate) docx_spaces: [Regex; 1],
    pub(crate) odt_breaks: [Regex; 1],
    pub(crate) odt_spaces: [Regex; 2],
}

/// `<tag\b[^>]*/?>`, as `asHTML` builds it.
fn tag_pattern(tag: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!(r"<{}\b[^>]*/?>", regex::escape(tag)))
}

fn compile() -> Result<Patterns, regex::Error> {
    Ok(Patterns {
        cut: [
            Regex::new(&format!(r"(?is)<script\b.*?</script{SPACE}*>"))?,
            Regex::new(&format!(r"(?is)<style\b.*?</style{SPACE}*>"))?,
            Regex::new(r"(?s)<!--.*?-->")?,
            Regex::new(&format!(r"(?is)<head\b.*?</head{SPACE}*>"))?,
        ],
        breaks: Regex::new(r"(?i)<(br|/p|/div|/li|/h[1-6]|/tr|/section|/article)\b[^>]*>")?,
        tags: Regex::new(r"<[^>]+>")?,
        numeric: Regex::new(r"&#(x[0-9a-fA-F]+|[0-9]+);")?,
        inline_space: Regex::new(r"[ \t]+")?,
        lines: Regex::new(&format!(r"{SPACE}*\n{SPACE}*"))?,
        docx_breaks: [tag_pattern("w:br")?, tag_pattern("w:cr")?],
        docx_spaces: [tag_pattern("w:tab")?],
        odt_breaks: [tag_pattern("text:line-break")?],
        odt_spaces: [tag_pattern("text:tab")?, tag_pattern("text:s")?],
    })
}

/// The compiled patterns, once per process. A pattern that failed to compile is an error of this crate, not of the
/// document; it is reported, not hidden.
pub(crate) fn patterns() -> Result<&'static Patterns, DocError> {
    static PATTERNS: OnceLock<Result<Patterns, String>> = OnceLock::new();
    PATTERNS
        .get_or_init(|| compile().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DocError::unreadable(format!("internal error in a pattern: {e}")))
}

/// Replaces every match, keeping the text as it was (no copy) when nothing matched.
pub(crate) fn apply<'a>(text: Cow<'a, str>, pattern: &Regex, with: &str) -> Cow<'a, str> {
    match pattern.replace_all(&text, NoExpand(with)) {
        Cow::Borrowed(_) => text,
        Cow::Owned(changed) => Cow::Owned(changed),
    }
}

/// The text of `html`. At most the input, the text before a step and the text after it are alive together, and a step
/// that finds nothing copies nothing.
pub(crate) fn plain_text(html: &str) -> Result<String, DocError> {
    let p = patterns()?;
    let mut text: Cow<str> = Cow::Borrowed(html);
    for pattern in &p.cut {
        text = apply(text, pattern, " ");
    }
    text = apply(text, &p.breaks, "\n");
    text = apply(text, &p.tags, " ");
    for (entity, character) in ENTITIES {
        if text.contains(entity) {
            text = Cow::Owned(text.replace(entity, character));
        }
    }
    let text = decode_numeric_entities(p, text);
    let text = apply(text, &p.inline_space, " ");
    let text = apply(text, &p.lines, "\n");
    // Trimmed in place: a second copy of a text of tens of MB would be the peak.
    let mut text = text.into_owned();
    text.truncate(text.trim_end_matches(char::is_whitespace).len());
    let leading = text.len() - text.trim_start_matches(char::is_whitespace).len();
    text.drain(..leading);
    Ok(text)
}

/// `&#233;` and `&#xE9;` (lowercase `x` only). A value that isn't a Unicode scalar, or doesn't fit 32 bits, becomes a
/// space.
fn decode_numeric_entities<'a>(p: &Patterns, text: Cow<'a, str>) -> Cow<'a, str> {
    if !text.contains("&#") {
        return text;
    }
    if !p.numeric.is_match(&text) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in p.numeric.captures_iter(&text) {
        let (Some(whole), Some(code)) = (found.get(0), found.get(1)) else {
            continue;
        };
        let code = code.as_str();
        let value = match code.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => code.parse::<u32>().ok(),
        };
        out.push_str(&text[last..whole.start()]);
        out.push(value.and_then(char::from_u32).unwrap_or(' '));
        last = whole.end();
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}
