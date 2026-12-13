//! docx and odt without the Cocoa text system, as Swift's `Docs+Portable.swift` reads them: the XML part of the zip,
//! turned into the little HTML `plainText` reads, then into text.

use std::borrow::Cow;
use std::io::{Read, Seek};

use crate::error::DocError;
use crate::html;
use crate::limits::Limits;
use crate::zip::Archive;

pub(crate) fn docx<R: Read + Seek>(data: R, limits: Limits) -> Result<String, DocError> {
    let xml = part(data, "word/document.xml", limits)?;
    let p = html::patterns()?;
    html::plain_text(&as_html(&xml, &["w:p"], &p.docx_breaks, &p.docx_spaces))
}

pub(crate) fn odt<R: Read + Seek>(data: R, limits: Limits) -> Result<String, DocError> {
    let xml = part(data, "content.xml", limits)?;
    let p = html::patterns()?;
    html::plain_text(&as_html(
        &xml,
        &["text:p", "text:h"],
        &p.odt_breaks,
        &p.odt_spaces,
    ))
}

/// The part as text; invalid UTF-8 becomes U+FFFD, as `String(decoding:as:)` makes it.
fn part<R: Read + Seek>(data: R, name: &str, limits: Limits) -> Result<String, DocError> {
    let bytes = Archive::open(data, limits)?.required(name)?;
    // Valid UTF-8 (the usual) is taken over without a copy.
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

/// Word-processing XML as the little HTML `plain_text` reads: paragraph ends become `</p>`, breaks `<br>`, tabs and
/// spaces a space; every other tag is stripped there. (Swift's literal replace is Foundation's non-literal one, which
/// doesn't match a tag whose `>` carries a combining mark; this does. Listed as a difference.)
fn as_html<'a>(
    xml: &'a str,
    paragraphs: &[&str],
    breaks: &[regex::Regex],
    spaces: &[regex::Regex],
) -> Cow<'a, str> {
    let mut text: Cow<str> = Cow::Borrowed(xml);
    for tag in paragraphs {
        let close = format!("</{tag}>");
        if text.contains(&close) {
            text = Cow::Owned(text.replace(&close, "</p>"));
        }
    }
    for pattern in breaks {
        text = html::apply(text, pattern, "<br>");
    }
    for pattern in spaces {
        text = html::apply(text, pattern, " ");
    }
    text
}
