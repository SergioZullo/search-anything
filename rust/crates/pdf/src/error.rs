//! Why a PDF could not be read. The messages are Swift's `ExtractError` descriptions, so a state recorded from either
//! engine reads the same.

use crate::limits::{MAX_PAGES_PER_CALL, MAX_RENDER_PIXELS};

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    /// Needs a password (`ExtractError.locked`).
    #[error("password-protected")]
    Locked,
    /// `unreadable: <why>`: "can't open PDF", "no page N".
    #[error("unreadable: {0}")]
    Unreadable(String),
    /// The PDFium library could not be loaded or used. Not about the file.
    #[error("PDFium: {0}")]
    Library(String),
    /// More pages in one call than `MAX_PAGES_PER_CALL`.
    #[error("{asked} pages in one call, more than the {MAX_PAGES_PER_CALL} it reads")]
    TooManyPages { asked: usize },
    /// A render bigger than `MAX_RENDER_PIXELS`, or none.
    #[error("render size {pixels} px is not between 1 and {MAX_RENDER_PIXELS}")]
    BadRenderSize { pixels: u32 },
    /// PDFium or the binding panicked on this file; the library is left usable.
    #[error("unreadable: PDFium failed on this file")]
    Crashed,
}

impl PdfError {
    pub(crate) fn cant_open() -> Self {
        PdfError::Unreadable("can't open PDF".to_string())
    }
}
