//! Every number that bounds this crate, each with its reason. Swift's own constants are in `range.rs`.

use std::time::Duration;

/// Pages one call may read. Swift never asks for more than 50 in one call (a PDF of up to `BIG_PDF_PAGES` is read whole,
/// a longer one in steps of `PDF_STEP`); this is four times that. Memory does not grow with it, because each page is
/// handed over and dropped (measured flat, 127 MB in one call of 120 pages against 134 MB in steps of 30, 2026-12-13);
/// time does. Measured on an Apple-silicon Mac: 0.28 s a page when every page is rendered and read by Vision (slowest
/// 0.56 s), 0.67 to 0.76 s for a scan, so 200 pages take one to two and a half minutes, far under Swift's 15 minutes
/// for a whole file.
pub const MAX_PAGES_PER_CALL: usize = 200;

/// The longest side of a rendered page, in pixels: 1400 normally, 2000 for the Arabic re-read, and up to 2048 for a
/// preview (Swift's render op clamps its request to 2048). Anything larger is refused, so one bad argument cannot ask for
/// a gigabyte.
pub const MAX_RENDER_PIXELS: u32 = 2048;

/// The most bytes a rendered page may take as the 3-byte RGB it is handed over in: 2048 x 2048 x 3 = 12,582,912 (a US
/// Letter page at 1400 takes 1082 x 1400 x 3 = 4.5 MB; a square one 5.9 MB). While it renders, PDFium's own 4-byte
/// bitmap and the 4-byte copy `pdfium-render` makes of it are alive too: 11 bytes a pixel at the peak, so up to 46 MB at
/// 2048 x 2048. Measured: rendering 120 Letter pages one after the other peaked at 17.7 MB against 4.4 MB for text only.
pub const MAX_BITMAP_BYTES: usize = (MAX_RENDER_PIXELS as usize) * (MAX_RENDER_PIXELS as usize) * 3;

/// The most text kept from one page, in bytes. Swift embeds the first 4000 characters of a page and indexes all of it.
/// The oracle PDFs' pages are 0.2 to 0.5 KB (measured); a full page of small print is about 10 KB and a crowded table
/// or index page under 60 KB (estimates). 1 MiB is some twenty times that. A grapheme cluster has no upper size in Unicode, so
/// 4000 of them could in theory pass 1 MiB, but no real page does; a page made to be huge is cut at a character
/// boundary and says so (`Page::truncated`).
pub const MAX_PAGE_TEXT_BYTES: usize = 1 << 20;

/// The most characters looked at on one page. Text is collected only up to `MAX_PAGE_TEXT_BYTES`, but characters that add
/// nothing (NULs) still cost a call each, so the walk is bounded as well: twice the byte cap.
///
/// What this does not bound: PDFium parses the whole page before the first character can be asked for. An audit file of
/// 21 KB that expands to 20 million characters on one page took PDFium seconds and gigabytes before this crate saw any
/// of it. That cannot be limited in-process; the caller's worker process, with its memory cap and its watchdog, is the
/// protection.
pub const MAX_PAGE_CHAR_INDEXES: usize = 2 * MAX_PAGE_TEXT_BYTES;

/// The most bytes of a title kept. It goes into every prompt ("title: ... | text: ..."); Swift's prompt has no cap, but a
/// title over a few KB is not a title. 1 KiB is about 200 words, far past any real title; a longer one is cut at a
/// character boundary.
pub const MAX_TITLE_BYTES: usize = 1024;

/// The most page text one call may hand over, in bytes. Swift's biggest call is 50 pages, about 25 KB of prose or at
/// most a few MB of crowded pages; 16 MiB is 16 whole 1 MiB pages. When it is passed, the call ends after the page that
/// passed it and says where to go on (`Stopped::TextLimit`).
pub const MAX_CALL_TEXT_BYTES: usize = 16 << 20;

/// How long one page should take at most. PDFium cannot be interrupted, so this is for the caller to enforce (each page
/// says how long it took, `Page::elapsed`, and the caller's watchdog can stop the helper). Measured 2026-12-13 on an
/// Apple-silicon Mac: 0.2 ms for a text page, 2 ms to render one, 0.28 s on average with Vision on every page, 0.76 s
/// for the scan (the first page also loads Vision). 30 s is forty times the slowest, so only a stuck page passes it.
pub const PAGE_TIME_BUDGET: Duration = Duration::from_secs(30);

/// Fewer graphemes than this on a page and the rendered page is read as well (Swift `minPageText`).
pub const MIN_PAGE_TEXT: usize = 200;

/// The long side of a rendered page for the picture and for OCR (Swift `renderPixels`).
pub const RENDER_PIXELS: u32 = 1400;

/// The long side for the second reading of a page whose Arabic lost letters (macOS 15 and later).
pub const ARABIC_RENDER_PIXELS: u32 = 2000;

/// The most bytes of the JPEG of a page picture. A page of text at quality 80 took 5.7 KB at 300 px, 46 KB at 1024 px and 135 KB at 2048 px
/// (page 5 of the testbed's Sailing log, 2026-12-13, release build). A page that is a photograph at full size is the worst
/// case, about a tenth of its 12.6 MB of RGB (estimated, not measured). 4 MiB is some thirty times the text page and above
/// that estimate; a picture that comes out larger is an error, not a truncated file.
pub const MAX_JPEG_BYTES: usize = 4 << 20;

/// The JPEG quality of a page picture, 1 to 100. 80 keeps small print legible and is about a third the size of 95.
pub const JPEG_QUALITY: u8 = 80;
