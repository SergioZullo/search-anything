//! Runs the reader over the PDFs in the Swift engine's oracle and compares each page with what Swift (path A: PDFKit
//! and Vision on this Mac) stored for it: a text page or an image page, and whether the text is the same once whitespace
//! is collapsed. Differences are printed as they are; nothing is tuned to hide them.
//!
//!   cargo run --release --example oracle -- --pdfium Vendor/pdfium/lib \
//!       --segments .dev/doc-oracle/segments.json --testbed .dev/doc-oracle/testbed
//!
//! Also: `--bench FILE.pdf [--min-text N] [--step N]` reads one file the way the engine does (steps, OCR on) and prints
//! the time per page, for measuring with `/usr/bin/time -l`. `--no-ocr` turns Vision off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pdf::{PdfReader, Request, pages_to_read};

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where two collapsed texts first differ, with a little around it.
fn first_difference(a: &str, b: &str) -> String {
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let at = ca
        .iter()
        .zip(&cb)
        .position(|(x, y)| x != y)
        .unwrap_or(ca.len().min(cb.len()));
    let around = |c: &[char]| -> String {
        c[at.saturating_sub(15)..(at + 25).min(c.len())]
            .iter()
            .collect()
    };
    format!(
        "at char {at}: swift {:?} / rust {:?}",
        around(&ca),
        around(&cb)
    )
}

struct SwiftPage {
    kinds: Vec<String>,
    /// The text of the segment that holds the page's words, original if normalizing changed it.
    text: String,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    let flag = |name: &str| args.iter().any(|a| a == name);
    let Some(pdfium) = value("--pdfium") else {
        return eprintln!("--pdfium <folder> is needed");
    };
    let reader = match PdfReader::load(Path::new(&pdfium)) {
        Ok(reader) => reader,
        Err(error) => return eprintln!("{error}"),
    };
    let ocr = !flag("--no-ocr");
    println!(
        "OCR available: {}, used: {}",
        pdf::ocr_available(),
        ocr && pdf::ocr_available()
    );
    if let Some(file) = value("--bench") {
        bench(&reader, Path::new(&file), &value, ocr);
        return;
    }
    let (Some(segments), Some(testbed)) = (value("--segments"), value("--testbed")) else {
        return eprintln!("--segments <segments.json> and --testbed <folder> are needed");
    };
    compare(&reader, Path::new(&segments), Path::new(&testbed), ocr);
}

fn bench(reader: &PdfReader, file: &Path, value: &dyn Fn(&str) -> Option<String>, ocr: bool) {
    let number =
        |name: &str, default: usize| value(name).and_then(|v| v.parse().ok()).unwrap_or(default);
    let (min_text, step) = (
        number("--min-text", pdf::MIN_PAGE_TEXT),
        number("--step", 0),
    );
    let total = reader.page_count(file).unwrap_or(0);
    let all = 0..total;
    let steps: Vec<_> = if step == 0 {
        vec![all]
    } else {
        (0..total)
            .step_by(step)
            .map(|s| s..(s + step).min(total))
            .collect()
    };
    let started = Instant::now();
    let (mut pages, mut images, mut ocred, mut slowest) = (0, 0, 0, Duration::ZERO);
    for range in steps {
        let request = Request {
            min_text,
            ocr,
            ..Request::new(pages_to_read(Some(range), total))
        };
        match reader.read_pages(file, &request, |page| {
            pages += 1;
            images += usize::from(page.image.is_some());
            ocred += usize::from(page.ocr);
            slowest = slowest.max(page.elapsed);
        }) {
            Ok(_) => {}
            Err(error) => return eprintln!("{error}"),
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{pages} pages of {total}, {images} as images, {ocred} read by OCR, {seconds:.2} s, {:.3} s a page, slowest {:.3} s",
        seconds / pages.max(1) as f64,
        slowest.as_secs_f64()
    );
}

fn compare(reader: &PdfReader, segments: &Path, testbed: &Path, ocr: bool) {
    let rows: Vec<serde_json::Value> = match std::fs::read_to_string(segments) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(rows) => rows,
            Err(error) => return eprintln!("{} is not JSON: {error}", segments.display()),
        },
        Err(error) => return eprintln!("can't read {}: {error}", segments.display()),
    };
    // path -> loc -> what Swift stored (rows repeat in the dump; kinds are a set)
    let mut files: BTreeMap<String, BTreeMap<usize, SwiftPage>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r["file_kind"] == "pdf") {
        let kind = row["segment_kind"].as_str().unwrap_or_default();
        if kind != "page" && kind != "page_image" {
            continue;
        }
        let (Some(path), Some(loc)) = (row["path"].as_str(), row["loc"].as_f64()) else {
            continue;
        };
        let body = row["fts_original"]
            .as_str()
            .or(row["fts_body"].as_str())
            .unwrap_or_default();
        let entry = files
            .entry(path.to_string())
            .or_default()
            .entry(loc as usize)
            .or_insert(SwiftPage {
                kinds: Vec::new(),
                text: String::new(),
            });
        if !entry.kinds.iter().any(|k| k == kind) {
            entry.kinds.push(kind.to_string());
        }
        if !body.is_empty() {
            entry.text = body.to_string();
        }
    }
    let (mut same_kind, mut same_text, mut total) = (0, 0, 0);
    for (path, pages) in &files {
        let file: PathBuf = testbed.join(path);
        let request = Request {
            ocr,
            ..Request::new(0..pages.len().min(pdf::MAX_PAGES_PER_CALL))
        };
        let mut got = Vec::new();
        let outcome = match reader.read_pages(&file, &request, |page| got.push(page)) {
            Ok(outcome) => outcome,
            Err(error) => {
                println!("{path}: {error}");
                continue;
            }
        };
        println!(
            "\n{path}: {} pages in the file, Swift stored {}, title {:?}",
            outcome.total,
            pages.len(),
            outcome.title
        );
        for (loc, swift) in pages {
            total += 1;
            let Some(page) = got.iter().find(|p| p.number == *loc) else {
                println!("  p.{loc}: not returned by Rust");
                continue;
            };
            let mut rust_kinds: Vec<&str> = Vec::new();
            if page.image.is_none() || page.garbled.is_some() {
                rust_kinds.push("page");
            }
            if page.image.is_some() {
                rust_kinds.push("page_image");
            }
            let mut swift_kinds: Vec<&str> = swift.kinds.iter().map(String::as_str).collect();
            swift_kinds.sort_unstable();
            let kind_ok = swift_kinds == rust_kinds;
            // A garbled layer is stored for its vector only: no words to compare. Otherwise the stored words.
            let (a, b) = (collapse(&swift.text), collapse(&page.text));
            let text_ok = a == b;
            same_kind += usize::from(kind_ok);
            same_text += usize::from(text_ok);
            println!(
                "  p.{loc}: swift {swift_kinds:?} rust {rust_kinds:?} {} text {} ({} / {} chars, ocr {}, {:.0} ms){}",
                if kind_ok { "SAME" } else { "DIFFERENT" },
                if text_ok { "SAME" } else { "DIFFERENT" },
                a.chars().count(),
                b.chars().count(),
                page.ocr,
                page.elapsed.as_secs_f64() * 1000.0,
                if page.garbled.is_some() {
                    ", garbled layer kept aside"
                } else {
                    ""
                },
            );
            if !text_ok && !(a.is_empty() && page.garbled.is_some()) {
                println!("      {}", first_difference(&a, &b));
            }
        }
    }
    println!("\n{total} pages: kind the same on {same_kind}, text the same on {same_text}");
}
