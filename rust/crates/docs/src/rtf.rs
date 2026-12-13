//! Rich Text Format, read for its words: a port of Swift's `RTF.text`. Control words dropped (paragraphs and lines kept
//! as line breaks), escapes decoded, destination groups (fonts, colors, styles, info, pictures) skipped. Enough for
//! search.
//!
//! It never recurses and keeps no stack of groups: the depth of a skipped group is one counter, so a file of a million
//! `{` costs a million steps and no memory. Every character written comes from at least one character of the input, and
//! a control word writes one, so the output is at most four times the input in bytes and needs no limit of its own.

use std::collections::HashMap;

use crate::text::{swift_int, swift_unsigned};

/// Groups whose contents aren't text, skipped whole when one opens with `{\name`.
const SKIPPED_GROUPS: [&str; 26] = [
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "header",
    "footer",
    "headerl",
    "headerr",
    "footerl",
    "footerr",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "themedata",
    "colorschememapping",
    "datastore",
    "xmlnstbl",
    "latentstyles",
    "pgdsctbl",
    "filetbl",
    "revtbl",
    "mmathPr",
    "fldinst",
    "object",
];

/// A control word's name is cut at this many letters (Swift: `word.count < 32` while reading the name of a group's first
/// control word).
const GROUP_WORD_LENGTH: usize = 32;

/// The code page the document declares with `\ansicpgN` (the first one), as an `encoding_rs` encoding: the Windows
/// single-byte pages 874 and 1250-1258 and the multi-byte 932, 936, 949 and 950. None for no declaration or one not
/// listed, which keeps Windows-1252. This is a fix of the portable Swift path, which always reads `\'hh` as 1252 (the
/// Cocoa reader on the Mac honours the declaration and a font's `\fcharset`): an intended difference.
fn declared_encoding(rtf: &str) -> Option<&'static encoding_rs::Encoding> {
    let at = rtf.find("\\ansicpg")? + "\\ansicpg".len();
    let digits: String = rtf[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .take(6)
        .collect();
    code_page(digits.parse::<u32>().ok()?)
}

fn code_page(number: u32) -> Option<&'static encoding_rs::Encoding> {
    match number {
        874 => Some(encoding_rs::WINDOWS_874),
        1250 => Some(encoding_rs::WINDOWS_1250),
        1251 => Some(encoding_rs::WINDOWS_1251),
        1252 => None,
        1253 => Some(encoding_rs::WINDOWS_1253),
        1254 => Some(encoding_rs::WINDOWS_1254),
        1255 => Some(encoding_rs::WINDOWS_1255),
        1256 => Some(encoding_rs::WINDOWS_1256),
        1257 => Some(encoding_rs::WINDOWS_1257),
        1258 => Some(encoding_rs::WINDOWS_1258),
        932 => Some(encoding_rs::SHIFT_JIS),
        936 => Some(encoding_rs::GBK),
        949 => Some(encoding_rs::EUC_KR),
        950 => Some(encoding_rs::BIG5),
        _ => None,
    }
}

/// A font's `\fcharsetN` as the code page Windows gives it. 0 (ANSI), 1 (default) and the rest are None: the document's.
fn charset_encoding(charset: u32) -> Option<&'static encoding_rs::Encoding> {
    code_page(match charset {
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

/// The `\fcharset` of each font in the `{\fonttbl …}` (the first one), by font number, for the fonts that name a charset
/// other than ANSI.
fn font_encodings(rtf: &str) -> HashMap<i64, &'static encoding_rs::Encoding> {
    let mut fonts = HashMap::new();
    let Some(start) = rtf.find("\\fonttbl") else {
        return fonts;
    };
    // The grammar is ASCII, so bytes are enough.
    let bytes = &rtf.as_bytes()[start..];
    let (mut depth, mut i, mut font) = (0i64, 0, None);
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth <= 0 {
                    break;
                }
            }
            b'\\' => {
                let mut j = i + 1;
                let word_start = j;
                while bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
                    j += 1;
                }
                let word = &bytes[word_start..j];
                let number_start = j;
                while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                    j += 1;
                }
                let number = std::str::from_utf8(&bytes[number_start..j]).unwrap_or_default();
                match word {
                    b"f" => font = swift_int(number),
                    b"fcharset" => {
                        if let (Some(font), Some(encoding)) =
                            (font, number.parse::<u32>().ok().and_then(charset_encoding))
                        {
                            fonts.entry(font).or_insert(encoding);
                        }
                    }
                    _ => {}
                }
                i = j.max(i + 1);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    fonts
}

/// Groups deeper than this don't remember the font they were opened in: a file can nest a million, and a font table
/// entry is not worth a million stack slots. Past it the font after a `}` is the one before the last remembered group.
const FONT_STACK_LIMIT: usize = 1_000;

/// Decodes the run of `\'hh` bytes collected so far into `out`: through the declared code page (a multi-byte page needs
/// the run whole), or one by one as Windows-1252.
fn flush(bytes: &mut Vec<u8>, encoding: Option<&'static encoding_rs::Encoding>, out: &mut String) {
    match encoding {
        Some(encoding) => out.push_str(&encoding.decode_without_bom_handling(bytes).0),
        None => out.extend(bytes.iter().map(|&byte| windows_1252(byte))),
    }
    bytes.clear();
}

/// The length of the UTF-8 sequence that starts with `lead` (the input is a `&str`, so it is a valid one).
fn char_length(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xFF => 4,
        _ => 1,
    }
}

/// Read over the bytes of the text, not a copy of it as `char`s (four times its size): every character the format cares
/// about is ASCII, and a longer one is stepped over whole where Swift steps over one scalar.
pub(crate) fn text(rtf: &str) -> String {
    let document = declared_encoding(rtf);
    let fonts = font_encodings(rtf);
    let mut font: Option<i64> = None; // `\fN`, scoped by group
    let mut fonts_before: Vec<Option<i64>> = Vec::new();
    let mut run_encoding = document;
    let mut run: Vec<u8> = Vec::new(); // consecutive `\'hh` bytes, written when something else comes
    let bytes = rtf.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut skip_depth = 0u64; // inside a skipped group: its nesting depth
    let mut unicode_skip = 1i64; // \ucN: characters after \uN to skip
    let mut pending_skip = 0i64;
    while i < bytes.len() {
        let c = bytes[i];
        if !run.is_empty() && !(c == b'\\' && bytes.get(i + 1) == Some(&b'\'')) {
            flush(&mut run, run_encoding, &mut out);
        }
        if skip_depth > 0 {
            // A multi-byte character's bytes are never `{`, `}` or `\`, so stepping over them one at a time is the same.
            match c {
                b'{' => skip_depth += 1,
                b'}' => skip_depth -= 1,
                b'\\' => i += 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c {
            b'{' => {
                let mut j = i + 1;
                if bytes.get(j) == Some(&b'\\') {
                    j += 1;
                    if bytes.get(j) == Some(&b'*') {
                        // {\* …}: a destination readers may ignore
                        skip_depth = 1;
                        i = j + 1;
                        continue;
                    }
                    let word_start = j;
                    while bytes.get(j).is_some_and(u8::is_ascii_alphabetic)
                        && j - word_start < GROUP_WORD_LENGTH
                    {
                        j += 1;
                    }
                    let word = std::str::from_utf8(&bytes[word_start..j]).unwrap_or_default();
                    if SKIPPED_GROUPS.contains(&word) {
                        skip_depth = 1;
                        i = j;
                        continue;
                    }
                }
                if fonts_before.len() < FONT_STACK_LIMIT {
                    fonts_before.push(font);
                }
                i += 1;
            }
            b'}' => {
                if let Some(before) = fonts_before.pop() {
                    font = before;
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&next) = bytes.get(i) else { break };
                if next == b'\'' {
                    // \'hh: a byte in the document's code page
                    let hex = bytes
                        .get(i + 1..i + 3)
                        .and_then(|pair| std::str::from_utf8(pair).ok());
                    if let Some(byte) = hex
                        .and_then(|hex| swift_unsigned(hex, 16))
                        .and_then(|value| u8::try_from(value).ok())
                    {
                        if pending_skip > 0 {
                            pending_skip -= 1;
                        } else {
                            if run.is_empty() {
                                run_encoding =
                                    font.and_then(|f| fonts.get(&f).copied()).or(document);
                            }
                            run.push(byte);
                        }
                        i += 3;
                    } else {
                        i += 1;
                    }
                } else if next.is_ascii_alphabetic() {
                    let mut j = i;
                    while bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
                        j += 1;
                    }
                    let word = std::str::from_utf8(&bytes[i..j]).unwrap_or_default();
                    let number_start = j;
                    if bytes.get(j) == Some(&b'-') {
                        j += 1;
                    }
                    while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                        j += 1;
                    }
                    let number = std::str::from_utf8(&bytes[number_start..j]).unwrap_or_default();
                    if bytes.get(j) == Some(&b' ') {
                        j += 1; // the space ending a control word is part of it
                    }
                    match word {
                        "par" | "line" | "sect" | "page" | "row" => out.push('\n'),
                        "tab" | "cell" => out.push('\t'),
                        "emdash" => out.push('\u{2014}'),
                        "endash" => out.push('\u{2013}'),
                        "lquote" => out.push('\u{2018}'),
                        "rquote" => out.push('\u{2019}'),
                        "ldblquote" => out.push('\u{201C}'),
                        "rdblquote" => out.push('\u{201D}'),
                        "bullet" => out.push('\u{2022}'),
                        "f" => font = swift_int(number),
                        "uc" => unicode_skip = swift_int(number).unwrap_or(1),
                        "u" => {
                            // \uN is a signed 16-bit value (negative ones wrap); anything past that is a broken file.
                            if let Some(value) =
                                swift_int(number).filter(|v| (-65536..65536).contains(v))
                            {
                                let unsigned = if value < 0 { value + 65536 } else { value };
                                if let Some(scalar) =
                                    u32::try_from(unsigned).ok().and_then(char::from_u32)
                                {
                                    out.push(scalar);
                                }
                            }
                            pending_skip = unicode_skip;
                        }
                        _ => {}
                    }
                    i = j;
                } else {
                    match next {
                        b'\\' | b'{' | b'}' => out.push(char::from(next)),
                        b'~' => out.push(' '),
                        b'\n' | b'\r' => out.push('\n'),
                        _ => {} // \-, \_, \:, \| and other symbols
                    }
                    i += char_length(next);
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                let length = char_length(c);
                if pending_skip > 0 {
                    pending_skip -= 1;
                } else if let Some(text) = rtf.get(i..i + length) {
                    out.push_str(text);
                }
                i += length;
            }
        }
    }
    flush(&mut run, run_encoding, &mut out);
    out
}

/// Windows-1252's upper half; the rest is Latin-1.
fn windows_1252(byte: u8) -> char {
    let scalar = match byte {
        0x80 => 0x20AC,
        0x82 => 0x201A,
        0x83 => 0x0192,
        0x84 => 0x201E,
        0x85 => 0x2026,
        0x86 => 0x2020,
        0x87 => 0x2021,
        0x88 => 0x02C6,
        0x89 => 0x2030,
        0x8A => 0x0160,
        0x8B => 0x2039,
        0x8C => 0x0152,
        0x8E => 0x017D,
        0x91 => 0x2018,
        0x92 => 0x2019,
        0x93 => 0x201C,
        0x94 => 0x201D,
        0x95 => 0x2022,
        0x96 => 0x2013,
        0x97 => 0x2014,
        0x98 => 0x02DC,
        0x99 => 0x2122,
        0x9A => 0x0161,
        0x9B => 0x203A,
        0x9C => 0x0153,
        0x9E => 0x017E,
        0x9F => 0x0178,
        other => u32::from(other),
    };
    char::from_u32(scalar).unwrap_or(' ')
}
