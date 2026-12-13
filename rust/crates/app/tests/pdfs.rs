//! PDFs through the whole words and meaning stages, each read by a worker process (`search-anything-pdf`, the PDF reader), in steps of 30 pages. The fixtures are written here by hand. They need PDFium (scripts/fetch-pdfium.sh):
//! without it a test skips, with the reason printed, as the tests that need the model do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::docworker;
use app::emit::Recorder;
use app::index_view::IndexView;
use app::indexer::{Indexer, RunEnd, Settings, Shared};
use common::{FakeHost, FakeSource, dump, must_finish};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const ENGINE: &str = env!("CARGO_BIN_EXE_search-anything-engine");
const PDF_READER: &str = env!("CARGO_BIN_EXE_search-anything-pdf");

/// Whether PDFium is where the engine looks for it; if not, the reason is printed and the test returns.
fn available() -> bool {
    match docworker::pdfium_dir() {
        Some(dir) if dir.join(pdf::library_file_name()).is_file() => true,
        other => {
            eprintln!("skipped: needs PDFium (scripts/fetch-pdfium.sh), looked at {other:?}");
            false
        }
    }
}

// ----- fixtures ----------------------------------------------------------------------------------------------------

/// A US Letter PDF, one page for each entry (its lines of Helvetica, from the top), as long as the lines are.
fn pdf(pages: &[Vec<String>], title: Option<&str>) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        Vec::new(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    )
    .into_bytes();
    for (i, lines) in pages.iter().enumerate() {
        let mut content = String::from("BT /F1 10 Tf 12 TL 40 760 Td\n");
        for line in lines {
            content.push_str(&format!(
                "({}) Tj T*\n",
                line.replace(['(', ')', '\\'], " ")
            ));
        }
        content.push_str("ET");
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        objects.push(stream(content.as_bytes()));
    }
    let mut root_info = String::new();
    if let Some(title) = title {
        objects.push(format!("<< /Title ({title}) >>").into_bytes());
        root_info = format!(" /Info {} 0 R", objects.len());
    }
    assemble(&objects, &root_info)
}

fn stream(data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn assemble(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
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
            "trailer\n<< /Size {} /Root 1 0 R{trailer_extra} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Prose a page needs to be a text page (200 characters or more) and for a vector (four words or more): `n` lines of
/// `tag` and a number.
fn prose(tag: &str, n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            format!(
                "{tag} line {i} the harbour lights were lit at dusk and the boats came in slowly"
            )
        })
        .collect()
}

/// A page with one line past 4,000 characters (written in strings of 90, one line each: the text layer joins them).
fn long_page() -> Vec<String> {
    prose("long", 60)
}

/// The generator of the audit's bomb: one page whose content is 20 million letters in strings of 30,000, 21 KB once
/// deflated and 20 MB here. PDFium took 6.6 GB for it.
fn bomb_page_pdf(good_pages: usize) -> Vec<u8> {
    let mut pages: Vec<Vec<String>> = (0..good_pages)
        .map(|i| prose(&format!("p{i}"), 4))
        .collect();
    pages.push(Vec::new());
    let mut bomb = b"BT /F1 8 Tf 0 0 Td\n".to_vec();
    let chunk = [b"(".as_slice(), &[b'a'; 30_000], b") Tj\n"].concat();
    for _ in 0..(20_000_000 / 30_000) {
        bomb.extend_from_slice(&chunk);
    }
    bomb.extend_from_slice(b"ET");
    rebuild_with_content(&pages, &bomb)
}

/// Like `pdf`, but the last page's content stream is `last` as it is.
fn rebuild_with_content(pages: &[Vec<String>], last: &[u8]) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        Vec::new(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    )
    .into_bytes();
    for (i, lines) in pages.iter().enumerate() {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        if i + 1 == pages.len() {
            objects.push(stream(last));
        } else {
            let mut content = String::from("BT /F1 10 Tf 12 TL 40 760 Td\n");
            for line in lines {
                content.push_str(&format!("({line}) Tj T*\n"));
            }
            content.push_str("ET");
            objects.push(stream(content.as_bytes()));
        }
    }
    assemble(&objects, "")
}

// ----- a folder, an index, an indexer ------------------------------------------------------------------------------

struct Folder {
    root: tempfile::TempDir,
}

impl Folder {
    fn new() -> Folder {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("docs")).unwrap();
        Folder { root }
    }
    fn docs(&self) -> PathBuf {
        self.root.path().join("docs")
    }
    fn write(&self, name: &str, data: &[u8]) {
        std::fs::write(self.docs().join(name), data).unwrap();
    }
    fn index(&self) -> PathBuf {
        app::identity::Side::Main.dir(&self.root.path().join("index"))
    }
}

fn worker() -> docworker::Config {
    docworker::Config {
        program: ENGINE.into(),
        pdf_reader: PDF_READER.into(),
        cpu: docworker::CPU_LIMIT,
        wall: docworker::WALL_LIMIT,
        env: Vec::new(),
    }
}

fn indexer(
    folder: &Folder,
    footprint: u64,
) -> (Indexer<FakeSource, FakeHost>, Arc<Recorder>, FakeSource) {
    indexer_with(folder, footprint, true)
}

/// As [`indexer`]; with `encoder` false the model is not there, so a run does the words stage and leaves the meaning
/// stage owing (what a restart in between finds).
fn indexer_with(
    folder: &Folder,
    footprint: u64,
    encoder: bool,
) -> (Indexer<FakeSource, FakeHost>, Arc<Recorder>, FakeSource) {
    let (writer, _) =
        store::Writer::open(&folder.index(), app::identity::store_config("")).unwrap();
    let view = IndexView::open(&folder.index()).unwrap();
    let mut config = crawl::Config {
        main: vec![folder.docs()],
        ..crawl::Config::default()
    };
    config.main_types.push("pdf".to_owned());
    let plan = crawl::Plan::new(&config);
    let mut settings = Settings::new(
        governor::Limits {
            memory_mb: 400,
            share: governor::GraphicsShare::Full,
            ..governor::Limits::default()
        },
        config.limits.clone(),
        String::new(),
    );
    settings.docs = worker();
    let mut host = FakeHost::new();
    host.footprint = footprint;
    let sink = Arc::new(Recorder::default());
    let shared = Arc::new(Shared::default());
    shared.backfill.store(true, Ordering::SeqCst);
    let mut source = FakeSource::new();
    source.available = encoder;
    let seen = FakeSource {
        log: source.log.clone(),
        die_at_batch: None,
        available: encoder,
    };
    let mut indexer = Indexer::new(
        writer,
        view,
        plan,
        settings,
        host,
        source,
        sink.clone(),
        shared,
    );
    indexer.side = app::identity::Side::Main;
    let cancel = AtomicBool::new(false);
    app::sync::full(
        &mut indexer.writer,
        &indexer.view,
        &indexer.plan,
        &mut app::sync::Held::default(),
        Instant::now(),
        &cancel,
    )
    .unwrap();
    (indexer, sink, seen)
}

fn dump_of(folder: &Folder) -> String {
    dump(&folder.index()).replace(folder.docs().to_str().unwrap(), "")
}

fn line_of<'a>(dump: &'a str, name: &str) -> &'a str {
    dump.lines()
        .find(|l| l.starts_with(&format!("file /{name} ")))
        .unwrap_or_else(|| panic!("no {name} in\n{dump}"))
}

fn stretches(dump: &str) -> Vec<&str> {
    dump.lines().filter(|l| l.starts_with("stretch ")).collect()
}

// ----- the tests ----------------------------------------------------------------------------------------------------

#[test]
fn a_pdf_is_read_in_steps_and_kept_page_by_page_under_its_title() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    // 70 pages: three worker runs (30, 30, 10). Page 2 is a table of numbers (keywords only), page 3 has no text.
    let mut pages: Vec<Vec<String>> = (1..=70).map(|n| prose(&format!("page{n}"), 4)).collect();
    pages[1] = vec!["1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0".repeat(5)];
    pages[2] = Vec::new();
    folder.write("log.pdf", &pdf(&pages, Some("Harbour log")));
    let (mut indexer, _sink, source) = indexer(&folder, 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    let line = line_of(&dump, "log.pdf");
    assert!(line.contains(" pdf done "), "{line}");
    assert!(line.ends_with(" pdf:reader1"), "{line}");
    let kept = stretches(&dump);
    // The page without text is not a stretch; the others are, each first = last = its page number.
    assert_eq!(kept.len(), 69, "{dump}");
    assert!(kept[0].contains(" 0 1-1 "), "{}", kept[0]);
    assert!(kept[1].contains(" 1 2-2 "), "{}", kept[1]);
    assert!(kept[2].contains(" 2 4-4 "), "{}", kept[2]);
    assert!(kept[68].contains(" 68 70-70 "), "{}", kept[68]);
    assert!(kept[0].contains("Harbour log"), "{}", kept[0]);
    // The table of numbers has no vector; every other page was embedded under the PDF's title.
    let texts = source.log.texts.lock().unwrap();
    assert_eq!(texts.len(), 68);
    assert!(
        texts
            .iter()
            .all(|t| t.starts_with("title: Harbour log | text: "))
    );
}

#[test]
fn a_page_over_4000_characters_is_embedded_as_its_first_4000_characters_after_a_restart() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    folder.write("big.pdf", &pdf(&[long_page()], None));
    // The first run reads the file and stores the page; there is no model, so nothing is embedded and the page is owed.
    let (mut indexer, _sink, source) = indexer_with(&folder, 100 << 20, false);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    assert!(source.log.texts.lock().unwrap().is_empty());
    let dump = dump_of(&folder);
    // The whole page is kept, for keywords.
    let stored = stretches(&dump)[0].len();
    assert!(stored > 4500, "{stored}");
    // A new indexer on the same index (the store and the writer opened again): the meaning stage builds the prompt from
    // the stored page, the title and 4,000 characters of it.
    let (mut indexer, _sink, source) = indexer_with(&folder, 100 << 20, true);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let texts = source.log.texts.lock().unwrap();
    assert_eq!(texts.len(), 1);
    let prefix = "title: big | text: ";
    assert!(texts[0].starts_with(prefix), "{}", &texts[0][..40]);
    assert_eq!(texts[0].chars().count() - prefix.chars().count(), 4000);
}

/// What the bomb's worker reaches over its cap: the worker is started as the indexer starts it (`search-anything-pdf`, the bomb's
/// page, the file as stdin), its footprint is looked at every 2 ms for the peak, and it is killed by a look every
/// `PDF_POLL`, as `docworker` kills one. Peak footprint, not resident size (which the first measurement of this was).
#[test]
fn the_bomb_is_killed_before_it_passes_its_cap_by_more_than_the_overshoot() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    folder.write("bomb.pdf", &bomb_page_pdf(0));
    let library = docworker::pdfium_dir().unwrap();
    let file = std::fs::File::open(folder.docs().join("bomb.pdf")).unwrap();
    let mut child = std::process::Command::new(PDF_READER)
        .arg("300000")
        .arg(&library)
        .args(["0", "1"])
        .stdin(std::process::Stdio::from(file))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (mut peak, mut last_look) = (0u64, Instant::now());
    let mut killed_at = None;
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(2));
        if let Some(now) = governor::footprint_of(pid) {
            peak = peak.max(now);
            if last_look.elapsed() >= docworker::PDF_POLL {
                last_look = Instant::now();
                if now > docworker::PDF_MEMORY_CAP && killed_at.is_none() {
                    killed_at = Some(now);
                    let _ = child.kill();
                }
            }
        }
        assert!(started.elapsed().as_secs() < 60, "the bomb was not stopped");
    }
    let _ = child.wait();
    eprintln!(
        "the bomb: killed at {:?} MiB, peak footprint {} MiB, cap {} MiB, over by {} MiB (allowed {} MiB)",
        killed_at.map(|b| b >> 20),
        peak >> 20,
        docworker::PDF_MEMORY_CAP >> 20,
        peak.saturating_sub(docworker::PDF_MEMORY_CAP) >> 20,
        docworker::PDF_OVERSHOOT >> 20
    );
    assert!(killed_at.is_some(), "the bomb never passed its cap");
    assert!(
        peak <= docworker::PDF_MEMORY_CAP + docworker::PDF_OVERSHOOT,
        "peak footprint {} MiB",
        peak >> 20
    );
}

#[test]
fn a_later_step_that_fails_keeps_the_pages_before_it_and_says_where_it_stopped() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    // 30 good pages, then one whose content is the bomb: the second worker is killed at its memory cap.
    folder.write("bomb.pdf", &bomb_page_pdf(30));
    let (mut indexer, sink, _source) = indexer(&folder, 0);
    let started = Instant::now();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    let took = started.elapsed();
    drop(indexer);
    let dump = dump_of(&folder);
    assert!(line_of(&dump, "bomb.pdf").contains(" pdf done "), "{dump}");
    // The reason is the file's note (the store keeps no detail for a file that has content, as for any document).
    let note = sink
        .named("file")
        .into_iter()
        .find_map(|e| e["note"].as_str().map(str::to_owned))
        .expect("a file event");
    assert!(
        note.ends_with(&format!(
            "read to page 30, not after: needed more than {} MB to read",
            docworker::PDF_MEMORY_CAP >> 20
        )),
        "{note}"
    );
    assert_eq!(stretches(&dump).len(), 30);
    eprintln!("the bomb took {took:?}");
    assert!(took.as_secs() < 30, "{took:?}");
}

#[test]
fn a_pdf_that_does_not_open_fails_with_the_readers_words() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    folder.write("junk.pdf", b"this is not a pdf at all");
    let (mut indexer, _sink, _source) = indexer(&folder, 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    assert!(
        line_of(&dump, "junk.pdf").contains(" pdf failed unreadable: can't open PDF "),
        "{dump}"
    );
}

#[test]
fn without_the_pdf_reader_a_pdf_waits_and_is_not_called_unreadable() {
    let folder = Folder::new();
    folder.write("a.pdf", &pdf(&[prose("a", 4)], None));
    let (mut indexer, sink, _source) = indexer(&folder, 100 << 20);
    indexer.settings.docs.pdf_reader = Path::new("/nonexistent/search-anything-pdf").to_path_buf();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    let line = line_of(&dump, "a.pdf");
    assert!(line.contains(" pdf pending "), "{line}");
    let note = sink
        .named("file")
        .into_iter()
        .find_map(|e| e["note"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert_eq!(
        note,
        "the PDF reader is not installed; left for the next sync"
    );
}

#[test]
fn a_pdf_hit_is_a_page_of_a_pdf_that_opens_at_its_page_number() {
    if !available() {
        return;
    }
    let folder = Folder::new();
    // Page 2 has no text: the hit for page 3 must say 3, not 2 (the place is the page, not the count of stretches).
    let mut pages = vec![prose("alpha", 4), Vec::new(), prose("zebra", 4)];
    pages.push(prose("omega", 4));
    folder.write("log.pdf", &pdf(&pages, None));
    let (mut indexer, _sink, _source) = indexer(&folder, 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let mut searcher = app::search::Searcher::open(&folder.index()).unwrap();
    let found = searcher
        .search(&app::search::Query::new("zebra", false))
        .unwrap();
    let hit = &found.hits[0];
    assert_eq!(hit.kind, "pdf");
    assert_eq!(hit.segment, "page");
    assert_eq!(hit.loc, Some(3.0));
    assert_eq!(hit.loc_end, None);
    assert_eq!(hit.info.get("pages").map(String::as_str), Some("3"));
}
