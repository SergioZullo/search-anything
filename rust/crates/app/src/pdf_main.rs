//! `search-anything-pdf`: reads pages of one PDF and answers with one frame. It is the only program of the app that loads
//! PDFium, and it is a program of its own so that the entitlement that lets it do so (`scripts/pdf.entitlements`: library
//! validation is off) is not the engine's. It reads one file that is already open (its stdin, as for the engine's own
//! `extract` workers: `docworker::take_stdin_as_worker`), loads nothing but the PDFium it is told of, and writes the
//! answer to stdout.
//!
//! `search-anything-pdf <milliseconds> <pdfium> <from> <to>`: the pages `from..to` (0-based) of the file given as stdin,
//! answered as one frame tagged `P` (`docworker::PdfPages`), or `E` and the reader's words for a file that cannot be read.
//! Exit codes as for `docworker::serve`: 0 for a frame, 1 for none (PDFium would not load, a descriptor or a write failed:
//! not the file's doing), 2 for bad arguments, `docworker::EXIT_ORPHAN` when its parent is gone or its deadline has passed.

use app::docworker::{self, PdfPage, PdfPages};
use std::time::Duration;

/// Reads pages `from..to` of `file`. `None` for a library that would not load (the machine's trouble, not the file's).
fn read(file: std::fs::File, library: &str, from: usize, to: usize) -> Option<Vec<u8>> {
    let reader = pdf::PdfReader::load(std::path::Path::new(library)).ok()?;
    let mut read = PdfPages::default();
    let mut request = pdf::Request::new(from..to);
    request.ocr = true;
    let outcome = reader.read_pages_of(file, &request, |page| {
        let garbled = page.garbled.is_some();
        read.pages.push(PdfPage {
            number: u32::try_from(page.number).unwrap_or(u32::MAX),
            image: page.image.is_some(),
            ocr: page.ocr,
            garbled,
            text: page.garbled.unwrap_or(page.text),
        });
    });
    match outcome {
        Ok(outcome) => {
            read.total = u32::try_from(outcome.total).unwrap_or(u32::MAX);
            read.title = outcome.title;
            read.next = match outcome.stopped {
                Some(pdf::Stopped::TextLimit { next }) => u32::try_from(next).ok(),
                None => None,
            };
            Some(docworker::pdf_frame(&read))
        }
        Err(pdf::PdfError::Library(_)) => None,
        Err(error) => Some(docworker::error_frame(&error.to_string())),
    }
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| args.get(at).and_then(|n| n.parse::<usize>().ok());
    let (Some(milliseconds), Some(library), Some(from), Some(to)) = (
        args.first().and_then(|ms| ms.parse::<u64>().ok()),
        args.get(1),
        number(2),
        number(3),
    ) else {
        eprintln!("usage: search-anything-pdf <milliseconds> <pdfium> <from> <to>");
        return 2;
    };
    let Some(file) = docworker::take_stdin_as_worker(Duration::from_millis(milliseconds)) else {
        return 1;
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => match read(file, library, from, to) {
            Some(frame) => docworker::write_frame(&frame),
            None => 1,
        },
        Ok(_) => docworker::write_frame(&docworker::error_frame("unreadable: not a regular file")),
        Err(_) => 1,
    }
}

fn main() {
    std::process::exit(run());
}
