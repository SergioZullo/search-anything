//! The words of a document, from its bytes, exactly as the Swift engine's portable readers produce them
//! (`Sources/DigUpKit`: `OfficeText.swift`, `Extractors.swift`, `Platform/Portable/Docs+Portable.swift`). Behaviour is
//! ported bugs included; the differences are listed in `docs/DOCUMENTS-PORT.md` and in the comments here.
//!
//! No foreign code, no process, no files: bytes in, text or a [`DocError`] out, so the caller can run it in a worker it can
//! kill. Types: xlsx pptx ods odp (`office`), docx odt (`word`), rtf (`rtf`), html htm (`html`), doc (`doc`).
//!
//! What a hostile file can cost is bounded (see `limits`): inflated bytes per zip entry and in total, the number of
//! zip entries and of parts read, and the text collected. Nothing here recurses on the file's structure.

use std::io::{Cursor, Read, Seek, SeekFrom};

mod doc;
mod error;
mod html;
mod limits;
mod office;
mod ole;
mod rtf;
mod text;
mod word;
mod xml;
mod zip;

#[cfg(test)]
mod doc_tests;
#[cfg(test)]
mod tests;

pub use error::DocError;

/// The text of a document, `extension` being its file name's extension (any case, no dot) and `data` its bytes.
///
/// `doc` is a Word 97-2003 file, read by `doc.rs` (the Swift engine reads it only with Cocoa, on the Mac). Any other type is
/// `DocError::Unsupported`.
pub fn text(extension: &str, data: &[u8]) -> Result<String, DocError> {
    text_with(extension, data, limits::Limits::DEFAULT)
}

fn text_with(extension: &str, data: &[u8], limits: limits::Limits) -> Result<String, DocError> {
    text_from(extension, Cursor::new(data), data.len() as u64, limits)
}

/// The text of a document read from `reader`, whose length is `size`: the same answer as [`text`] for the same bytes, the
/// same limits, but a zip type (xlsx, pptx, ods, odp, docx, odt) is read through `Read + Seek`, so only its central
/// directory and the parts that are needed are read, however big the file is (up to 2 GiB, `Limits::max_file_bytes`).
/// html and rtf are read whole, up to `Limits::max_text_input`.
pub fn text_from_reader<R: Read + Seek>(
    extension: &str,
    reader: R,
    size: u64,
) -> Result<String, DocError> {
    text_from(extension, reader, size, limits::Limits::DEFAULT)
}

/// The largest text part (`.xml` or `.rels`) a zip-based document (xlsx, pptx, ods, odp, docx, odt) declares, in bytes
/// (`u64::MAX` if it declares one as too big to say), from its central directory only: nothing is inflated, nothing is
/// kept per entry, and at most `Limits::max_entries` entries are looked at, so a hostile file costs a few KB here
/// whatever it declares. The most the reader may hold at once is a few times this (the part, the text made of it, the
/// copies between), so a caller that has to know whether the reader will fit in some memory can ask before it starts
/// one. `None`: the directory can't be trusted (not a zip, zip64, truncated, inconsistent): the caller must assume the
/// most, not nothing.
pub fn largest_part<R: Read + Seek>(mut reader: R) -> Option<u64> {
    zip::largest_declared_part(&mut reader)
}

fn text_from<R: Read + Seek>(
    extension: &str,
    mut reader: R,
    size: u64,
    limits: limits::Limits,
) -> Result<String, DocError> {
    // Swift lowercases the extension (`pathExtension.lowercased()`).
    match extension.to_lowercase().as_str() {
        kind @ ("xlsx" | "pptx" | "ods" | "odp") => {
            too_big_file(size, &limits)?;
            office::text(reader, kind, limits)
        }
        "docx" => {
            too_big_file(size, &limits)?;
            word::docx(reader, limits)
        }
        "odt" => {
            too_big_file(size, &limits)?;
            word::odt(reader, limits)
        }
        "rtf" => {
            let data = whole(&mut reader, size, &limits)?;
            Ok(rtf::text(&text::read_text(&data)))
        }
        "html" | "htm" => {
            let data = whole(&mut reader, size, &limits)?;
            html::plain_text(&text::read_text(&data))
        }
        "doc" => {
            // A file named `.doc` that is really something else (RTF, a web page and a docx are what Word and other programs
            // save under that name) is read as what it is.
            if let Some(real) = sniff(&mut reader, size) {
                return text_from(real, reader, size, limits);
            }
            if size > limits.max_doc_file_bytes {
                return Err(DocError::unreadable(format!(
                    "{} MB, more than is read",
                    size >> 20
                )));
            }
            doc::text(reader, size, limits)
        }
        other => Err(DocError::Unsupported(other.to_owned())),
    }
}

/// What a file named `.doc` really is, from its first bytes: `rtf` (`{\rtf`), `docx` (a zip, `PK` and two more bytes; the reader
/// says if it has no `word/document.xml`) or `html` (the first byte that is not white space is `<`). `None`: a compound file
/// or anything else, for the Word reader to say. At most 512 bytes are read; the reader is left at the start.
fn sniff<R: Read + Seek>(reader: &mut R, size: u64) -> Option<&'static str> {
    let mut head = Vec::with_capacity(512);
    reader.seek(SeekFrom::Start(0)).ok()?;
    reader
        .by_ref()
        .take(size.min(512))
        .read_to_end(&mut head)
        .ok()?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    let first = head.iter().find(|b| !b.is_ascii_whitespace());
    if head.starts_with(b"{\\rtf") {
        Some("rtf")
    } else if head.starts_with(b"PK\x03\x04") {
        Some("docx")
    } else if first == Some(&b'<') {
        Some("html")
    } else {
        None
    }
}

/// A zip file past `Limits::max_file_bytes` is refused, in the words of the zip entry limit.
fn too_big_file(size: u64, limits: &limits::Limits) -> Result<(), DocError> {
    if size > limits.max_file_bytes {
        return Err(DocError::unreadable(format!(
            "{} MB, more than is read",
            size >> 20
        )));
    }
    Ok(())
}

/// html and rtf are read whole, with copies of the text while it is cleaned: past `Limits::max_text_input` they are
/// refused, in the words of the zip entry limit. At most one byte past the limit is read, whatever `size` said.
fn whole<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    limits: &limits::Limits,
) -> Result<Vec<u8>, DocError> {
    let cap = limits.max_text_input as u64;
    let too_big = |len: u64| DocError::unreadable(format!("{} MB, more than is read", len >> 20));
    if size > cap {
        return Err(too_big(size));
    }
    let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    reader
        .seek(SeekFrom::Start(0))
        .and_then(|_| reader.by_ref().take(cap + 1).read_to_end(&mut data))
        .map_err(|_| DocError::unreadable("can't read the file"))?;
    if data.len() as u64 > cap {
        return Err(too_big(data.len() as u64));
    }
    Ok(data)
}
