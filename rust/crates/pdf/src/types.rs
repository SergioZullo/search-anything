use std::time::Duration;

use crate::limits::{MIN_PAGE_TEXT, RENDER_PIXELS};

/// A rendered page: 8-bit RGB, rows packed (no padding), top row first. Both sides are at least 1 and
/// `rgb.len() == width * height * 3` always holds: the fields are private and `new` checks it, so code that hands the
/// pixels to the system (the `unsafe` in `ocr.rs`) can rely on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Bitmap {
    /// `None` when a side is zero or `rgb` is not exactly `width * height * 3` bytes.
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Option<Bitmap> {
        let size = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(3)?;
        (width > 0 && height > 0 && rgb.len() == size).then_some(Bitmap { width, height, rgb })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// `width * height * 3` bytes.
    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }
}

/// One page, as Swift's `PDFExtractor.Page` (Extractors.swift) carries it.
#[derive(Debug, Clone)]
pub struct Page {
    /// 1-based, as stored in `segments.loc`.
    pub number: usize,
    /// The text layer when it is good enough; else the OCR text if that was longer than the layer; else the short layer
    /// text; empty when `garbled` holds it.
    pub text: String,
    /// The page has to be read as an image: the rendered page (`render_pixels` long side).
    pub image: Option<Bitmap>,
    /// `text` came from OCR rather than the text layer.
    pub ocr: bool,
    /// A text layer read in glyph order (Bengali): kept for the text vector only, not for keywords.
    pub garbled: Option<String>,
    /// The page's text was cut at `MAX_PAGE_TEXT_BYTES`.
    pub truncated: bool,
    /// OCR was tried and failed for this page (Swift reads that as no text).
    pub ocr_failed: bool,
    /// How long the page took to read, for the caller to hold against `PAGE_TIME_BUDGET`.
    pub elapsed: Duration,
}

/// What to read.
#[derive(Debug, Clone)]
pub struct Request {
    /// 0-based pages, as `range::pages_to_read` gives them.
    pub pages: std::ops::Range<usize>,
    /// Graphemes a text page must have (Swift `minPageText`).
    pub min_text: usize,
    /// Long side of a rendered page.
    pub render_pixels: u32,
    /// Read rendered pages with Apple Vision where it exists. Without it, or off macOS, no page is OCR'd.
    pub ocr: bool,
}

impl Request {
    pub fn new(pages: std::ops::Range<usize>) -> Self {
        Request {
            pages,
            min_text: MIN_PAGE_TEXT,
            render_pixels: RENDER_PIXELS,
            ocr: true,
        }
    }
}

/// Why a call ended before the end of its pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The text handed over passed `MAX_CALL_TEXT_BYTES`; go on from this 0-based page.
    TextLimit { next: usize },
}

/// What a call did, besides the pages it handed over.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Pages in the document.
    pub total: usize,
    /// The /Title entry. See `library::title` for what an empty one means.
    pub title: Option<String>,
    /// 1-based numbers of pages dropped because they would not load or render, as Swift drops them.
    pub dropped: Vec<usize>,
    pub stopped: Option<Stopped>,
}
