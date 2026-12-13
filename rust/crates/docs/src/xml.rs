//! A port of Swift's `XMLScanner`: a small XML reader for the parts of Office files, which programs write. It splits at
//! every `<`, decodes only its own five entities and numeric ones, keeps namespace prefixes in names and has no
//! nesting, so a file can't drive it deep: it is a loop over bytes, and every state the readers keep is a counter.
//! (`quick-xml` would check well-formedness, expand other entities and fail where Swift reads on.)

use std::borrow::Cow;
use std::ops::Range;

use crate::text::swift_unsigned;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event<'a> {
    /// A start tag, its attributes as a range to read with `attribute`, and whether it closes itself (`<a/>`), in
    /// which case no `Close` follows.
    Open {
        name: &'a [u8],
        attributes: Range<usize>,
        empty: bool,
    },
    Close {
        name: &'a [u8],
    },
    /// Text between tags, read with `string`; `raw` for CDATA, whose `&` is a plain `&`.
    Text {
        range: Range<usize>,
        raw: bool,
    },
}

pub(crate) struct Scanner<'a> {
    bytes: &'a [u8],
    position: usize,
}

/// A tag's name without its namespace prefix ("a:t" becomes "t"): writers don't all use the same prefixes.
pub(crate) fn local(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(colon) => &name[colon + 1..],
        None => name,
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, 0x20 | 0x09 | 0x0A | 0x0D)
}

impl<'a> Scanner<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub(crate) fn next_event(&mut self) -> Option<Event<'a>> {
        let bytes = self.bytes;
        while self.position < bytes.len() {
            let start = self.position;
            if bytes[start] != b'<' {
                let length = bytes[start..]
                    .iter()
                    .position(|&b| b == b'<')
                    .unwrap_or(bytes.len() - start);
                self.position = start + length;
                return Some(Event::Text {
                    range: start..self.position,
                    raw: false,
                });
            }
            if self.starts_with(b"<![CDATA[", start) {
                let end = self.find(b"]]>", start + 9).unwrap_or(bytes.len());
                self.position = bytes.len().min(end + 3);
                return Some(Event::Text {
                    range: start + 9..end,
                    raw: true,
                });
            }
            if self.starts_with(b"<!--", start) {
                self.position = bytes
                    .len()
                    .min(self.find(b"-->", start + 4).unwrap_or(bytes.len()) + 3);
                continue;
            }
            // The tag's end: the first `>` outside quotes.
            let mut end = start + 1;
            let mut quote = 0u8;
            while end < bytes.len() {
                let byte = bytes[end];
                if quote != 0 {
                    if byte == quote {
                        quote = 0;
                    }
                } else if byte == b'"' || byte == b'\'' {
                    quote = byte;
                } else if byte == b'>' {
                    break;
                }
                end += 1;
            }
            self.position = bytes.len().min(end + 1);
            if start + 1 >= end {
                continue;
            }
            let first = bytes[start + 1];
            if first == b'?' || first == b'!' {
                continue; // declarations, DOCTYPE
            }
            let closing = first == b'/';
            let name_start = start + if closing { 2 } else { 1 };
            let mut name_end = name_start;
            while name_end < end && !is_space(bytes[name_end]) && bytes[name_end] != b'/' {
                name_end += 1;
            }
            let name = &bytes[name_start..name_end];
            if closing {
                return Some(Event::Close { name });
            }
            let empty = bytes[end - 1] == b'/';
            let attributes_end = if empty { end - 1 } else { end };
            return Some(Event::Open {
                name,
                attributes: name_end..attributes_end.max(name_end),
                empty,
            });
        }
        None
    }

    /// The value of attribute `name` among a tag's `attributes`. A name starting with ":" matches any prefix
    /// (":id" finds "r:id" but not "id").
    pub(crate) fn attribute(&self, name: &str, attributes: &Range<usize>) -> Option<String> {
        let wanted = name.as_bytes();
        let any_prefix = name.starts_with(':');
        let upper = attributes.end;
        let mut i = attributes.start;
        while i < upper {
            while i < upper && is_space(self.bytes[i]) {
                i += 1;
            }
            let key_start = i;
            while i < upper && self.bytes[i] != b'=' && !is_space(self.bytes[i]) {
                i += 1;
            }
            let key = &self.bytes[key_start..i];
            while i < upper && (is_space(self.bytes[i]) || self.bytes[i] == b'=') {
                i += 1;
            }
            if i >= upper {
                return None;
            }
            let quote = self.bytes[i];
            if quote != b'"' && quote != b'\'' {
                return None;
            }
            let value_start = i + 1;
            i = value_start;
            while i < upper && self.bytes[i] != quote {
                i += 1;
            }
            let matches = if any_prefix {
                key.len() > wanted.len() && key.ends_with(wanted)
            } else {
                key == wanted
            };
            if matches {
                return Some(self.string(value_start..i.min(upper), false).into_owned());
            }
            i += 1;
        }
        None
    }

    /// Text or an attribute's value, with `&amp;`, `&#233;` and the like decoded. Invalid UTF-8 becomes U+FFFD, as
    /// Swift's `String(decoding:as:)` makes it.
    ///
    /// Swift walks `Character`s (grapheme clusters) and this walks scalars: an `&` or `;` followed by a combining mark
    /// is one Character there and so isn't matched. Listed as a difference.
    pub(crate) fn string(&self, range: Range<usize>, raw: bool) -> Cow<'a, str> {
        let text = String::from_utf8_lossy(self.bytes.get(range).unwrap_or(&[]));
        if raw || !text.contains('&') {
            return text;
        }
        Cow::Owned(decode_entities(&text))
    }

    fn starts_with(&self, prefix: &[u8], at: usize) -> bool {
        self.bytes.get(at..at + prefix.len()) == Some(prefix)
    }

    fn find(&self, needle: &[u8], from: usize) -> Option<usize> {
        let haystack = self.bytes.get(from..)?;
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
            .map(|at| from + at)
    }
}

/// Only `amp lt gt quot apos` and `#…;` / `#x…;` (or `#X`), the `;` within twelve characters of the `&` (the `&` counts
/// as the first); anything else stays as written, `&` and all.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let semicolon = tail
            .char_indices()
            .take(12)
            .find(|&(_, c)| c == ';')
            .map(|(at, _)| at);
        let Some(semicolon) = semicolon else {
            out.push('&');
            rest = &rest[amp + 1..];
            continue;
        };
        let entity = &tail[1..semicolon];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    swift_unsigned(hex, 16).and_then(char::from_u32)
                } else if let Some(decimal) = entity.strip_prefix('#') {
                    swift_unsigned(decimal, 10).and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semicolon + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[amp + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}
