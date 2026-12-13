//! Reads a PDF the way the Swift engine does (Extractors+Apple.swift, PDF+Portable.swift): for each page its text,
//! whether it has to be read as an image, and on the Mac the OCR of that image; and the title.
//!
//! PDFium on every system; Apple Vision as a Mac-only extra. This is the reader only: indexing, storage and image
//! embedding are elsewhere.

mod decide;
mod error;
mod library;
mod limits;
mod ocr;
mod problem;
mod range;
mod render;
mod types;

use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::time::Instant;

pub use error::PdfError;
pub use library::library_file_name;
pub use limits::*;
pub use ocr::{available as ocr_available, text as ocr_text};
pub use problem::PageTextProblem;
pub use range::{BIG_PDF_PAGES, MAX_PAGES, PDF_STEP, clamped, later_steps, pages_to_read};
pub use render::jpeg_of;
pub use types::{Bitmap, Outcome, Page, Request, Stopped};

/// A loaded PDFium. Cheap to copy around: the library is one per process and every read goes through one lock, so two
/// readers (or two threads) take turns.
#[derive(Debug, Clone, Copy)]
pub struct PdfReader(());

impl PdfReader {
    /// Loads PDFium from the library file, or from the folder that holds it. The first successful load in the process
    /// wins; later calls return a reader at once, whatever path they give.
    pub fn load(library: &Path) -> Result<PdfReader, PdfError> {
        library::load(library)?;
        Ok(PdfReader(()))
    }

    /// The number of pages.
    pub fn page_count(&self, path: &Path) -> Result<usize, PdfError> {
        library::with_document(path, |document| Ok(document.pages().len() as usize))
    }

    /// Reads the pages of `request` in order and hands each to `each` as soon as it is read, so a long file never holds
    /// more than one rendered page. `each` runs while the document is open and the PDFium lock is held: it must not call
    /// back into this crate.
    ///
    /// Errors: `PdfError::Locked` for a document that needs a password, `Unreadable("can't open PDF")` for anything
    /// else that will not open, `TooManyPages` and `BadRenderSize` for a request over the limits.
    pub fn read_pages(
        &self,
        path: &Path,
        request: &Request,
        each: impl FnMut(Page),
    ) -> Result<Outcome, PdfError> {
        let file = File::open(path).map_err(|_| PdfError::cant_open())?;
        self.read_pages_of(file, request, each)
    }

    /// `read_pages` on a file that is already open, for a caller that was handed it and must not open the path again (the
    /// engine's worker is given the document as its standard input). It is read from its start, whatever its offset, and
    /// closed when the call returns.
    pub fn read_pages_of(
        &self,
        file: File,
        request: &Request,
        mut each: impl FnMut(Page),
    ) -> Result<Outcome, PdfError> {
        if request.pages.len() > MAX_PAGES_PER_CALL {
            return Err(PdfError::TooManyPages {
                asked: request.pages.len(),
            });
        }
        if request.render_pixels == 0 || request.render_pixels > MAX_RENDER_PIXELS {
            return Err(PdfError::BadRenderSize {
                pixels: request.render_pixels,
            });
        }
        let recognizer = if request.ocr { ocr::recognizer() } else { None };
        // A panic in the caller's `each` is the caller's: it is caught here only to get the document closed under the
        // lock, then raised again with `resume_unwind` once the lock is released. Only PDFium's own calls are turned into
        // `PdfError::Crashed`. The shell builds with `panic = "abort"`, where neither is caught; only the worker process
        // contains a crash.
        let mut visitor_panic = None;
        let result = library::with_file(file, |document| {
            let pages = document.pages();
            let total = pages.len() as usize;
            // Past `MAX_PAGES` nothing is read, as Swift clamps (Indexer.swift:436).
            let range = clamped(request.pages.clone(), 0..total.min(MAX_PAGES));
            let (mut dropped, mut stopped, mut text_bytes) = (Vec::new(), None, 0usize);
            for index in range.clone() {
                let started = Instant::now();
                let Ok(page) = pages.get(index as i32) else {
                    dropped.push(index + 1);
                    continue;
                };
                let (layer, layer_truncated) = library::layer_text(&page);
                let mut render = |pixels| library::render(pages, index as i32, pixels);
                let Some(found) = decide::decide(
                    &layer,
                    layer_truncated,
                    request.min_text,
                    request.render_pixels,
                    &mut render,
                    recognizer,
                ) else {
                    dropped.push(index + 1);
                    continue;
                };
                text_bytes += found.text.len() + found.garbled.as_ref().map_or(0, String::len);
                let page = Page {
                    number: index + 1,
                    text: found.text,
                    image: found.image,
                    ocr: found.ocr,
                    garbled: found.garbled,
                    truncated: found.truncated,
                    ocr_failed: found.ocr_failed,
                    elapsed: started.elapsed(),
                };
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| each(page))) {
                    visitor_panic = Some(payload);
                    break;
                }
                if let Some(stop) = text_limit(text_bytes, index, range.end) {
                    stopped = Some(stop);
                    break;
                }
            }
            Ok(Outcome {
                total,
                title: library::title(document),
                dropped,
                stopped,
            })
        });
        if let Some(payload) = visitor_panic {
            resume_unwind(payload);
        }
        result
    }

    /// Page `number` (from 1) as a picture fitted into a square of `pixels`, for a preview (Swift `renderPage`).
    pub fn render_page(&self, path: &Path, number: usize, pixels: u32) -> Result<Bitmap, PdfError> {
        let file = File::open(path).map_err(|_| PdfError::cant_open())?;
        self.render_page_of(file, number, pixels)
    }

    /// `render_page` on a file that is already open (the PDF reader's render mode is given the document as its standard
    /// input). Read from its start, closed when the call returns.
    pub fn render_page_of(
        &self,
        file: File,
        number: usize,
        pixels: u32,
    ) -> Result<Bitmap, PdfError> {
        if pixels == 0 || pixels > MAX_RENDER_PIXELS {
            return Err(PdfError::BadRenderSize { pixels });
        }
        library::with_file(file, |document| {
            let no_page = || PdfError::Unreadable(format!("no page {number}"));
            let index = number
                .checked_sub(1)
                .and_then(|i| i32::try_from(i).ok())
                .ok_or_else(no_page)?;
            document.pages().get(index).map_err(|_| no_page())?;
            library::render(document.pages(), index, pixels).ok_or_else(no_page)
        })
    }
}

/// The call ends after page `index` (0-based) when the text handed over has passed `MAX_CALL_TEXT_BYTES` and pages
/// remain before `end`.
fn text_limit(text_bytes: usize, index: usize, end: usize) -> Option<Stopped> {
    (text_bytes > MAX_CALL_TEXT_BYTES && index + 1 < end)
        .then_some(Stopped::TextLimit { next: index + 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_goes_on_while_the_text_is_under_the_limit() {
        assert_eq!(text_limit(MAX_CALL_TEXT_BYTES, 3, 10), None);
    }

    #[test]
    fn the_call_stops_after_the_page_that_passed_the_limit_and_says_where_to_go_on() {
        assert_eq!(
            text_limit(MAX_CALL_TEXT_BYTES + 1, 3, 10),
            Some(Stopped::TextLimit { next: 4 })
        );
    }

    #[test]
    fn the_last_page_passing_the_limit_is_not_a_stop() {
        assert_eq!(text_limit(MAX_CALL_TEXT_BYTES + 1, 9, 10), None);
    }
}
