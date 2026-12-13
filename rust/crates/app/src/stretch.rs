//! What a file's bytes become: stretches with their lines, and which of them go to the encoder. Code is cut as the
//! Swift `CodeExtractor` does it (`engine::cut`), documents as `DocExtractor` does (`docchunk`). Nothing here touches
//! the disk or the model, and nothing here starts a process: the text of a document that has a reader (Office files, web
//! pages, rich text: `crawl::DOCUMENT_TYPES`) comes from `docworker`, and arrives in [`prepare_text`].

use crate::docchunk;
use engine::kinds::{self, FileKind};
use engine::{cut, query, text};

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
    kind == FileKind::Doc && crawl::DOCUMENT_TYPES.contains(&kinds::extension_of(path).as_str())
}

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

fn cut_document(path: &str, body: &str) -> Prepared {
    let all = docchunk::chunks(body, docchunk::SIZE, docchunk::OVERLAP, MAX_STRETCHES + 1);
    if all.is_empty() {
        return Prepared::Mark {
            failed: false,
            reason: "no text".into(),
        };
    }
    let cut_short = all.len() > MAX_STRETCHES;
    let title = {
        let name = engine::swift::path::last_component(path);
        let ext = engine::swift::path::extension(path);
        if ext.is_empty() {
            name.to_owned()
        } else {
            name[..name.len() - ext.len() - 1].to_owned()
        }
    };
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
