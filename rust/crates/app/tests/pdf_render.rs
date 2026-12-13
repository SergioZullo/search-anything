//! The picture of a PDF page for a preview: the PDF reader's render mode (`search-anything-pdf render`), supervised as the
//! text reads are (`docworker::run_render`), and the search service's `render` op over it. They need PDFium
//! (scripts/fetch-pdfium.sh; `PDFIUM_LIB` names its folder): without it a test skips, with the reason printed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::docworker::{self, Config};
use app::emit::Recorder;
use app::search_service::{Options, SearchService};
use common::{Bench, FakeSource};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ENGINE: &str = env!("CARGO_BIN_EXE_search-anything-engine");
const PDF_READER: &str = env!("CARGO_BIN_EXE_search-anything-pdf");

/// Where PDFium is, or None with the reason printed.
fn pdfium() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PDFIUM_LIB") {
        docworker::set_pdfium_dir(dir.into());
    }
    match docworker::pdfium_dir() {
        Some(dir) if dir.join(pdf::library_file_name()).is_file() => Some(dir),
        other => {
            eprintln!("skipped: needs PDFium (scripts/fetch-pdfium.sh), looked at {other:?}");
            None
        }
    }
}

fn config() -> Config {
    Config {
        program: ENGINE.into(),
        pdf_reader: PDF_READER.into(),
        cpu: docworker::CPU_LIMIT,
        wall: docworker::WALL_LIMIT,
        env: Vec::new(),
    }
}

// ----- fixtures ----------------------------------------------------------------------------------------------------

fn stream(data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// A US Letter PDF of `pages` pages with a line of Helvetica on each, and `last` for the last page's content when given.
fn pdf(pages: usize, last: Option<&[u8]>) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        Vec::new(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages
    )
    .into_bytes();
    for i in 0..pages {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        let content = match last {
            Some(content) if i + 1 == pages => content.to_vec(),
            _ => format!(
                "BT /F1 24 Tf 40 700 Td (Page {} of the sailing log) Tj ET",
                i + 1
            )
            .into_bytes(),
        };
        objects.push(stream(&content));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(object);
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
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// The audit's text bomb: one page of 20 million letters, which PDFium takes gigabytes to parse.
fn bomb() -> Vec<u8> {
    let mut content = b"BT /F1 8 Tf 0 0 Td\n".to_vec();
    let chunk = [b"(".as_slice(), &[b'a'; 30_000], b") Tj\n"].concat();
    for _ in 0..(20_000_000 / 30_000) {
        content.extend_from_slice(&chunk);
    }
    content.extend_from_slice(b"ET");
    pdf(1, Some(&content))
}

/// The size a JPEG says it has (its first start-of-frame marker), or None when it is not a JPEG.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xFF, 0xD8] || bytes.get(bytes.len() - 2..)? != [0xFF, 0xD9] {
        return None;
    }
    let mut at = 2;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            let height = u32::from(u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]));
            let width = u32::from(u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]));
            return Some((width, height));
        }
        at += 2 + length;
    }
    None
}

fn open(dir: &Path, name: &str, bytes: &[u8]) -> (PathBuf, std::fs::File) {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    (path, file)
}

fn render(
    config: &Config,
    file: std::fs::File,
    library: &Path,
    page: u32,
    pixels: u32,
) -> Result<Vec<u8>, String> {
    docworker::run_render(
        config,
        file,
        library,
        page,
        pixels,
        docworker::RENDER_MEMORY_CAP,
        &|| false,
    )
}

/// A reader that is a shell script, for the limits that need a reader that misbehaves.
fn script(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("reader.sh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

// ----- the reader's render mode ------------------------------------------------------------------------------------

#[test]
fn a_page_renders_to_a_jpeg_of_the_asked_size() {
    let Some(library) = pdfium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(3, None));
    let started = Instant::now();
    let jpeg = render(&config(), file, &library, 2, 1024).unwrap();
    eprintln!(
        "a Letter page at 1024 px: {} bytes in {:?}",
        jpeg.len(),
        started.elapsed()
    );
    // 612 x 792 fitted into 1024: the long side is 1024 and the short one 612 * 1024 / 792 = 791.27.
    assert_eq!(jpeg_size(&jpeg), Some((791, 1024)));
}

#[test]
fn the_biggest_picture_is_2048_pixels_and_fits_the_byte_limit() {
    let Some(library) = pdfium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(1, None));
    let jpeg = render(&config(), file, &library, 1, 2048).unwrap();
    assert_eq!(jpeg_size(&jpeg).map(|(_, long)| long), Some(2048));
    assert!(jpeg.len() <= docworker::MAX_RENDER_BYTES);
}

#[test]
fn a_size_past_2048_is_refused_before_a_reader_is_started() {
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", b"%PDF");
    let said = render(&config(), file, dir.path(), 1, 2049).unwrap_err();
    assert!(said.contains("not between 32 and 2048"), "{said}");
}

#[test]
fn a_page_that_is_not_there_is_an_error_in_the_readers_words() {
    let Some(library) = pdfium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(3, None));
    assert_eq!(
        render(&config(), file, &library, 9, 1024).unwrap_err(),
        "unreadable: no page 9"
    );
    let (_, file) = open(dir.path(), "log.pdf", &pdf(3, None));
    assert_eq!(
        render(&config(), file, &library, 0, 1024).unwrap_err(),
        "unreadable: no page 0"
    );
}

#[test]
fn a_file_that_is_not_a_pdf_is_an_error_in_the_readers_words() {
    let Some(library) = pdfium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(
        dir.path(),
        "notes.pdf",
        b"just some notes, not a PDF at all",
    );
    assert_eq!(
        render(&config(), file, &library, 1, 1024).unwrap_err(),
        "unreadable: can't open PDF"
    );
}

#[test]
fn a_page_that_takes_more_memory_than_the_cap_is_killed() {
    let Some(library) = pdfium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "bomb.pdf", &bomb());
    let started = Instant::now();
    let said = render(&config(), file, &library, 1, 1024).unwrap_err();
    eprintln!("the bomb page: {said} after {:?}", started.elapsed());
    assert_eq!(
        said,
        docworker::needed_too_much(docworker::RENDER_MEMORY_CAP)
    );
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_reader_still_going_after_the_time_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(1, None));
    let config = Config {
        pdf_reader: script(dir.path(), "exec sleep 60"),
        wall: Duration::from_secs(1),
        ..config()
    };
    let started = Instant::now();
    let said = render(&config, file, dir.path(), 1, 1024).unwrap_err();
    assert!(said.contains("still going after 1 seconds"), "{said}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_reader_that_uses_the_processor_without_end_is_killed_at_the_processor_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(1, None));
    let config = Config {
        pdf_reader: script(dir.path(), "while :; do :; done"),
        cpu: Duration::from_millis(500),
        ..config()
    };
    let said = render(&config, file, dir.path(), 1, 1024).unwrap_err();
    assert_eq!(said, docworker::took_too_long(Duration::from_millis(500)));
}

#[test]
fn a_reader_that_answers_with_more_than_the_byte_limit_is_not_believed() {
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(1, None));
    // A frame tagged J whose header says one byte over the limit.
    let over = u32::try_from(docworker::MAX_RENDER_BYTES + 1)
        .unwrap()
        .to_le_bytes();
    let config = Config {
        pdf_reader: script(
            dir.path(),
            &format!(
                "printf 'J\\{:03o}\\{:03o}\\{:03o}\\{:03o}'",
                over[0], over[1], over[2], over[3]
            ),
        ),
        ..config()
    };
    assert_eq!(
        render(&config, file, dir.path(), 1, 1024).unwrap_err(),
        docworker::STOPPED_WORDS
    );
}

#[test]
fn one_render_runs_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        pdf_reader: script(dir.path(), "exec sleep 1"),
        ..config()
    };
    let started = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let (_, file) = open(dir.path(), "log.pdf", b"%PDF");
                let _ = render(&config, file, dir.path(), 1, 1024);
            });
        }
    });
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

// ----- the search service's render op ------------------------------------------------------------------------------

/// A service told to search the bench's folder, as the shell tells it before anything is asked.
fn service(bench: &Bench) -> SearchService<FakeSource> {
    let mut s = unrooted(bench);
    s.handle(&json!({"op": "folders", "roots": [bench.root.path()]}))
        .unwrap();
    s
}

fn unrooted(bench: &Bench) -> SearchService<FakeSource> {
    let options = Options {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    SearchService::new(options, FakeSource::new(), Arc::new(Recorder::default()))
        .unwrap()
        .with_pdf_reader(config())
}

#[test]
fn the_service_answers_render_with_the_path_of_a_jpeg_in_its_previews_folder_and_keeps_it() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (path, _) = open(bench.index.parent().unwrap(), "log.pdf", &pdf(2, None));
    let mut s = service(&bench);
    let ask = json!({"op": "render", "path": path, "kind": "pdf", "loc": 2, "pixels": 300});
    let first = s.handle(&ask).unwrap().unwrap();
    let image = PathBuf::from(first["image"].as_str().unwrap());
    assert_eq!(image.parent().unwrap(), bench.index.join("previews"));
    assert_eq!(jpeg_size(&std::fs::read(&image).unwrap()), Some((232, 300)));
    let again = s.handle(&ask).unwrap().unwrap();
    assert_eq!(
        again["image"], first["image"],
        "the same question is answered from what is kept"
    );
    assert_eq!(
        std::fs::read_dir(bench.index.join("previews"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn a_picture_is_made_again_for_a_file_that_changed() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (path, _) = open(bench.index.parent().unwrap(), "log.pdf", &pdf(2, None));
    let mut s = service(&bench);
    let ask = json!({"op": "render", "path": path, "kind": "pdf", "loc": 1, "pixels": 100});
    let first = s.handle(&ask).unwrap().unwrap();
    std::fs::write(&path, pdf(3, None)).unwrap();
    let second = s.handle(&ask).unwrap().unwrap();
    assert_ne!(second["image"], first["image"]);
}

#[test]
fn the_service_says_why_there_is_no_picture() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (path, _) = open(bench.index.parent().unwrap(), "log.pdf", &pdf(1, None));
    let mut s = service(&bench);
    let mut said = |request: serde_json::Value| s_error(&mut s, &request);
    assert_eq!(
        said(json!({"op": "render", "path": path, "kind": "pdf", "loc": 5})),
        "unreadable: no page 5"
    );
    assert!(
        said(json!({"op": "render", "path": path, "kind": "video"})).contains("PDF pages only")
    );
    assert!(said(json!({"op": "render", "kind": "pdf"})).contains("which file?"));
}

fn s_error(s: &mut SearchService<FakeSource>, request: &serde_json::Value) -> String {
    s.handle(request).unwrap_err().to_string()
}

#[test]
fn a_file_outside_the_folders_searched_is_not_rendered() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (path, _) = open(bench.index.parent().unwrap(), "log.pdf", &pdf(1, None));
    let mut s = service(&bench);
    s.handle(&json!({"op": "folders", "roots": ["/somewhere/else"]}))
        .unwrap();
    let said = s_error(
        &mut s,
        &json!({"op": "render", "path": path, "kind": "pdf", "loc": 1}),
    );
    assert!(said.contains("not in the folders searched"), "{said}");
}

fn say(s: &mut SearchService<FakeSource>, path: &Path) -> String {
    s_error(
        s,
        &json!({"op": "render", "path": path, "kind": "pdf", "loc": 1}),
    )
}

#[test]
fn before_the_folders_are_known_nothing_is_rendered() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (path, _) = open(bench.root.path(), "log.pdf", &pdf(1, None));
    let mut s = unrooted(&bench);
    assert!(say(&mut s, &path).contains("not known yet"));
}

#[test]
fn a_path_that_climbs_out_of_the_folder_with_dots_is_not_rendered() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let inside = bench.root.path().join("docs");
    std::fs::create_dir_all(&inside).unwrap();
    open(bench.root.path(), "outside.pdf", &pdf(1, None));
    let mut s = unrooted(&bench);
    s.handle(&json!({"op": "folders", "roots": [inside]}))
        .unwrap();
    let sneaky = inside.join("..").join("outside.pdf");
    assert!(say(&mut s, &sneaky).contains("not in the folders searched"));
}

#[test]
fn a_link_inside_the_folder_that_points_outside_is_not_rendered() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let inside = bench.root.path().join("docs");
    std::fs::create_dir_all(&inside).unwrap();
    let (target, _) = open(bench.root.path(), "outside.pdf", &pdf(1, None));
    std::os::unix::fs::symlink(&target, inside.join("link.pdf")).unwrap();
    let mut s = unrooted(&bench);
    s.handle(&json!({"op": "folders", "roots": [inside.clone()]}))
        .unwrap();
    assert!(say(&mut s, &inside.join("link.pdf")).contains("not in the folders searched"));
}

#[test]
fn a_sibling_folder_that_shares_a_name_prefix_is_not_inside() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let docs = bench.root.path().join("Docs");
    let other = bench.root.path().join("Docs2");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let (path, _) = open(&other, "log.pdf", &pdf(1, None));
    let mut s = unrooted(&bench);
    s.handle(&json!({"op": "folders", "roots": [docs]}))
        .unwrap();
    assert!(say(&mut s, &path).contains("not in the folders searched"));
}

#[test]
fn a_link_inside_the_folder_that_points_inside_it_is_rendered() {
    let Some(_) = pdfium() else { return };
    let bench = Bench::new();
    let (target, _) = open(bench.root.path(), "log.pdf", &pdf(1, None));
    std::os::unix::fs::symlink(&target, bench.root.path().join("link.pdf")).unwrap();
    let mut s = service(&bench);
    let reply = s.handle(&json!({"op": "render", "path": bench.root.path().join("link.pdf"), "kind": "pdf", "loc": 1, "pixels": 64})).unwrap().unwrap();
    assert!(reply["image"].as_str().is_some());
}

#[test]
fn a_named_pipe_called_pdf_is_an_error_at_once_and_does_not_hold_the_service() {
    let bench = Bench::new();
    let fifo = bench.root.path().join("x.pdf");
    let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that lives through the call; mkfifo keeps no pointer to it.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut s = service(&bench);
    let started = Instant::now();
    let said = say(&mut s, &fifo);
    assert!(said.contains("not a regular file"), "{said}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_quit_read_while_a_render_runs_ends_the_render_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (_, file) = open(dir.path(), "log.pdf", &pdf(1, None));
    let config = Config {
        pdf_reader: script(dir.path(), "exec sleep 60"),
        ..config()
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let started = Instant::now();
    let said = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        docworker::run_render(
            &config,
            file,
            dir.path(),
            1,
            1024,
            docworker::RENDER_MEMORY_CAP,
            &|| stop.load(std::sync::atomic::Ordering::SeqCst),
        )
    });
    assert!(said.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}
