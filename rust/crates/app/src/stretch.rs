//! What a file's bytes become: stretches with their lines, and which of them go to the encoder. Code is cut as the
//! Swift `CodeExtractor` does it (`engine::cut`), documents as `DocExtractor` does (`docchunk`). Nothing here touches
//! the disk or the model, and nothing here starts a process: the text of a document that has a reader (Office files, web
//! pages, rich text: `crawl::DOCUMENT_TYPES`) comes from `docworker`, and arrives in [`prepare_text`].

use crate::docchunk;
use crate::docworker;
use engine::kinds::{self, FileKind};
use engine::{cut, query, swift, text};

/// Most stretches one file may have: what one commit of the store takes (`store::MAX_BATCH_STRETCHES`). A document
/// past it keeps its first ones and says so, as the Swift engine does at 5,000.
pub const MAX_STRETCHES: usize = store::MAX_BATCH_STRETCHES;

/// The version of the document readers' output (the `docs` crate), part of the content key of every document that has a
/// reader. A reader that gets better is a new number, so that what it reads is a new content and not the old one's copy.
/// Nothing re-reads a file only because this changed (see `rust/DECISIONS.md`): a file is read again when it changes, or
/// when the index is made again.
pub const READER_VERSION: u32 = 1;

/// Whether the text of this file comes from a worker (a document type with a reader), not from its bytes as they are.
pub fn needs_reader(kind: FileKind, path: &str) -> bool {
    (kind == FileKind::Doc && crawl::DOCUMENT_TYPES.contains(&kinds::extension_of(path).as_str()))
        || is_pdf(kind, path)
}

/// Whether this is a PDF, which the worker reads page by page (`Indexer::read_pdf`) and not as one text.
pub fn is_pdf(kind: FileKind, path: &str) -> bool {
    kind == FileKind::Pdf && kinds::extension_of(path) == crawl::PDF_TYPE
}

/// The version of the PDF reader's output (the `pdf` crate and how pages become stretches), part of the content key of
/// every PDF, as [`READER_VERSION`] is for documents.
pub const PDF_READER_VERSION: u32 = 1;

/// What the encoder is given of a page: its first 4,000 characters (Swift `text.prefix(4000)`: characters as Swift counts
/// them, grapheme clusters). The whole page is stored, for keywords.
pub const PDF_PROMPT_CHARS: usize = 4000;

/// The variant that tells a PDF's stretches from a document's: the meaning stage reads it to cut what it encodes
/// ([`PDF_PROMPT_CHARS`]).
pub const PDF_VARIANT_PREFIX: &str = "pdf:";

/// One stretch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// First line (a document's piece number, from 1).
    pub first: u32,
    /// Last line.
    pub last: u32,
    /// The text.
    pub text: String,
    /// What goes to the encoder for it, or `None`: text with too few words is for keyword search only.
    pub prompt: Option<String>,
}

/// What a file came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    /// Stretches to store.
    Content {
        /// The title the encoder is told (the path in its repo for code).
        title: String,
        /// The stretches.
        pieces: Vec<Piece>,
        /// How many lines (or cells) the file has, for the file's note.
        note: String,
        /// Why the file is `done` with a detail (a document cut short).
        detail: Option<String>,
    },
    /// Nothing to store: skipped or failed, with the reason.
    Mark {
        /// Skipped (left out on purpose) or failed (could not be read).
        failed: bool,
        /// Why.
        reason: String,
    },
}

/// What besides the bytes decides the stretches: how they are cut and which rule of "made by a program" applied.
pub fn variant(kind: FileKind, path: &str) -> String {
    match kind {
        FileKind::Code => {
            let ext = kinds::extension_of(path);
            let shape = if ext == "ipynb" { "cells" } else { "lines" };
            let source = if kinds::is_source_extension(&ext) {
                "src"
            } else {
                "doc"
            };
            format!("code:{shape}:{source}")
        }
        FileKind::Doc if needs_reader(kind, path) => format!("doc:reader{READER_VERSION}"),
        FileKind::Pdf => format!("{PDF_VARIANT_PREFIX}reader{PDF_READER_VERSION}"),
        _ => "doc".to_owned(),
    }
}

/// Cuts the bytes of the file at `path`. `home` is the person's home folder (where the search for a repo stops).
///
/// A document type that has a reader is not cut here: its bytes are not its text. Such a file comes back as failed, with
/// words that say no reader was used, and a caller that has a worker reads it and calls [`prepare_text`] with the text.
pub fn prepare(
    kind: FileKind,
    path: &str,
    data: &[u8],
    cut_options: &cut::Options,
    home: &str,
) -> Prepared {
    match kind {
        FileKind::Code => prepare_code(path, data, cut_options, home),
        _ if needs_reader(kind, path) => Prepared::Mark {
            failed: true,
            reason: "no reader was used for this type".into(),
        },
        _ => prepare_document(path, data),
    }
}

fn prepare_code(path: &str, data: &[u8], options: &cut::Options, home: &str) -> Prepared {
    match cut::read(path, data, options, home) {
        Err(cut::ExtractError::LeftOut(why)) => Prepared::Mark {
            failed: false,
            reason: why,
        },
        Err(cut::ExtractError::Unreadable(why)) => Prepared::Mark {
            failed: true,
            reason: format!("unreadable: {why}"),
        },
        Ok(file) if file.pieces.is_empty() => Prepared::Mark {
            failed: false,
            reason: "no code".into(),
        },
        Ok(file) if file.pieces.len() > MAX_STRETCHES => Prepared::Mark {
            failed: false,
            reason: format!("over {MAX_STRETCHES} stretches"),
        },
        Ok(file) => {
            let pieces: Vec<Piece> = file
                .pieces
                .iter()
                .map(|piece| Piece {
                    first: u32::try_from(piece.first).unwrap_or(u32::MAX),
                    last: u32::try_from(piece.last).unwrap_or(u32::MAX),
                    prompt: text::has_words(&piece.text)
                        .then(|| query::prompts::document(Some(&file.title), &piece.text)),
                    text: piece.text.clone(),
                })
                .collect();
            let words = pieces.iter().filter(|p| p.prompt.is_some()).count();
            let size = match file.cells {
                Some(cells) => format!("{cells} cells"),
                None => format!("{} lines", file.lines),
            };
            let note = format!(
                "{} stretches, {size}{}",
                pieces.len(),
                if words < pieces.len() {
                    format!(", {} for keywords only", pieces.len() - words)
                } else {
                    String::new()
                }
            );
            Prepared::Content {
                title: file.title,
                pieces,
                note,
                detail: None,
            }
        }
    }
}

fn prepare_document(path: &str, data: &[u8]) -> Prepared {
    if data[..data.len().min(8000)].contains(&0) {
        return Prepared::Mark {
            failed: false,
            reason: "not text".into(),
        };
    }
    let body = match std::str::from_utf8(data) {
        Ok(text) => text.strip_prefix('\u{FEFF}').unwrap_or(text).to_owned(),
        // As the original: UTF-8, else Latin-1 (every byte is the scalar of the same value).
        Err(_) => data.iter().map(|&b| char::from(b)).collect(),
    };
    cut_document(path, &body)
}

/// The text a reader made of the document at `path`, cut as the Swift engine cuts a document (`Indexer.doc`): the same
/// chunks, title (the file's name without its extension), prose rule and cap as for a plain text file.
pub fn prepare_text(path: &str, text: &str) -> Prepared {
    cut_document(path, text)
}

/// What the pages a worker read are as stretches: one for each page that has words, `first = last =` its page number
/// (pages can be skipped, so the place is the page and not the count), the whole text of the page for keywords, and a
/// prompt for the encoder when the page has prose (Swift `hasProse`) or is a text layer in glyph order (Swift embeds those
/// as they are). The title is the PDF's own, else the file's name without its extension, as Swift's.
///
/// `total` is the file's pages; `read_to` is how many (from 1) were read, and `stopped` why the reading stopped before the
/// end, which is said as Swift says it ("read to page N, not after: ...").
pub fn prepare_pdf(
    path: &str,
    title: Option<&str>,
    pages: Vec<docworker::PdfPage>,
    total: usize,
    stopped: Option<(usize, String)>,
) -> Prepared {
    let title = match title {
        Some(title) if !title.is_empty() => title.to_owned(),
        _ => file_title(path),
    };
    let (mut images, mut ocr, mut wordless) = (0usize, 0usize, 0usize);
    let mut pieces: Vec<Piece> = Vec::new();
    let mut cut_at = None;
    for page in pages {
        if page.text.trim().is_empty() {
            continue;
        }
        if pieces.len() >= MAX_STRETCHES {
            cut_at = Some(pieces.len());
            break;
        }
        images += usize::from(page.image);
        ocr += usize::from(page.ocr);
        let prompt = (page.garbled || text::has_prose(&page.text)).then(|| {
            query::prompts::document(Some(&title), swift::prefix(&page.text, PDF_PROMPT_CHARS))
        });
        wordless += usize::from(prompt.is_none());
        pieces.push(Piece {
            first: page.number,
            last: page.number,
            prompt,
            text: page.text,
        });
    }
    if pieces.is_empty() {
        return match stopped {
            Some((_, why)) => Prepared::Mark {
                failed: true,
                reason: why,
            },
            None => Prepared::Mark {
                failed: false,
                reason: "no text".into(),
            },
        };
    }
    let mut note = format!("{} pages with text of {total}", pieces.len());
    if images > 0 {
        note.push_str(&format!(", {images} read as pictures"));
    }
    if ocr > 0 {
        note.push_str(&format!(", {ocr} by OCR"));
    }
    if wordless > 0 {
        note.push_str(&format!(", {wordless} for keywords only"));
    }
    let detail = match (stopped, cut_at) {
        (Some((read_to, why)), _) => Some(format!("read to page {read_to}, not after: {why}")),
        (None, Some(kept)) => Some(format!("the first {kept} pages with text of {total}")),
        (None, None) if total > docworker::PDF_MAX_PAGES => Some(format!(
            "the first {} of {total} pages",
            docworker::PDF_MAX_PAGES
        )),
        (None, None) => None,
    };
    Prepared::Content {
        title,
        pieces,
        note,
        detail,
    }
}

/// The file's name without its extension.
fn file_title(path: &str) -> String {
    let name = engine::swift::path::last_component(path);
    let ext = engine::swift::path::extension(path);
    if ext.is_empty() {
        name.to_owned()
    } else {
        name[..name.len() - ext.len() - 1].to_owned()
    }
}

fn cut_document(path: &str, body: &str) -> Prepared {
    let all = docchunk::chunks(body, docchunk::SIZE, docchunk::OVERLAP, MAX_STRETCHES + 1);
    if all.is_empty() {
        return Prepared::Mark {
            failed: false,
            reason: "no text".into(),
        };
    }
    let cut_short = all.len() > MAX_STRETCHES;
    let title = file_title(path);
    let pieces: Vec<Piece> = all
        .into_iter()
        .take(MAX_STRETCHES)
        .enumerate()
        .map(|(i, chunk)| {
            let number = u32::try_from(i + 1).unwrap_or(u32::MAX);
            Piece {
                first: number,
                last: number,
                prompt: text::has_prose(&chunk)
                    .then(|| query::prompts::document(Some(&title), &chunk)),
                text: chunk,
            }
        })
        .collect();
    let words = pieces.iter().filter(|p| p.prompt.is_some()).count();
    let note = format!(
        "{} chunks{}",
        pieces.len(),
        if words < pieces.len() {
            format!(", {} for keywords only", pieces.len() - words)
        } else {
            String::new()
        }
    );
    Prepared::Content {
        title,
        pieces,
        note,
        detail: cut_short.then(|| format!("the first {MAX_STRETCHES} chunks")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(source: &str) -> Prepared {
        prepare(
            FileKind::Code,
            "/home/me/proj/a.py",
            source.as_bytes(),
            &cut::Options::default(),
            "/home/me",
        )
    }

    #[test]
    fn code_gets_a_stretch_with_a_prompt_and_its_lines() {
        match code("def add(a, b):\n    return a + b\n") {
            Prepared::Content { pieces, .. } => {
                assert_eq!(pieces.len(), 1);
                assert_eq!((pieces[0].first, pieces[0].last), (1, 2));
                let prompt = pieces[0].prompt.clone().unwrap();
                assert!(prompt.starts_with("title: ") && prompt.contains(" | text: def add"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_table_of_numbers_is_for_keywords_only() {
        match code("1 2 3 4 5\n6 7 8 9 0\n") {
            Prepared::Content { pieces, .. } => assert!(pieces[0].prompt.is_none()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_private_key_is_left_out_not_failed() {
        let key = "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\n";
        assert!(matches!(code(key), Prepared::Mark { failed: false, .. }));
    }

    #[test]
    fn a_document_gets_numbered_chunks_titled_by_its_name() {
        match prepare(
            FileKind::Doc,
            "/n/Plan.md",
            b"A plan with enough words to count as prose.",
            &cut::Options::default(),
            "/",
        ) {
            Prepared::Content { title, pieces, .. } => {
                assert_eq!(title, "Plan");
                assert_eq!((pieces[0].first, pieces[0].last), (1, 1));
                assert!(pieces[0].prompt.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_document_with_a_nul_is_not_text() {
        let p = prepare(
            FileKind::Doc,
            "/n/a.txt",
            b"ab\0cd",
            &cut::Options::default(),
            "/",
        );
        assert!(matches!(p, Prepared::Mark { failed: false, .. }));
    }

    fn page(number: u32, text: &str) -> docworker::PdfPage {
        docworker::PdfPage {
            number,
            text: text.into(),
            image: false,
            ocr: false,
            garbled: false,
        }
    }

    const PROSE: &str = "The harbour lights were lit at dusk and the boats came in slowly";

    #[test]
    fn a_pdfs_pages_are_stretches_at_their_page_numbers_with_the_whole_text_and_a_cut_prompt() {
        let long = PROSE.repeat(100);
        let prepared = prepare_pdf(
            "/n/Harbour log.pdf",
            None,
            vec![page(1, PROSE), page(3, &long), page(4, "1 2 3 4 5 6 7 8")],
            4,
            None,
        );
        let Prepared::Content {
            title,
            pieces,
            note,
            detail,
        } = prepared
        else {
            panic!("{prepared:?}");
        };
        assert_eq!(title, "Harbour log");
        assert_eq!(
            pieces.iter().map(|p| (p.first, p.last)).collect::<Vec<_>>(),
            [(1, 1), (3, 3), (4, 4)]
        );
        assert_eq!(pieces[1].text, long);
        let prompt = pieces[1].prompt.clone().unwrap();
        assert_eq!(
            prompt.chars().count(),
            "title: Harbour log | text: ".chars().count() + 4000
        );
        assert!(pieces[2].prompt.is_none());
        assert_eq!(note, "3 pages with text of 4, 1 for keywords only");
        assert_eq!(detail, None);
    }

    #[test]
    fn the_pdfs_own_title_is_used_and_an_empty_one_is_not() {
        let with = |title: Option<&str>| match prepare_pdf(
            "/n/a.pdf",
            title,
            vec![page(1, PROSE)],
            1,
            None,
        ) {
            Prepared::Content { title, .. } => title,
            other => panic!("{other:?}"),
        };
        assert_eq!(with(Some("Annual notes")), "Annual notes");
        assert_eq!(with(Some("")), "a");
        assert_eq!(with(None), "a");
    }

    #[test]
    fn a_page_in_glyph_order_is_encoded_as_it_is_and_a_page_without_words_is_not_kept() {
        let garbled = docworker::PdfPage {
            garbled: true,
            image: true,
            ..page(2, "\u{9c7}\u{995}")
        };
        let Prepared::Content { pieces, .. } =
            prepare_pdf("/n/a.pdf", None, vec![page(1, "  \n "), garbled], 2, None)
        else {
            panic!()
        };
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].first, 2);
        assert!(pieces[0].prompt.is_some());
    }

    #[test]
    fn a_pdf_that_stopped_says_where_and_why_and_one_without_text_is_left_out() {
        let Prepared::Content { detail, .. } = prepare_pdf(
            "/n/a.pdf",
            None,
            vec![page(1, PROSE)],
            90,
            Some((30, "took more than 30 seconds to read".into())),
        ) else {
            panic!()
        };
        assert_eq!(
            detail.as_deref(),
            Some("read to page 30, not after: took more than 30 seconds to read")
        );
        assert!(matches!(
            prepare_pdf("/n/a.pdf", None, vec![page(1, "")], 1, None),
            Prepared::Mark { failed: false, .. }
        ));
        assert!(matches!(
            prepare_pdf("/n/a.pdf", None, Vec::new(), 90, Some((0, "x".into()))),
            Prepared::Mark { failed: true, .. }
        ));
    }

    #[test]
    fn a_pdf_with_more_pages_than_one_commit_keeps_the_first_ones_and_says_so() {
        let pages = (1..=MAX_STRETCHES as u32 + 5)
            .map(|n| page(n, PROSE))
            .collect();
        let Prepared::Content { pieces, detail, .. } =
            prepare_pdf("/n/a.pdf", None, pages, 4101, None)
        else {
            panic!()
        };
        assert_eq!(pieces.len(), MAX_STRETCHES);
        assert_eq!(
            detail.as_deref(),
            Some("the first 4096 pages with text of 4101")
        );
    }

    #[test]
    fn a_pdf_has_a_variant_of_its_own() {
        assert_eq!(variant(FileKind::Pdf, "/a/b.pdf"), "pdf:reader1");
        assert!(needs_reader(FileKind::Pdf, "/a/b.pdf"));
        assert!(!needs_reader(FileKind::Pdf, "/a/b.PDFX"));
    }

    #[test]
    fn the_variant_tells_notebooks_and_documents_from_code() {
        assert_ne!(
            variant(FileKind::Code, "/a/b.ipynb"),
            variant(FileKind::Code, "/a/b.py")
        );
        assert_ne!(
            variant(FileKind::Code, "/a/b.md"),
            variant(FileKind::Doc, "/a/b.md")
        );
    }
}
