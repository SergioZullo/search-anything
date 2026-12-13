//! Spreadsheets and presentations (xlsx, pptx, ods, odp), read for their words from the XML inside their zip: a port
//! of Swift's `OfficeText`. A sheet comes out as its name, then a line per row with its cells separated by tabs; a
//! presentation as its slides in order, each followed by its speaker notes. Old binary .xls and .ppt aren't read.

use std::collections::HashMap;

use crate::error::DocError;
use crate::limits::Limits;
use crate::text::{Buffer, trim};
use crate::xml::{Event, Scanner, local};
use crate::zip::Archive;
use std::io::{Read, Seek, SeekFrom};

/// An Office file with a password is an OLE compound file holding the encrypted zip.
const OLE_SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

pub(crate) fn text<R: Read + Seek>(
    mut reader: R,
    extension: &str,
    limits: Limits,
) -> Result<String, DocError> {
    let mut head = Vec::with_capacity(OLE_SIGNATURE.len());
    // A file that can't be read or seeked is not a zip either: the archive says so below.
    let _ = reader
        .by_ref()
        .take(OLE_SIGNATURE.len() as u64)
        .read_to_end(&mut head);
    if head == OLE_SIGNATURE {
        return Err(DocError::Locked);
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| DocError::unreadable("not a zip file"))?;
    let mut zip = Archive::open(reader, limits)?;
    let mut out = Output::new(limits.max_output_bytes);
    match extension {
        "xlsx" => workbook(&mut zip, &mut out)?,
        "pptx" => presentation(&mut zip, &mut out)?,
        "ods" => spreadsheet(
            &zip.required("content.xml")?,
            &mut out,
            limits.max_row_bytes,
        ),
        _ => slides(&zip.required("content.xml")?, &mut out), // odp
    }
    Ok(trim(&out.text).to_owned())
}

// MARK: Office Open XML (xlsx, pptx)

/// A relationship: its type's URL and its target as a zip entry name.
struct Link {
    kind: String,
    target: String,
}

/// A part's relationships by id, in the order the file lists them. Swift keeps a `Dictionary`, whose order is random,
/// and picks with `links.values.first(where:)`: with several matches that is any of them. Here it is the first in the
/// file, so `first_of_kind` is the same every run. (An id listed twice keeps the place of its first and the value of
/// its last, as `links[id] = …` replaces the value.)
#[derive(Default)]
struct Links {
    list: Vec<(String, Link)>,
    by_id: HashMap<String, usize>,
}

impl Links {
    fn insert(&mut self, id: String, link: Link) {
        match self.by_id.get(&id) {
            Some(&at) => self.list[at].1 = link,
            None => {
                self.by_id.insert(id.clone(), self.list.len());
                self.list.push((id, link));
            }
        }
    }

    fn get(&self, id: &str) -> Option<&Link> {
        self.by_id.get(id).map(|&at| &self.list[at].1)
    }

    fn first_of_kind(&self, suffix: &str) -> Option<&Link> {
        self.list
            .iter()
            .map(|(_, link)| link)
            .find(|link| link.kind.ends_with(suffix))
    }
}

/// Sheets in the workbook's order, cells with their shared strings or their last computed value.
fn workbook<R: Read + Seek>(zip: &mut Archive<R>, out: &mut Output) -> Result<(), DocError> {
    let limits = zip.limits();
    let book = main_part(zip, "xl/workbook.xml")?;
    let links = relationships(&book, zip)?;
    let mut shared: Vec<String> = Vec::new();
    if let Some(part) = links
        .first_of_kind("/sharedStrings")
        .map(|link| link.target.clone())
        && let Some(xml) = zip.data(&part)?
    {
        shared = shared_strings(&xml, limits.max_shared_cost)?;
    }
    let book_xml = zip.required(&book)?;
    let mut scan = Scanner::new(&book_xml);
    let mut sheets: Vec<(String, String)> = Vec::new();
    while let Some(event) = scan.next_event() {
        if let Event::Open {
            name, attributes, ..
        } = event
            && local(name) == b"sheet"
            && let Some(id) = scan.attribute(":id", &attributes)
            && let Some(link) = links.get(&id)
            && link.kind.ends_with("/worksheet")
        {
            too_many_parts(sheets.len(), &limits)?;
            sheets.push((
                scan.attribute("name", &attributes).unwrap_or_default(),
                link.target.clone(),
            ));
        }
    }
    for (name, part) in sheets {
        if out.full() {
            break;
        }
        let Some(xml) = zip.data(&part)? else {
            continue;
        };
        out.paragraph();
        out.line(&name);
        worksheet(&xml, &shared, out, limits.max_row_bytes);
    }
    Ok(())
}

/// The table of strings cells point to: the text of each `<si>`, its runs joined, phonetic readings left out. Each is
/// kept trimmed, which is how a cell reads it, so a whitespace string that many cells point to isn't walked for each.
///
/// A `</si>` with no `<si>` open adds nothing (Swift would add the last string again for each one, and a few KB of
/// them multiplied a string into gigabytes). The table is bounded by `max_cost`: each string counts its bytes and the
/// 24 of its `String`, so 13 million `<si/>` don't become 300 MB.
fn shared_strings(xml: &[u8], max_cost: usize) -> Result<Vec<String>, DocError> {
    let mut scan = Scanner::new(xml);
    let mut strings: Vec<String> = Vec::new();
    let mut cost = 0usize;
    let mut add = |strings: &mut Vec<String>, text: &str| -> Result<(), DocError> {
        cost += text.len() + std::mem::size_of::<String>();
        if cost > max_cost {
            return Err(DocError::unreadable(format!(
                "more than {} of shared strings",
                crate::limits::size(max_cost as u64)
            )));
        }
        strings.push(text.to_owned());
        Ok(())
    };
    let mut current = String::new();
    let mut open = false;
    let mut in_text = false;
    let mut phonetic = 0i64;
    while let Some(event) = scan.next_event() {
        match event {
            Event::Open { name, empty, .. } => {
                match local(name) {
                    b"si" => {
                        current.clear();
                        open = !empty;
                    }
                    b"t" => in_text = !empty,
                    b"rPh" if !empty => phonetic += 1,
                    _ => {}
                }
                if empty && local(name) == b"si" {
                    add(&mut strings, "")?;
                }
            }
            Event::Close { name } => match local(name) {
                b"si" => {
                    if open {
                        add(&mut strings, trim(&current))?;
                        open = false;
                    }
                }
                b"t" => in_text = false,
                b"rPh" => phonetic -= 1,
                _ => {}
            },
            Event::Text { range, raw } => {
                if in_text && phonetic == 0 {
                    current.push_str(&scan.string(range, raw));
                }
            }
        }
    }
    Ok(strings)
}

fn worksheet(xml: &[u8], shared: &[String], out: &mut Output, max_row_bytes: usize) {
    let mut scan = Scanner::new(xml);
    let mut row: Vec<String> = Vec::new();
    let mut row_bytes = 0usize;
    let mut kind = String::from("n");
    let mut value = Buffer::default();
    let (mut in_value, mut inline, mut in_text) = (false, false, false);
    let mut phonetic = 0i64;
    while !out.full() {
        let Some(event) = scan.next_event() else {
            break;
        };
        match event {
            Event::Open {
                name,
                attributes,
                empty,
            } => match local(name) {
                b"row" => {
                    row.clear();
                    row_bytes = 0;
                }
                b"c" => {
                    kind = scan
                        .attribute("t", &attributes)
                        .unwrap_or_else(|| "n".to_owned());
                    value.clear();
                }
                b"v" => in_value = !empty,
                b"is" => inline = !empty,
                b"t" => in_text = !empty,
                b"rPh" if !empty => phonetic += 1,
                _ => {}
            },
            Event::Close { name } => match local(name) {
                b"row" => {
                    if !row.is_empty() {
                        out.line(&row.join("\t"));
                    }
                }
                b"c" => {
                    let shown: &str = match kind.as_str() {
                        "s" => value
                            .swift_index()
                            .and_then(|at| usize::try_from(at).ok())
                            .and_then(|at| shared.get(at))
                            .map_or("", String::as_str),
                        // TRUE/FALSE and #N/A say nothing to search for.
                        "b" | "e" => "",
                        // Numbers, dates (as day counts), strings computed by formulas.
                        _ => value.trimmed(),
                    };
                    let cell = trim(shown);
                    // A row stops collecting past the limit (see `Limits::max_row_bytes`): cells pointing at one big
                    // shared string would otherwise multiply the input.
                    if !cell.is_empty() && row_bytes < max_row_bytes {
                        row_bytes += cell.len() + 1;
                        row.push(cell.to_owned());
                    }
                }
                b"v" => in_value = false,
                b"is" => inline = false,
                b"t" => in_text = false,
                b"rPh" => phonetic -= 1,
                _ => {}
            },
            Event::Text { range, raw } => {
                if in_value || (inline && in_text && phonetic == 0) {
                    value.push_str(&scan.string(range, raw));
                }
            }
        }
    }
}

/// Slides in the presentation's order (not their file names'), each followed by its notes.
fn presentation<R: Read + Seek>(zip: &mut Archive<R>, out: &mut Output) -> Result<(), DocError> {
    let deck = main_part(zip, "ppt/presentation.xml")?;
    let links = relationships(&deck, zip)?;
    let deck_xml = zip.required(&deck)?;
    let mut scan = Scanner::new(&deck_xml);
    let mut slides: Vec<String> = Vec::new();
    while let Some(event) = scan.next_event() {
        if let Event::Open {
            name, attributes, ..
        } = event
            && local(name) == b"sldId"
            && let Some(id) = scan.attribute(":id", &attributes)
            && let Some(link) = links.get(&id)
            && link.kind.ends_with("/slide")
        {
            too_many_parts(slides.len(), &zip.limits())?;
            slides.push(link.target.clone());
        }
    }
    for slide in slides {
        if out.full() {
            break;
        }
        let Some(xml) = zip.data(&slide)? else {
            continue;
        };
        out.paragraph();
        drawing_text(&xml, out);
        let links = relationships(&slide, zip)?;
        if let Some(notes) = links.first_of_kind("/notesSlide")
            && let Some(xml) = zip.data(&notes.target)?
        {
            drawing_text(&xml, out);
        }
    }
    Ok(())
}

/// The text of a slide or notes page: `<a:t>` runs, a line per paragraph. Fields (the slide number on a notes page, a
/// date) are left out.
fn drawing_text(xml: &[u8], out: &mut Output) {
    let mut scan = Scanner::new(xml);
    let mut paragraph = String::new();
    let mut in_text = false;
    let mut field = 0i64;
    while !out.full() {
        let Some(event) = scan.next_event() else {
            break;
        };
        match event {
            Event::Open { name, empty, .. } => match local(name) {
                b"t" => in_text = !empty,
                b"br" => paragraph.push('\n'),
                b"fld" if !empty => field += 1,
                _ => {}
            },
            Event::Close { name } => match local(name) {
                b"t" => in_text = false,
                b"fld" => field -= 1,
                b"p" => {
                    let line = trim(&paragraph);
                    if !line.is_empty() {
                        out.line(line);
                    }
                    paragraph.clear();
                }
                _ => {}
            },
            Event::Text { range, raw } => {
                if in_text && field == 0 {
                    paragraph.push_str(&scan.string(range, raw));
                }
            }
        }
    }
}

/// The package's main part (`xl/workbook.xml`, `ppt/presentation.xml`) as `_rels/.rels` names it.
fn main_part<R: Read + Seek>(zip: &mut Archive<R>, default: &str) -> Result<String, DocError> {
    let links = relationships("", zip)?;
    Ok(links
        .first_of_kind("/officeDocument")
        .map_or_else(|| default.to_owned(), |link| link.target.clone()))
}

/// A part's links to other parts, by id, from the `_rels` file beside it, with their targets as zip entry names.
fn relationships<R: Read + Seek>(part: &str, zip: &mut Archive<R>) -> Result<Links, DocError> {
    let pieces: Vec<&str> = part.split('/').filter(|piece| !piece.is_empty()).collect();
    let (folder, file) = match pieces.split_last() {
        Some((file, folder)) => (folder.join("/"), *file),
        None => (String::new(), ""),
    };
    let rels = format!(
        "{}_rels/{file}.rels",
        if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        }
    );
    let mut links = Links::default();
    let Some(xml) = zip.data(&rels)? else {
        return Ok(links);
    };
    let mut scan = Scanner::new(&xml);
    while let Some(event) = scan.next_event() {
        let Event::Open {
            name, attributes, ..
        } = event
        else {
            continue;
        };
        if local(name) != b"Relationship"
            || scan.attribute("TargetMode", &attributes).as_deref() == Some("External")
        {
            continue;
        }
        let (Some(id), Some(target)) = (
            scan.attribute("Id", &attributes),
            scan.attribute("Target", &attributes),
        ) else {
            continue;
        };
        let kind = scan.attribute("Type", &attributes).unwrap_or_default();
        too_many_parts(links.list.len(), &zip.limits())?;
        let target = resolve(&target, &folder);
        // A name this long is no part of an Office file, and one kept for each of 20,000 relationships (with the folder
        // in front of each) would be a gigabyte. Left out, it names a part that isn't there: the same as Swift's miss.
        if target.len() > zip.limits().max_target_bytes {
            continue;
        }
        links.insert(id, Link { kind, target });
    }
    Ok(links)
}

/// A manifest that lists more parts than could be read anyway (`Limits::max_part_reads`) is refused as it is read, not
/// after a list of millions has been built from 64 MiB of `<sheet/>` tags.
fn too_many_parts(listed: usize, limits: &Limits) -> Result<(), DocError> {
    if listed >= limits.max_part_reads {
        return Err(DocError::unreadable(format!(
            "more than {} parts listed",
            limits.max_part_reads
        )));
    }
    Ok(())
}

/// A relationship's target as a zip entry name: absolute ones start at the package's root, others at the part's folder
/// ("../notesSlides/notesSlide1.xml" from ppt/slides).
pub(crate) fn resolve(target: &str, folder: &str) -> String {
    let mut path: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        folder
            .split('/')
            .filter(|piece| !piece.is_empty())
            .collect()
    };
    for piece in target.split('/').filter(|piece| !piece.is_empty()) {
        match piece {
            "." => {}
            ".." => {
                path.pop();
            }
            _ => path.push(piece),
        }
    }
    path.join("/")
}

// MARK: OpenDocument (ods, odp)

/// Each sheet's name, then its rows, cells separated by tabs. Comments' authors and dates are left out.
fn spreadsheet(xml: &[u8], out: &mut Output, max_row_bytes: usize) {
    let mut scan = Scanner::new(xml);
    let mut row: Vec<String> = Vec::new();
    let mut row_bytes = 0usize;
    let mut cell = Buffer::default();
    let mut paragraph = Buffer::default();
    let (mut in_cell, mut boolean) = (false, false);
    let (mut in_paragraph, mut skipped) = (0i64, 0i64);
    while !out.full() {
        let Some(event) = scan.next_event() else {
            break;
        };
        match event {
            Event::Open {
                name,
                attributes,
                empty,
            } => match local(name) {
                b"table" => {
                    out.paragraph();
                    out.line(
                        &scan
                            .attribute("table:name", &attributes)
                            .unwrap_or_default(),
                    );
                }
                b"table-row" => {
                    row.clear();
                    row_bytes = 0;
                }
                b"table-cell" | b"covered-table-cell" => {
                    // TRUE/FALSE say nothing to search for, as in xlsx.
                    boolean = scan.attribute("office:value-type", &attributes).as_deref()
                        == Some("boolean");
                    in_cell = !empty;
                    cell.clear();
                }
                b"p" | b"h" if !empty => {
                    in_paragraph += 1;
                    paragraph.clear();
                }
                b"s" | b"tab" | b"line-break" if in_paragraph > 0 => paragraph.push(' '),
                b"creator" | b"date" if !empty => skipped += 1,
                _ => {}
            },
            Event::Close { name } => match local(name) {
                b"table-row" => {
                    if !row.is_empty() {
                        out.line(&row.join("\t"));
                    }
                }
                b"table-cell" | b"covered-table-cell" => {
                    let text = cell.trimmed();
                    // The row cap of `worksheet`: stray closing tags would otherwise add the same cell again and again.
                    if !text.is_empty() && !boolean && row_bytes < max_row_bytes {
                        row_bytes += text.len() + 1;
                        row.push(text.to_owned());
                    }
                    in_cell = false;
                }
                b"p" | b"h" => {
                    in_paragraph -= 1;
                    let text = paragraph.trimmed().to_owned();
                    if text.is_empty() {
                        continue;
                    }
                    // Used once: a stray closing tag after it would otherwise add the same text again (Swift does).
                    paragraph.clear();
                    if in_cell {
                        if !cell.is_empty() {
                            cell.push(' ');
                        }
                        cell.push_str(&text);
                    } else {
                        out.line(&text);
                    }
                }
                b"creator" | b"date" => skipped -= 1,
                _ => {}
            },
            Event::Text { range, raw } => {
                if in_paragraph > 0 && skipped == 0 {
                    paragraph.push_str(&scan.string(range, raw));
                }
            }
        }
    }
}

/// Each page's text, a line per paragraph, its notes at the end of it. Page numbers and dates are left out.
fn slides(xml: &[u8], out: &mut Output) {
    let mut scan = Scanner::new(xml);
    let mut paragraph = String::new();
    let (mut in_paragraph, mut skipped) = (0i64, 0i64);
    while !out.full() {
        let Some(event) = scan.next_event() else {
            break;
        };
        match event {
            Event::Open { name, empty, .. } => match local(name) {
                b"page" => out.paragraph(),
                b"p" | b"h" if !empty => {
                    in_paragraph += 1;
                    paragraph.clear();
                }
                b"s" | b"tab" if in_paragraph > 0 => paragraph.push(' '),
                b"line-break" if in_paragraph > 0 => paragraph.push('\n'),
                b"page-number" | b"date-time" | b"creator" | b"date" if !empty => skipped += 1,
                _ => {}
            },
            Event::Close { name } => match local(name) {
                b"p" | b"h" => {
                    in_paragraph -= 1;
                    let text = trim(&paragraph);
                    if !text.is_empty() {
                        out.line(text);
                    }
                    paragraph.clear();
                }
                b"page-number" | b"date-time" | b"creator" | b"date" => skipped -= 1,
                _ => {}
            },
            Event::Text { range, raw } => {
                if in_paragraph > 0 && skipped == 0 {
                    paragraph.push_str(&scan.string(range, raw));
                }
            }
        }
    }
}

/// The text being built, a line at a time, up to `max` UTF-8 bytes.
struct Output {
    text: String,
    max: usize,
}

impl Output {
    fn new(max: usize) -> Self {
        Self {
            text: String::new(),
            max,
        }
    }

    fn full(&self) -> bool {
        self.text.len() >= self.max
    }

    /// Checked before the line goes in, so the text can be a line past `max`, as in Swift.
    fn line(&mut self, line: &str) {
        if self.full() {
            return;
        }
        self.text.push_str(line);
        self.text.push('\n');
    }

    /// A blank line between sheets or slides.
    fn paragraph(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.text.push('\n');
        }
    }
}
