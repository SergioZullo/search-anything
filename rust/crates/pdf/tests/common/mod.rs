//! Helpers for the tests: the PDFium library, and tiny PDFs written by hand.
#![allow(dead_code, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pdf::PdfReader;

/// Where the PDFium library is: the folder in `PDFIUM_LIB`, else Vendor/pdfium/lib (scripts/fetch-pdfium.sh).
fn library_folder() -> &'static Path {
    static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
    LIBRARY.get_or_init(|| match std::env::var_os("PDFIUM_LIB") {
        Some(path) => PathBuf::from(path),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Vendor/pdfium/lib"),
    })
}

/// Whether the tests can run. Without the library they skip, with the reason printed to stderr (past the harness's
/// capture), as the tests that need the model do: the library is fetched, not part of the repo. A `PDFIUM_LIB` that is
/// set and wrong is not a skip, so a typo cannot let every test pass without running.
pub fn available() -> bool {
    let folder = library_folder();
    let file = folder.join(pdf::library_file_name());
    if file.is_file() {
        return true;
    }
    if std::env::var_os("PDFIUM_LIB").is_some() {
        panic!("PDFIUM_LIB is set but {} is not a file", file.display());
    }
    eprintln!(
        "skipped: needs PDFium at {} (run scripts/fetch-pdfium.sh)",
        file.display()
    );
    false
}

/// The loaded library. Call `available()` first: a test that gets false returns and passes without having run.
pub fn reader() -> PdfReader {
    let folder = library_folder();
    match PdfReader::load(folder) {
        Ok(reader) => reader,
        Err(error) => panic!("PDFium is not at {}: {error}", folder.display()),
    }
}

/// A scratch file that is removed afterwards.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str, bytes: &[u8]) -> Scratch {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("pdf-crate-test-{}-{n}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("write scratch file");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What a page of the test PDF shows.
pub enum Content<'a> {
    /// Lines of Helvetica text, 14 pt, from the top left.
    Lines(&'a [&'a str]),
    /// The given number of letters in strings of 30,000, far off the page to the right.
    OffPage(usize),
    /// A pure red square in the bottom left corner, 100 x 100 points.
    RedSquare,
    Empty,
}

/// A US Letter PDF with one page per entry, written by hand with a correct cross-reference table. `info` is the inside
/// of the /Info dictionary (`Some("/Title (x)")`), or no /Info at all.
pub fn build(pages: &[Content<'_>], info: Option<&str>) -> Vec<u8> {
    build_with(pages, info, "")
}

/// `build`, with `page_extra` added inside every /Page dictionary (`/Rotate 90`, `/CropBox [...]`).
pub fn build_with(pages: &[Content<'_>], info: Option<&str>, page_extra: &str) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new(); // object n is objects[n - 1]
    // 1 catalog, 2 pages, 3 font, then page and content per page, then the info dictionary
    let first_page = 4;
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", first_page + 2 * i))
        .collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .into_bytes(),
    );
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for (i, page) in pages.iter().enumerate() {
        let content_id = first_page + 2 * i + 1;
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
                 /Contents {content_id} 0 R {page_extra} >>"
            )
            .into_bytes(),
        );
        let stream = match page {
            Content::Lines(lines) => {
                let mut s = String::from("BT /F1 14 Tf 72 720 Td 18 TL\n");
                for line in *lines {
                    s += &format!(
                        "({}) Tj T*\n",
                        line.replace('\\', "\\\\")
                            .replace('(', "\\(")
                            .replace(')', "\\)")
                    );
                }
                s + "ET"
            }
            Content::OffPage(length) => {
                // PDFium keeps 32,767 bytes of one string at most, so the text comes in strings of 30,000.
                let mut s = String::from("BT /F1 8 Tf 5000 700 Td\n");
                let mut left = *length;
                while left > 0 {
                    let n = left.min(30_000);
                    s += &format!("({}) Tj\n", "a".repeat(n));
                    left -= n;
                }
                s + "ET"
            }
            Content::RedSquare => "1 0 0 rg 0 0 100 100 re f".to_string(),
            Content::Empty => String::new(),
        };
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            )
            .into_bytes(),
        );
    }
    let mut trailer_info = String::new();
    if let Some(info) = info {
        objects.push(format!("<< {info} >>").into_bytes());
        trailer_info = format!(" /Info {} 0 R", objects.len());
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R{trailer_info} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Prose of at least `n` graphemes in lines short enough for the page.
pub fn prose(n: usize) -> Vec<String> {
    let sentence = "The harbour lights came on one by one while we stowed the sails";
    let count = n / sentence.len() + 2;
    vec![sentence.to_string(); count]
}

/// A PDF whose /Encrypt dictionary names the Standard security handler with dummy /O and /U strings. PDFium asks for a
/// password before it looks at either, so no real encryption is needed to test the locked case.
pub fn build_locked() -> Vec<u8> {
    let dummy = format!("<{}>", "00".repeat(32));
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_string(),
        format!("<< /Filter /Standard /V 1 /R 2 /O {dummy} /U {dummy} /P -4 >>"),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let id = "<00112233445566778899aabbccddeeff>";
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Encrypt 4 0 R /ID [{id} {id}] >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// One page whose font has a /ToUnicode map sending the code `A` (0x41) to U+1F600, a character outside the BMP.
pub fn build_astral() -> Vec<u8> {
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /A def /CMapType 2 def \
                1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <41> <D83DDE00> endbfchar endcmap end end";
    let content = "BT /F1 12 Tf 10 10 Td (AAA B) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
            .to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
