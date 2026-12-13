//! Small string helpers that behave as the Swift ones the engine uses do.

use std::borrow::Cow;

/// Foundation's `.whitespacesAndNewlines`: general category Z*, U+0009 to U+000D, U+0085. That is exactly the Unicode
/// White_Space property, which `char::is_whitespace` is.
pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(char::is_whitespace)
}

/// Foundation's `.whitespaces`: general category Zs and the tab.
fn is_inline_space(c: char) -> bool {
    matches!(
        c,
        '\t' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

pub(crate) fn trim_inline(text: &str) -> &str {
    text.trim_matches(is_inline_space)
}

/// Swift's `UInt32(text, radix:)` and its kin: an optional sign, then at least one digit. A "-" is accepted only on a
/// zero ("-0" is 0), and a "+" always, so `\'+f` and `&#x+41;` read as Swift reads them. `None` on overflow.
pub(crate) fn swift_unsigned(text: &str, radix: u32) -> Option<u32> {
    let (negative, digits) = match text.as_bytes().first()? {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| char::from(b).is_digit(radix)) {
        return None;
    }
    let value = u32::from_str_radix(digits, radix).ok()?;
    (!negative || value == 0).then_some(value)
}

/// Swift's `Int(text)`: an optional sign and ASCII digits, in 64 bits. `None` on overflow or anything else.
pub(crate) fn swift_int(text: &str) -> Option<i64> {
    text.parse::<i64>().ok()
}

/// `DocExtractor.readText`: `String(contentsOf:usedEncoding:)`, then ISO Latin-1 when that fails. The encoding sniffing
/// is a reading of Foundation, not a port of it (checked against no Swift run): a byte order mark picks UTF-8, UTF-16
/// or UTF-32 (and is dropped), anything else must be valid UTF-8, and a decoding that fails falls to Latin-1 of the
/// whole file, mark included.
pub(crate) fn read_text(data: &[u8]) -> Cow<'_, str> {
    // Valid UTF-8 without a mark is the common case, and is read in place: no copy of a file of tens of MB.
    if let Ok(text) = std::str::from_utf8(data)
        && !data.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return Cow::Borrowed(text);
    }
    Cow::Owned(sniffed(data).unwrap_or_else(|| data.iter().map(|&b| char::from(b)).collect()))
}

fn sniffed(data: &[u8]) -> Option<String> {
    if let Some(rest) = data.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE, 0x00, 0x00]) {
        return utf32(rest, u32::from_le_bytes);
    }
    if let Some(rest) = data.strip_prefix(&[0x00, 0x00, 0xFE, 0xFF]) {
        return utf32(rest, u32::from_be_bytes);
    }
    if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = data.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, u16::from_be_bytes);
    }
    std::str::from_utf8(data).ok().map(str::to_owned)
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    char::decode_utf16(pairs.iter().map(|&pair| unit(pair)))
        .collect::<Result<String, _>>()
        .ok()
}

fn utf32(bytes: &[u8], scalar: fn([u8; 4]) -> u32) -> Option<String> {
    let (quads, rest) = bytes.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    quads
        .iter()
        .map(|&quad| char::from_u32(scalar(quad)))
        .collect()
}

/// A string that is built up and read trimmed, possibly many times between two changes. Swift trims it afresh at every
/// read, and a file of stray closing tags (`</c>`, `</text:p>`) makes it read a buffer of megabytes again and again, so
/// this remembers the result until the buffer changes: the same text, without the quadratic time.
#[derive(Default)]
pub(crate) struct Buffer {
    text: String,
    trimmed: Option<(usize, usize)>,
    index: Option<Option<i64>>,
}

impl Buffer {
    pub(crate) fn push_str(&mut self, more: &str) {
        self.text.push_str(more);
        self.forget();
    }

    pub(crate) fn push(&mut self, c: char) {
        self.text.push(c);
        self.forget();
    }

    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.forget();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn forget(&mut self) {
        self.trimmed = None;
        self.index = None;
    }

    /// `trimmingCharacters(in: .whitespacesAndNewlines)`.
    pub(crate) fn trimmed(&mut self) -> &str {
        let (start, end) = *self.trimmed.get_or_insert_with(|| {
            let rest = self.text.trim_start_matches(char::is_whitespace);
            let start = self.text.len() - rest.len();
            (
                start,
                start + rest.trim_end_matches(char::is_whitespace).len(),
            )
        });
        &self.text[start..end]
    }

    /// `Int(text.trimmingCharacters(in: .whitespaces))`, as a shared-string index reads it.
    pub(crate) fn swift_index(&mut self) -> Option<i64> {
        if self.index.is_none() {
            // Whitespace only: no digits to find, and no need to walk it again.
            let found = if self.trimmed().is_empty() {
                None
            } else {
                swift_int(trim_inline(&self.text))
            };
            self.index = Some(found);
        }
        self.index.flatten()
    }
}
