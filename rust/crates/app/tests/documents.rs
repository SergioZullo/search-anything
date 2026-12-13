//! Documents with readers (Office files, web pages, rich text) through the whole words stage, each read by a worker
//! process: the engine's own binary, started as `extract`. The fixtures are made here, from strings: a zip writer small
//! enough to read (stored or deflated entries, a CRC-32), and a deflate stream made by hand for the bomb.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::docworker::{self, Outcome};
use app::emit::Recorder;
use app::index_view::IndexView;
use app::indexer::{Indexer, RunEnd, Settings, Shared};
use common::{FakeHost, FakeSource, dump, must_finish};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const ENGINE: &str = env!("CARGO_BIN_EXE_search-anything-engine");

// ----- fixtures ----------------------------------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// What a zip entry holds as stored: bytes, or `Filled(n)`, n bytes of a pattern written without keeping them (a big
/// picture in a deck).
enum Body {
    Bytes(Vec<u8>),
    Filled(u64),
}

impl Body {
    fn len(&self) -> u64 {
        match self {
            Body::Bytes(bytes) => bytes.len() as u64,
            Body::Filled(n) => *n,
        }
    }
}

/// One zip entry: its name, the bytes as stored, the method (0 stored, 8 deflate), the CRC and size it declares.
struct Entry {
    name: String,
    stored: Body,
    method: u16,
    crc: u32,
    declared: u32,
}

fn plain_entry(name: &str, body: &str) -> Entry {
    Entry {
        name: name.into(),
        stored: Body::Bytes(body.as_bytes().to_vec()),
        method: 0,
        crc: crc32(body.as_bytes()),
        declared: u32::try_from(body.len()).unwrap(),
    }
}

/// Counts what goes through it, so that offsets are known without keeping what was written.
struct Counted<W: std::io::Write> {
    out: W,
    at: u64,
}

impl<W: std::io::Write> Counted<W> {
    fn put(&mut self, bytes: &[u8]) {
        self.out.write_all(bytes).unwrap();
        self.at += bytes.len() as u64;
    }
}

fn write_zip(out: impl std::io::Write, entries: &[Entry]) {
    let mut out = Counted { out, at: 0 };
    let mut central: Vec<u8> = Vec::new();
    for entry in entries {
        let offset = u32::try_from(out.at).unwrap();
        let name = entry.name.as_bytes();
        let compressed = u32::try_from(entry.stored.len()).unwrap();
        let common = |v: &mut Vec<u8>| {
            v.extend(20u16.to_le_bytes()); // version needed
            v.extend(0u16.to_le_bytes()); // flags
            v.extend(entry.method.to_le_bytes());
            v.extend(0u16.to_le_bytes()); // time
            v.extend(0x21u16.to_le_bytes()); // date: 1980-01-01
            v.extend(entry.crc.to_le_bytes());
            v.extend(compressed.to_le_bytes());
            v.extend(entry.declared.to_le_bytes());
            v.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
            v.extend(0u16.to_le_bytes()); // extra
        };
        let mut local: Vec<u8> = Vec::new();
        local.extend(0x0403_4B50u32.to_le_bytes());
        common(&mut local);
        local.extend(name);
        out.put(&local);
        match &entry.stored {
            Body::Bytes(bytes) => out.put(bytes),
            Body::Filled(n) => {
                let chunk: Vec<u8> = (0..1 << 20)
                    .map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
                    .collect();
                let mut left = *n;
                while left > 0 {
                    let take = usize::try_from(left.min(chunk.len() as u64)).unwrap();
                    out.put(&chunk[..take]);
                    left -= take as u64;
                }
            }
        }
        central.extend(0x0201_4B50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes()); // version made by
        common(&mut central);
        central.extend(0u16.to_le_bytes()); // comment
        central.extend(0u16.to_le_bytes()); // disk
        central.extend(0u16.to_le_bytes()); // internal attributes
        central.extend(0u32.to_le_bytes()); // external attributes
        central.extend(offset.to_le_bytes());
        central.extend(name);
    }
    let at = u32::try_from(out.at).unwrap();
    out.put(&central);
    let mut end: Vec<u8> = Vec::new();
    end.extend(0x0605_4B50u32.to_le_bytes());
    end.extend([0u8; 4]); // disks
    end.extend(u16::try_from(entries.len()).unwrap().to_le_bytes());
    end.extend(u16::try_from(entries.len()).unwrap().to_le_bytes());
    end.extend(u32::try_from(central.len()).unwrap().to_le_bytes());
    end.extend(at.to_le_bytes());
    end.extend(0u16.to_le_bytes());
    out.put(&end);
}

fn zip(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    write_zip(&mut out, entries);
    out
}

fn zip_of(parts: &[(&str, &str)]) -> Vec<u8> {
    zip(&parts
        .iter()
        .map(|(name, body)| plain_entry(name, body))
        .collect::<Vec<_>>())
}

/// A deflate stream (one block, fixed Huffman codes) of one `a` and then `matches` copies of the last 258 bytes: 13 bits
/// for each 258 bytes, so 100 MiB is a zip of about 650 KB.
fn deflated_a(matches: usize) -> Vec<u8> {
    struct Bits {
        bytes: Vec<u8>,
        used: u8,
    }
    impl Bits {
        fn bit(&mut self, bit: u8) {
            if self.used == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= bit << self.used;
            self.used = (self.used + 1) % 8;
        }
        /// A Huffman code: most significant bit first.
        fn code(&mut self, value: u16, length: u8) {
            for i in (0..length).rev() {
                self.bit(u8::try_from((value >> i) & 1).unwrap());
            }
        }
    }
    let mut bits = Bits {
        bytes: Vec::new(),
        used: 0,
    };
    bits.bit(1); // the last block
    bits.bit(1); // fixed codes, 01 with the low bit first
    bits.bit(0);
    bits.code(0x30 + u16::from(b'a'), 8); // the literal
    for _ in 0..matches {
        bits.code(0b1100_0101, 8); // length 258 (symbol 285)
        bits.code(0, 5); // distance 1
    }
    bits.code(0, 7); // end of block
    bits.bytes
}

fn bomb_ods() -> Vec<u8> {
    let stored = deflated_a(400_000); // about 98 MiB inflated, over the 64 MiB an entry may be
    assert!(stored.len() < 1 << 20);
    zip(&[Entry {
        name: "content.xml".into(),
        stored: Body::Bytes(stored),
        method: 8,
        crc: 0,
        // A header that lies: it says 10 bytes.
        declared: 10,
    }])
}

const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn xlsx() -> Vec<u8> {
    zip_of(&[
        (
            "xl/workbook.xml",
            r#"<workbook xmlns:r="x"><sheets><sheet name="Budget" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            &format!(
                r#"<Relationships><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/s1.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/worksheets/s1.xml",
            concat!(
                "<worksheet><sheetData>",
                r#"<row r="1"><c t="inlineStr"><is><t>Roofing estimate for the harbour warehouse</t></is></c>"#,
                r#"<c><v>12000</v></c></row>"#,
                r#"<row r="2"><c t="inlineStr"><is><t>Scaffolding rental and delivery</t></is></c><c><v>800</v></c></row>"#,
                "</sheetData></worksheet>"
            ),
        ),
    ])
}

fn pptx() -> Vec<u8> {
    zip_of(&[
        (
            "_rels/.rels",
            &format!(
                r#"<Relationships><Relationship Id="rId1" Type="{REL}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#
            ),
        ),
        (
            "ppt/presentation.xml",
            r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#,
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            &format!(
                r#"<Relationships><Relationship Id="rId2" Type="{REL}/slide" Target="slides/slide1.xml"/></Relationships>"#
            ),
        ),
        (
            "ppt/slides/slide1.xml",
            r#"<p:sld xmlns:a="a" xmlns:p="p"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Launch of the lighthouse restoration project</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
        ),
    ])
}

fn docx() -> Vec<u8> {
    zip_of(&[(
        "word/document.xml",
        concat!(
            "<w:document><w:body>",
            "<w:p><w:r><w:t>Minutes of the quarterly harbour committee meeting</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>The committee agreed to repaint the old lighthouse in spring</w:t></w:r></w:p>",
            "</w:body></w:document>"
        ),
    )])
}

fn odt() -> Vec<u8> {
    zip_of(&[(
        "content.xml",
        concat!(
            "<office:document-content><office:body><office:text>",
            "<text:h>Letter to the neighbours</text:h>",
            "<text:p>We will be sanding the wooden boats on Saturday morning</text:p>",
            "</office:text></office:body></office:document-content>"
        ),
    )])
}

const RTF: &str = r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}Notes on the winter sailing schedule\par Practice starts at nine on the first weekend}";
const HTML: &str = "<html><head><title>x</title><style>p{}</style></head><body><p>Tide tables for the northern bay, published each autumn</p></body></html>";

fn password_protected_xlsx() -> Vec<u8> {
    let mut data = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    data.extend([0u8; 504]);
    data
}

/// A file holding `bytes`, open for reading, and the folder that keeps it.
fn file_of(bytes: &[u8]) -> (tempfile::TempDir, std::fs::File) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, bytes).unwrap();
    (dir, std::fs::File::open(&path).unwrap())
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

fn worker(time: Duration, hooks: bool) -> docworker::Config {
    docworker::Config {
        program: ENGINE.into(),
        time,
        env: if hooks {
            vec![(docworker::TEST_HOOKS_VARIABLE.into(), "1".into())]
        } else {
            Vec::new()
        },
    }
}

/// An indexer over the folder's documents, with the readers on. `footprint` is what the fake computer says this process
/// uses, which decides how much room a worker has.
fn indexer(
    folder: &Folder,
    docs: docworker::Config,
    footprint: u64,
) -> (Indexer<FakeSource, FakeHost>, Arc<Recorder>) {
    let (writer, _) =
        store::Writer::open(&folder.index(), app::identity::store_config("")).unwrap();
    let view = IndexView::open(&folder.index()).unwrap();
    let mut config = crawl::Config {
        main: vec![folder.docs()],
        ..crawl::Config::default()
    };
    config
        .main_types
        .extend(crawl::DOCUMENT_TYPES.iter().map(|t| (*t).to_owned()));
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
    settings.docs = docs;
    let mut host = FakeHost::new();
    host.footprint = footprint;
    let sink = Arc::new(Recorder::default());
    let shared = Arc::new(Shared::default());
    shared.backfill.store(true, Ordering::SeqCst);
    let mut indexer = Indexer::new(
        writer,
        view,
        plan,
        settings,
        host,
        FakeSource::new(),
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
    (indexer, sink)
}

/// The dump without the folder's name: `file /name doc state detail hash variant`, `stretch ...`.
fn dump_of(folder: &Folder) -> String {
    dump(&folder.index()).replace(folder.docs().to_str().unwrap(), "")
}

fn line_of<'a>(dump: &'a str, name: &str) -> &'a str {
    dump.lines()
        .find(|l| l.starts_with(&format!("file /{name} ")))
        .unwrap_or_else(|| panic!("no {name} in\n{dump}"))
}

fn note_of(sink: &Recorder, name: &str) -> String {
    sink.named("file")
        .into_iter()
        .find(|e| e["path"].as_str().is_some_and(|p| p.ends_with(name)))
        .and_then(|e| e["note"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("no note for {name}: {:?}", sink.named("file")))
}

// ----- the tests ----------------------------------------------------------------------------------------------------

#[test]
fn documents_of_every_reader_are_indexed_and_the_ones_that_cannot_be_read_say_why() {
    let folder = Folder::new();
    folder.write("budget.xlsx", &xlsx());
    folder.write("launch.pptx", &pptx());
    folder.write("minutes.docx", &docx());
    folder.write("letter.odt", &odt());
    folder.write("notes.rtf", RTF.as_bytes());
    folder.write("tides.html", HTML.as_bytes());
    folder.write("locked.xlsx", &password_protected_xlsx());
    folder.write("bomb.ods", &bomb_ods());
    folder.write("junk.pptx", b"this is not a zip file at all");
    folder.write("empty.html", b"<html><body> </body></html>");
    folder.write("plain.txt", b"A plain note about the harbour committee.");
    let (mut indexer, sink) = indexer(&folder, worker(docworker::TIME_LIMIT, false), 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    let variant = format!("doc:reader{}", app::stretch::READER_VERSION);
    for name in [
        "budget.xlsx",
        "launch.pptx",
        "minutes.docx",
        "letter.odt",
        "notes.rtf",
        "tides.html",
    ] {
        let line = line_of(&dump, name);
        assert!(line.contains(" doc done "), "{line}");
        assert!(line.ends_with(&variant), "{line}");
    }
    // A plain text file keeps its own variant: "doc", unchanged.
    assert!(line_of(&dump, "plain.txt").ends_with(" doc"), "{dump}");
    // What was read, chunk by chunk (one chunk each, under the title that is the file's name).
    for (title, text) in [
        (
            "budget",
            "Budget\\nRoofing estimate for the harbour warehouse 12000\\nScaffolding rental and delivery 800",
        ),
        ("launch", "Launch of the lighthouse restoration project"),
        (
            "minutes",
            "Minutes of the quarterly harbour committee meeting\\nThe committee agreed to repaint the old lighthouse in spring",
        ),
        (
            "letter",
            "Letter to the neighbours\\nWe will be sanding the wooden boats on Saturday morning",
        ),
        (
            "notes",
            "Notes on the winter sailing schedule\\nPractice starts at nine on the first weekend",
        ),
        (
            "tides",
            "Tide tables for the northern bay, published each autumn",
        ),
    ] {
        assert!(
            dump.lines().any(|l| l.starts_with("stretch ")
                && l.contains(&format!(" {variant} {title} 0 1-1 "))
                && l.ends_with(&format!("\"{text}\""))),
            "{title}: {text}\n{dump}"
        );
    }
    // The ones that could not be read are failed, with the reader's own words (Swift's), and nothing was stored for them.
    for (name, detail) in [
        ("locked.xlsx", "password-protected"),
        ("bomb.ods", "unreadable: can't read content.xml"),
        ("junk.pptx", "unreadable: not a zip file"),
    ] {
        let line = line_of(&dump, name);
        assert!(
            line.starts_with(&format!("file /{name} doc failed {detail} ")),
            "{line}"
        );
        assert_eq!(note_of(&sink, name), detail);
    }
    // A page with no words is left out, as an empty text file is.
    assert!(
        line_of(&dump, "empty.html").starts_with("file /empty.html doc skipped no text "),
        "{dump}"
    );
    assert_eq!(note_of(&sink, "budget.xlsx"), "1 chunks");
}

#[cfg(debug_assertions)]
#[test]
fn a_worker_that_hangs_is_killed_and_the_next_file_is_still_read() {
    let folder = Folder::new();
    folder.write(
        "a-hangs.html",
        [HANG_MARK_TEXT, " and more"].concat().as_bytes(),
    );
    folder.write("b-fine.html", HTML.as_bytes());
    folder.write("c-fine.docx", &docx());
    let time = Duration::from_secs(1);
    let (mut indexer, sink) = indexer(&folder, worker(time, true), 100 << 20);
    let started = Instant::now();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    let took = started.elapsed();
    drop(indexer);
    assert!(took < Duration::from_secs(15), "{took:?}");
    let dump = dump_of(&folder);
    assert!(
        line_of(&dump, "a-hangs.html")
            .starts_with("file /a-hangs.html doc failed took more than 1 seconds to read "),
        "{dump}"
    );
    assert!(
        line_of(&dump, "b-fine.html").contains(" doc done "),
        "{dump}"
    );
    assert!(
        line_of(&dump, "c-fine.docx").contains(" doc done "),
        "{dump}"
    );
    assert_eq!(
        note_of(&sink, "a-hangs.html"),
        "took more than 1 seconds to read"
    );
}

#[cfg(debug_assertions)]
const HANG_MARK_TEXT: &str = "RAYDEX-TEST-HANG";
#[cfg(debug_assertions)]
const SWELL_MARK_TEXT: &str = "RAYDEX-TEST-SWELL";
#[cfg(debug_assertions)]
const QOS_MARK_TEXT: &str = "RAYDEX-TEST-QOS";

#[cfg(debug_assertions)]
#[test]
fn a_worker_that_swells_past_its_cap_is_killed_and_the_next_file_is_still_read() {
    let folder = Folder::new();
    folder.write(
        "a-swells.html",
        [SWELL_MARK_TEXT, " and more"].concat().as_bytes(),
    );
    folder.write("b-fine.html", HTML.as_bytes());
    // 300 MiB of the 400 in use leaves 100 for a worker.
    let (mut indexer, _) = indexer(&folder, worker(docworker::TIME_LIMIT, true), 300 << 20);
    let started = Instant::now();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    assert!(started.elapsed() < Duration::from_secs(15));
    drop(indexer);
    let dump = dump_of(&folder);
    assert!(
        line_of(&dump, "a-swells.html")
            .starts_with("file /a-swells.html doc failed needed more than 100 MB to read "),
        "{dump}"
    );
    assert!(
        line_of(&dump, "b-fine.html").contains(" doc done "),
        "{dump}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn a_worker_that_ends_without_a_frame_is_a_reader_that_stopped() {
    // A program that exits 7 at once is a worker that crashed.
    let folder = Folder::new();
    folder.write("a.docx", &docx());
    let docs = docworker::Config {
        program: "/usr/bin/false".into(),
        time: docworker::TIME_LIMIT,
        env: Vec::new(),
    };
    let (mut indexer, _) = indexer(&folder, docs, 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    assert!(
        line_of(&dump_of(&folder), "a.docx")
            .starts_with("file /a.docx doc failed the reader stopped "),
    );
}

#[test]
fn a_file_waits_when_no_worker_can_be_started() {
    let folder = Folder::new();
    folder.write("a.docx", &docx());
    folder.write("b.txt", b"A plain note about the harbour committee.");
    let docs = docworker::Config {
        program: "/nonexistent/engine".into(),
        time: docworker::TIME_LIMIT,
        env: Vec::new(),
    };
    let (mut indexer, sink) = indexer(&folder, docs, 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    // Not failed: the file is not at fault. It is tried again at the next sync.
    assert!(line_of(&dump, "a.docx").contains(" doc pending "), "{dump}");
    assert!(line_of(&dump, "b.txt").contains(" doc done "), "{dump}");
    assert!(note_of(&sink, "a.docx").starts_with("couldn't start the reader"));
}

#[cfg(debug_assertions)]
#[test]
fn a_worker_runs_at_the_qos_class_utility() {
    let folder = Folder::new();
    folder.write("q.html", QOS_MARK_TEXT.as_bytes());
    let (mut indexer, _) = indexer(&folder, worker(docworker::TIME_LIMIT, true), 100 << 20);
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    if governor::current_qos_class().is_some() {
        assert!(dump.contains("\"qos=0x11\""), "{dump}");
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_stop_while_a_worker_runs_ends_it_and_leaves_the_file_as_it_was() {
    let config = worker(docworker::TIME_LIMIT, true);
    let started = Instant::now();
    let (_keep, input) = file_of(HANG_MARK_TEXT.as_bytes());
    let outcome = docworker::run(&config, "html", input, docworker::MEMORY_CAP, &|| {
        started.elapsed() > Duration::from_millis(300)
    });
    assert_eq!(outcome, Outcome::Stopped);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn the_worker_reads_a_document_through_its_pipes() {
    let config = worker(docworker::TIME_LIMIT, false);
    let (_keep, input) = file_of(&docx());
    let outcome = docworker::run(&config, "docx", input, docworker::MEMORY_CAP, &|| false);
    assert_eq!(
        outcome,
        Outcome::Text(
            "Minutes of the quarterly harbour committee meeting\nThe committee agreed to repaint the old lighthouse in spring"
                .into()
        )
    );
}

#[test]
fn a_worker_asked_for_a_type_it_does_not_read_says_so_and_does_not_fail() {
    let config = worker(docworker::TIME_LIMIT, false);
    let (_keep, input) = file_of(b"%PDF");
    let outcome = docworker::run(&config, "pdf", input, docworker::MEMORY_CAP, &|| false);
    assert_eq!(outcome, Outcome::Failed("unsupported type: pdf".into()));
}

#[cfg(debug_assertions)]
#[test]
fn a_worker_ends_by_itself_when_it_is_past_its_own_deadline() {
    // The parent never kills it: the worker's own deadline ends it, with the orphan code.
    let (_keep, input) = file_of(HANG_MARK_TEXT.as_bytes());
    let mut child = std::process::Command::new(ENGINE)
        .args(["extract", "html", "1200"])
        .env(docworker::TEST_HOOKS_VARIABLE, "1")
        .stdin(std::process::Stdio::from(input))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(docworker::EXIT_ORPHAN));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[cfg(debug_assertions)]
#[test]
fn a_worker_whose_parent_is_killed_ends_by_itself() {
    // A shell starts a hanging worker in the background (its input a file) and says its pid; the shell is killed; the
    // worker must be gone soon after, long before its own deadline.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hang.html");
    std::fs::write(&path, HANG_MARK_TEXT).unwrap();
    let script = format!(
        "{}=1 '{ENGINE}' extract html 600000 < '{}' & echo $!; wait",
        docworker::TEST_HOOKS_VARIABLE,
        path.display()
    );
    let mut shell = std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut said = String::new();
    {
        use std::io::BufRead;
        let out = shell.stdout.take().unwrap();
        std::io::BufReader::new(out).read_line(&mut said).unwrap();
    }
    let pid: u32 = said.trim().parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(pid), "the worker didn't start");
    shell.kill().unwrap();
    shell.wait().unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    let still = alive(pid);
    // Whatever happens, no worker is left behind by this test.
    if still {
        let _ = std::process::Command::new("/bin/kill")
            .arg(pid.to_string())
            .status();
    }
    assert!(!still, "the worker outlived its parent");
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

#[test]
fn the_variant_changes_with_the_readers_version_and_not_for_plain_text() {
    use engine::kinds::FileKind;
    let docx = app::stretch::variant(FileKind::Doc, "/a/b.docx");
    assert_eq!(docx, format!("doc:reader{}", app::stretch::READER_VERSION));
    assert_eq!(app::stretch::variant(FileKind::Doc, "/a/b.md"), "doc");
    let _ = Path::new("/");
}

// ----- big files and files that change ------------------------------------------------------------------------------

/// A deck of `media` bytes of picture (incompressible, stored, never read by the reader) and one small slide.
fn write_big_pptx(path: &Path, media: u64) {
    let mut entries: Vec<Entry> = Vec::new();
    let small = zip_of_entries_pptx();
    entries.extend(small);
    entries.push(Entry {
        name: "ppt/media/image1.bin".into(),
        stored: Body::Filled(media),
        method: 0,
        crc: 0, // nobody reads it, so nobody checks it
        declared: u32::try_from(media).unwrap(),
    });
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    write_zip(file, &entries);
}

fn zip_of_entries_pptx() -> Vec<Entry> {
    [
        (
            "_rels/.rels",
            format!(
                r#"<Relationships><Relationship Id="rId1" Type="{REL}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#
            ),
        ),
        (
            "ppt/presentation.xml",
            r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#.to_owned(),
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            format!(
                r#"<Relationships><Relationship Id="rId2" Type="{REL}/slide" Target="slides/slide1.xml"/></Relationships>"#
            ),
        ),
        (
            "ppt/slides/slide1.xml",
            r#"<p:sld xmlns:a="a" xmlns:p="p"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Launch of the lighthouse restoration project</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.to_owned(),
        ),
    ]
    .iter()
    .map(|(name, body)| plain_entry(name, body))
    .collect()
}

/// A deck with 300 MB of pictures is indexed, its text found, and neither this process nor its worker holds it.
/// Slow in a debug build (the worker is one, and the file is written and hashed): run it with `--ignored`.
#[test]
#[ignore = "writes and hashes 300 MB; run with --ignored"]
fn a_deck_of_300_megabytes_is_read_without_holding_it() {
    let folder = Folder::new();
    write_big_pptx(&folder.docs().join("big.pptx"), 300 << 20);
    folder.write("small.txt", b"A plain note about the harbour committee.");
    let size = std::fs::metadata(folder.docs().join("big.pptx"))
        .unwrap()
        .len();
    assert!(size > 300 << 20, "{size}");
    let (mut indexer, sink) = indexer(&folder, worker(docworker::TIME_LIMIT, false), 100 << 20);
    let before = governor::footprint_of(std::process::id()).unwrap_or(0);
    let started = Instant::now();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    let took = started.elapsed();
    let grew = governor::footprint_of(std::process::id())
        .unwrap_or(0)
        .saturating_sub(before);
    drop(indexer);
    eprintln!(
        "300 MB deck: {took:?}, this process grew by {} MB",
        grew >> 20
    );
    let dump = dump_of(&folder);
    assert!(line_of(&dump, "big.pptx").contains(" doc done "), "{dump}");
    assert!(
        dump.contains("\"Launch of the lighthouse restoration project\""),
        "{dump}"
    );
    assert_eq!(note_of(&sink, "big.pptx"), "1 chunks");
    // Not held whole: the buffer to hash through is 64 KiB, so a process that held it would have grown by 300 MB.
    assert!(grew < 100 << 20, "grew by {} MB", grew >> 20);
}

/// The reader that looks at the file and then, once, changes it before the worker is given it.
fn changes_it_once(path: &Path, limit: u64) -> app::read::Read {
    static CHANGED: AtomicBool = AtomicBool::new(false);
    let read = app::read::hash_file(path, limit);
    if !CHANGED.swap(true, Ordering::SeqCst) {
        // A new version of the file, of another size.
        std::fs::write(path, docx_with("A second version with other words in it")).unwrap();
    }
    read
}

fn docx_with(text: &str) -> Vec<u8> {
    zip_of(&[(
        "word/document.xml",
        &format!(
            "<w:document><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"
        ),
    )])
}

#[test]
fn a_file_that_changes_between_the_look_and_the_worker_is_not_stored_as_the_old_one_and_is_read_at_the_next_sync()
 {
    let folder = Folder::new();
    folder.write(
        "memo.docx",
        &docx_with("The first version of the memo is here"),
    );
    let (mut indexer, _) = indexer(&folder, worker(docworker::TIME_LIMIT, false), 100 << 20);
    indexer.settings.streamer = changes_it_once;
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    // Neither version is stored: the file is pending, as one that changed under the reader is.
    let dump = dump_of(&folder);
    assert!(
        line_of(&dump, "memo.docx").contains(" doc pending "),
        "{dump}"
    );
    assert!(!dump.contains("\nstretch"), "{dump}");
    // The next sync sees the new file; the run after it reads and stores the second version.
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
    indexer.sync_done();
    assert_eq!(must_finish(indexer.run()), RunEnd::Done);
    drop(indexer);
    let dump = dump_of(&folder);
    assert!(line_of(&dump, "memo.docx").contains(" doc done "), "{dump}");
    assert!(
        dump.contains("A second version with other words in it"),
        "{dump}"
    );
    assert!(!dump.contains("The first version"), "{dump}");
}

#[cfg(debug_assertions)]
#[test]
fn a_file_that_grows_while_its_worker_reads_it_is_found_changed() {
    // The worker hangs on a file that starts with its mark; the file grows while it hangs; the stop ends the worker, and
    // the look at the open file afterwards says it is not as it was hashed.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.html");
    std::fs::write(&path, HANG_MARK_TEXT).unwrap();
    let app::read::Read::Streamed { identity, .. } = app::read::hash_file(&path, 1 << 20) else {
        panic!("not streamed")
    };
    let file = app::read::reopen(&path, identity).unwrap();
    let started = Instant::now();
    let grown = std::cell::Cell::new(false);
    let outcome = docworker::run(
        &worker(docworker::TIME_LIMIT, true),
        "html",
        file.try_clone().unwrap(),
        docworker::MEMORY_CAP,
        &|| {
            if !grown.replace(true) {
                use std::io::Write;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(b" more")
                    .unwrap();
            }
            started.elapsed() > Duration::from_millis(300)
        },
    );
    assert_eq!(outcome, Outcome::Stopped);
    assert!(!app::read::unchanged(&file, identity));
}
