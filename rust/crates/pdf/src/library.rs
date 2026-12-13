//! PDFium through `pdfium-render`: loading the library, opening a document, a page's text, its picture, the title.
//!
//! One document at a time in the whole process: PDFium is not thread-safe, so `LIBRARY` is both where the loaded library
//! lives and the lock every use goes through, as Swift's `PDFium.lock` is. The library is loaded once; the first
//! successful `load` wins and later calls (with any path) return at once.
//!
//! Which `pdfium-render` API set: the pinned build is chromium/8086 (scripts/vendor-checksums.json). The crate has no
//! `pdfium_8086`; its sets are named for the nearest binaries release it was checked against. `pdfium_8125` is the one
//! whose function list the 8086 library exports exactly: every one of its 443 `FPDF*` functions is an export of the
//! 8086 dylib (`nm -gU`) except the seven Skia, V8 and BStr ones, which the crate leaves unbound without those features,
//! and the dylib exports no `FPDF*` function the set lacks. That compares names, not signatures; the signatures are
//! checked by the tests, which load the library, open, read, render and read titles through it. The set before it
//! (`pdfium_7881`) lacks nine functions the 8086 headers declare (`FPDF_StructElement_GetRawType`,
//! `FPDFAttachment_GetDescription`, ...), so it would work too but bind less.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use pdfium_render::prelude::*;

use crate::error::PdfError;
use crate::limits::{
    MAX_BITMAP_BYTES, MAX_PAGE_CHAR_INDEXES, MAX_PAGE_TEXT_BYTES, MAX_RENDER_PIXELS,
    MAX_TITLE_BYTES,
};
use crate::types::Bitmap;

static LIBRARY: Mutex<Option<Pdfium>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Pdfium>> {
    // A panic inside PDFium is caught while the lock is held (see `with_document`), so the lock is not poisoned by one;
    // if something else did poison it, the library is still the same one.
    LIBRARY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file name of the PDFium library on this system, `libpdfium.dylib` on the Mac.
pub fn library_file_name() -> std::ffi::OsString {
    Pdfium::pdfium_platform_library_name()
}

/// Loads PDFium from `library`: the library file, or the folder that holds it under its system name.
pub(crate) fn load(library: &Path) -> Result<(), PdfError> {
    let mut slot = lock();
    if slot.is_some() {
        return Ok(());
    }
    let file: PathBuf = if library.is_dir() {
        library.join(library_file_name())
    } else {
        library.to_path_buf()
    };
    let bindings = Pdfium::bind_to_library(&file)
        .map_err(|error| PdfError::Library(format!("can't load {}: {error}", file.display())))?;
    *slot = Some(Pdfium::new(bindings));
    Ok(())
}

/// Opens `path` and runs `body` on it (see `with_file`).
pub(crate) fn with_document<T>(
    path: &Path,
    body: impl FnOnce(&PdfDocument<'_>) -> Result<T, PdfError>,
) -> Result<T, PdfError> {
    let file = File::open(path).map_err(|_| PdfError::cant_open())?;
    with_file(file, body)
}

/// Runs `body` on the document in `file`, under the one lock, with panics from PDFium's binding turned into errors. The
/// file is read from its start whatever its offset is (PDFium asks for the blocks it needs by position, so a big file is
/// never read whole, as Swift's FileReader does), and is dropped, and so closed, when the document is.
pub(crate) fn with_file<T>(
    mut file: File,
    body: impl FnOnce(&PdfDocument<'_>) -> Result<T, PdfError>,
) -> Result<T, PdfError> {
    let guard = lock();
    let pdfium = guard
        .as_ref()
        .ok_or_else(|| PdfError::Library("not loaded".to_string()))?;
    catch_unwind(AssertUnwindSafe(|| {
        file.seek(SeekFrom::Start(0))
            .map_err(|_| PdfError::cant_open())?;
        let document = pdfium
            .load_pdf_from_reader(file, None)
            .map_err(|error| match error {
                PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
                    PdfError::Locked
                }
                _ => PdfError::cant_open(),
            })?;
        body(&document)
    }))
    .unwrap_or(Err(PdfError::Crashed))
}

/// The page's text, one character at a time in PDFium's order, as `FPDFText_GetText(0, count)` gives it, and whether it
/// was cut at `MAX_PAGE_TEXT_BYTES`.
///
/// Collecting stops at the cap, and at `MAX_PAGE_CHAR_INDEXES` characters looked at (NULs add nothing to the text but
/// still cost a call), so a page of 20 million characters costs a bounded string and a bounded number of calls. What
/// PDFium itself spends parsing such a page is not bounded here: the caller's worker process, with its memory cap, is
/// the protection (see `limits.rs`).
///
/// `PdfPageText::all()` is not used: it asks PDFium for the text inside the rectangle `0,0,width,height`, which drops
/// the text of a page whose crop box does not start at the origin and anything outside the page, where P reads all of it.
pub(crate) fn layer_text(page: &PdfPage<'_>) -> (String, bool) {
    let Ok(text) = page.text() else {
        return (String::new(), false);
    };
    let chars = text.chars();
    let count = chars.len();
    let mut units = Utf16Joiner::default();
    let mut out = String::new();
    let mut truncated = count > MAX_PAGE_CHAR_INDEXES;
    for index in 0..count.min(MAX_PAGE_CHAR_INDEXES) {
        if out.len() >= MAX_PAGE_TEXT_BYTES {
            truncated = true;
            break;
        }
        let Ok(character) = chars.get(index) else {
            units.push(0xFFFD, &mut out);
            continue;
        };
        units.push(character.unicode_value(), &mut out);
    }
    units.finish(&mut out);
    (out, truncated)
}

/// Turns what `FPDFText_GetUnicode` returns into text. It returns UTF-16 code units, so a character outside the BMP
/// arrives as a high surrogate and then a low one; a half without its other half becomes U+FFFD. Also the two marks
/// PDFium puts in the text: NUL is dropped, and U+0002 (a hyphen at the end of a line) becomes "-\n" as PDFKit has it
/// (oracle, 17 pages of the Sailing log: "man-\noverboard"), so the 200-grapheme count sees the same characters as A.
#[derive(Default)]
struct Utf16Joiner {
    high: Option<u32>,
}

impl Utf16Joiner {
    fn push(&mut self, unit: u32, out: &mut String) {
        if let Some(high) = self.high.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let scalar = 0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00);
                out.push(char::from_u32(scalar).unwrap_or('\u{FFFD}'));
                return;
            }
            out.push('\u{FFFD}');
        }
        match unit {
            0xD800..=0xDBFF => self.high = Some(unit),
            0xDC00..=0xDFFF => out.push('\u{FFFD}'),
            0 => {}
            2 => out.push_str("-\n"),
            _ => out.push(char::from_u32(unit).unwrap_or('\u{FFFD}')),
        }
    }

    fn finish(&mut self, out: &mut String) {
        if self.high.take().is_some() {
            out.push('\u{FFFD}');
        }
    }
}

/// The page fitted into a square of `pixels` with white behind it and annotations drawn, as P renders it
/// (PDF+Portable.swift:52-74): `scale = pixels / max(width, height)`, each side rounded and at least 1.
///
/// The whole media box, as Swift's Mac path renders (`thumbnail(of:for: .mediaBox)`); P and PDFium alone follow the crop
/// box. The page is loaded again with its crop box set to the media box (in memory only; the file is never written).
pub(crate) fn render(pages: &PdfPages<'_>, index: i32, pixels: u32) -> Option<Bitmap> {
    if pixels == 0 || pixels > MAX_RENDER_PIXELS {
        return None;
    }
    let mut page = pages.get(index).ok()?;
    if let Ok(media) = page.boundaries().media()
        && page.boundaries().crop().ok().map(|crop| crop.bounds) != Some(media.bounds)
    {
        page.boundaries_mut().set_crop(media.bounds).ok()?;
        drop(page);
        page = pages.get(index).ok()?;
    }
    let (width, height) = (
        f64::from(page.width().value),
        f64::from(page.height().value),
    );
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    let scale = f64::from(pixels) / width.max(height);
    let w = ((width * scale).round() as u32).clamp(1, MAX_RENDER_PIXELS);
    let h = ((height * scale).round() as u32).clamp(1, MAX_RENDER_PIXELS);
    if (w as usize) * (h as usize) * 3 > MAX_BITMAP_BYTES {
        return None;
    }
    // BGRx and no byte reversal, as `FPDFBitmap_Create(w, h, 0)` and `FPDF_ANNOT` do in P.
    let config = PdfRenderConfig::new()
        .set_fixed_size(w as Pixels, h as Pixels)
        .set_format(PdfBitmapFormat::BGRx)
        .set_reverse_byte_order(false)
        .set_clear_color(PdfColor::WHITE)
        .render_annotations(true);
    let bitmap = page.render_with_config(&config).ok()?;
    if bitmap.format().ok()? != PdfBitmapFormat::BGRx
        || bitmap.width() as u32 != w
        || bitmap.height() as u32 != h
    {
        return None;
    }
    let raw = bitmap.as_raw_bytes();
    drop(bitmap);
    let stride = raw.len() / h as usize;
    if stride < w as usize * 4 {
        return None;
    }
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for row in raw.chunks_exact(stride).take(h as usize) {
        for pixel in row[..w as usize * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    Bitmap::new(w, h, rgb)
}

/// The /Title entry, P's rule: `None` when there is none or it is empty.
///
/// Swift's Mac path (A) differs for a /Title that is there and empty: it gives `Some("")`, which the prompt turns into
/// "none", where P gives `None` and the file name is used. Through `pdfium-render` the two cannot be told apart:
/// `metadata().get(Title)` returns `None` alike for a file with no /Info, one with an /Info and no /Title, and one with
/// `/Title ()` (checked 2026-12-13). Giving A's answer would mean a `CGPDFDocument` lookup, Mac only, with more `unsafe`;
/// answering `Some("")` for all three would drop the file name from every PDF without a title.
pub(crate) fn title(document: &PdfDocument<'_>) -> Option<String> {
    let tag = document.metadata().get(PdfDocumentMetadataTagType::Title)?;
    let mut value = tag.value().trim_end_matches('\0');
    if value.len() > MAX_TITLE_BYTES {
        let mut end = MAX_TITLE_BYTES;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value = &value[..end];
    }
    (!value.is_empty()).then(|| value.to_string())
}
