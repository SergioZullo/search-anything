//! The structure level end to end: what the service does with a code folder that has it on, and what it leaves alone.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::{RunEnd, Shared};
use app::service::{Options, Service};
use app::structure::{self, Structure};
use common::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const CSHARP: &str = "namespace Shop;\n\n/// <summary>Cancels an order.</summary>\npublic class OrderService\n{\n    public void Cancel(int id)\n    {\n        var x = id;\n    }\n}\n";
const PYTHON: &str = "class Cart:\n    def checkout(self, total):\n        return total\n";
const RUST: &str =
    "pub struct Basket;\nimpl Basket {\n    pub fn empty(&self) -> bool { true }\n}\n";

fn config(bench: &Bench, structure: bool) -> crawl::Config {
    let mut config = bench.config();
    config.code[0].enhance.structure = structure;
    config
}

fn options(bench: &Bench, structure: bool) -> Options {
    Options {
        index: bench.index.clone(),
        config: config(bench, structure),
        limits: governor::Limits {
            memory_mb: 400,
            share: governor::GraphicsShare::Full,
            pause_on_low_power: true,
            ..governor::Limits::default()
        },
        backfill: true,
        prune: false,
        restarted: false,
        linger: Duration::ZERO,
        new_limit: 50,
        wait_with_model: Duration::from_secs(30),
        home: String::new(),
    }
}

type Open = (Service<FakeSource, FakeHost>, Arc<Recorder>, Arc<Shared>);

fn open(bench: &Bench, structure: bool) -> Open {
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let shared = Arc::new(Shared::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let service = Service::open(
        options(bench, structure),
        FakeSource::new(),
        FakeHost::new(),
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    (service, sink, shared)
}

fn names(sink: &Recorder) -> Vec<String> {
    sink.all()
        .iter()
        .filter_map(|e| e["event"].as_str().map(str::to_owned))
        .collect()
}

fn reader(bench: &Bench) -> symbols::Reader {
    symbols::Reader::open(&bench.code_index(), structure::symbols_config()).unwrap()
}

fn files(bench: &Bench) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(bench.code_index())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn code_files(bench: &Bench) {
    bench.write("a.cs", CSHARP);
    bench.write("b.py", PYTHON);
    bench.write("c.rs", RUST);
    bench.write("notes.txt", "just some notes about the shop\n");
}

#[test]
fn a_folder_with_the_level_on_gets_its_outlines_after_its_files_and_before_idle() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, sink, _shared) = open(&bench, true);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    let all = names(&sink);
    let at = |name: &str| all.iter().position(|n| n == name).unwrap_or(usize::MAX);
    assert!(
        at("file") < at("structure") && at("structure") < at("idle"),
        "{all:?}"
    );
    assert!(
        !service.indexer().model_loaded(),
        "the model was let go first"
    );
    let idle = &sink.named("idle")[0];
    assert_eq!(idle["code_structure"]["done"], 3);
    assert_eq!(idle["code_structure"]["waiting"], 0);
    let reader = reader(&bench);
    assert_eq!(
        reader.stats().unwrap().outlines,
        3,
        "the three files it reads; not the notes"
    );
    assert!(!reader.search(&["cancel"], 10).unwrap().hits.is_empty());
}

#[test]
fn the_level_is_off_unless_asked_for_and_leaves_no_file_and_no_field() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, sink, _shared) = open(&bench, false);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert!(
        !files(&bench).iter().any(|n| n.starts_with("symbols")),
        "{:?}",
        files(&bench)
    );
    assert!(sink.named("idle")[0].get("code_structure").is_none());
    assert!(!names(&sink).contains(&"structure".to_owned()));
}

#[test]
fn switching_the_level_off_deletes_its_files_and_only_those() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    drop(service);
    assert!(files(&bench).contains(&"symbols.sqlite".to_owned()));
    let before: Vec<String> = files(&bench)
        .into_iter()
        .filter(|n| !n.starts_with("symbols"))
        .collect();
    let (mut service, sink, _shared) = open(&bench, false);
    assert_eq!(sink.named("structure_off").len(), 1);
    service.serve().unwrap();
    let after = files(&bench);
    assert!(!after.iter().any(|n| n.starts_with("symbols")), "{after:?}");
    assert_eq!(
        after, before,
        "engine.sqlite and the vectors are as they were"
    );
}

#[test]
fn the_same_bytes_as_ts_and_as_tsx_are_two_outlines() {
    let bench = Bench::new();
    let text = "export function total(items: number[]) {\n  return items.length;\n}\n";
    bench.write("same.ts", text);
    bench.write("same.tsx", text);
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    let reader = reader(&bench);
    assert_eq!(reader.stats().unwrap().outlines, 2);
    let hash = *blake3::hash(text.as_bytes()).as_bytes();
    for language in [outline::Language::TypeScript, outline::Language::Tsx] {
        let status = reader.status(&structure::key(hash, language)).unwrap();
        assert_eq!(status, symbols::Status::Outlined, "{language:?}");
    }
}

type OpenLive = (
    Service<FakeSource, FakeHost>,
    Arc<Recorder>,
    Arc<Shared>,
    std::sync::mpsc::SyncSender<app::service::Command>,
);

/// A service whose input stays open, so that a stop is only a stop when the test says so.
fn open_with(bench: &Bench, structure: bool, host: FakeHost) -> OpenLive {
    open_sharing(bench, structure, host, Arc::new(Shared::default()))
}

fn open_sharing(bench: &Bench, structure: bool, host: FakeHost, shared: Arc<Shared>) -> OpenLive {
    let sink = Arc::new(Recorder::default());
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let service = Service::open(
        options(bench, structure),
        FakeSource::new(),
        host,
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    (service, sink, shared, tx)
}

/// An indexer over an indexed code folder, and a structure level over its index.
fn indexed(
    bench: &Bench,
) -> (
    app::indexer::Indexer<FakeSource, FakeHost>,
    Structure,
    Arc<Recorder>,
) {
    let (mut indexer, sink) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let st = Structure::open(&bench.code_index(), &config(bench, true), &sink_dyn).unwrap();
    (indexer, st, sink)
}

#[test]
fn a_pass_gives_way_to_a_stop_a_sync_waiting_files_and_backfill_off() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut indexer, mut st, _sink) = indexed(&bench);
    indexer.shared.stop.stop();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Stopped);
    drop(st);
    drop(indexer);

    let bench = Bench::new();
    code_files(&bench);
    let (mut indexer, mut st, _sink) = indexed(&bench);
    indexer.shared.sync.store(true, Ordering::SeqCst);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::SyncWanted);
    indexer.shared.sync.store(false, Ordering::SeqCst);
    // A file that is new and waiting: the pass is for when nothing waits.
    bench.write("late.py", PYTHON.replace("Cart", "Late").as_str());
    bench.sync(&mut indexer);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::SyncWanted);
    indexer.run().unwrap();
    indexer.shared.backfill.store(false, Ordering::SeqCst);
    assert_eq!(
        indexer.structure_pass(&mut st).unwrap(),
        RunEnd::BackfillOff
    );
    assert_eq!(
        reader(&bench).stats().unwrap().outlines,
        0,
        "nothing was outlined while it gave way"
    );
    indexer.shared.backfill.store(true, Ordering::SeqCst);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 4);
}

#[test]
fn a_file_that_changed_since_it_was_indexed_is_not_outlined_from_its_new_bytes() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut indexer, mut st, _sink) = indexed(&bench);
    bench.write("a.cs", &CSHARP.replace("Cancel", "Refund"));
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    let reader = reader(&bench);
    assert_eq!(
        reader.stats().unwrap().outlines,
        2,
        "the changed file waits for the next sync"
    );
    assert!(reader.search(&["refund"], 10).unwrap().hits.is_empty());
}

#[test]
fn a_damaged_file_in_use_is_said_once_and_set_aside_by_the_next_open() {
    let bench = Bench::new();
    code_files(&bench);
    let (_indexer, mut st, sink) = indexed(&bench);
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let damaged = symbols::Error::Corrupt("page 7 is not a page".into());
    st.fail(&sink_dyn, &damaged);
    st.fail(&sink_dyn, &damaged);
    let errors: Vec<_> = sink
        .named("error")
        .into_iter()
        .filter(|e| e["kind"] == "structure")
        .collect();
    assert_eq!(errors.len(), 1, "said once: {errors:?}");
    assert!(!st.active(), "the level rests for the rest of this process");
    assert!(bench.code_index().join("symbols.damaged").is_file());
    drop(st);
    // The next open.
    let sink = Arc::new(Recorder::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert!(st.active());
    assert!(!bench.code_index().join("symbols.damaged").exists());
    let aside = set_aside_folders(&bench);
    assert_eq!(aside.len(), 1, "{:?}", files(&bench));
    assert!(aside[0].join("symbols.sqlite").is_file());
    assert_eq!(sink.named("reindex").len(), 1);
}

fn set_aside_folders(bench: &Bench) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(bench.code_index())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("symbols-set-aside-")
        })
        .collect()
}

#[test]
fn outlines_of_contents_no_file_has_any_more_are_collected_after_a_sync_that_removed_them() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    drop(service);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 3);
    std::fs::remove_file(bench.code().join("b.py")).unwrap();
    let (mut service, sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    assert_eq!(reader(&bench).stats().unwrap().outlines, 2);
    assert_eq!(sink.named("structure_collected").len(), 1);
}

// --- what the audit asked to be shown ---------------------------------------------------------------------------------

#[test]
fn a_sync_that_changed_nothing_asks_no_content_and_a_restarted_helper_does_not_either() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, FakeHost::new());
    service.serve().unwrap();
    let asked = service.structure().unwrap().needs_asked;
    assert!(asked > 0, "the first pass looked");
    let said = names(&sink).iter().filter(|n| *n == "structure").count();
    // A sync over the same files, and a pass after it.
    service.sync_all().unwrap();
    assert_eq!(service.structure_pass().unwrap(), RunEnd::Done);
    assert_eq!(
        service.structure().unwrap().needs_asked,
        asked,
        "nothing changed: no content was asked about"
    );
    assert_eq!(
        names(&sink).iter().filter(|n| *n == "structure").count(),
        said,
        "and no pass was reported"
    );
    drop(service);
    // A new process over the same index: the mark on disk says the level has caught up.
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, FakeHost::new());
    service.serve().unwrap();
    assert_eq!(service.structure().unwrap().needs_asked, 0);
    let idle = &sink.named("idle")[0];
    assert_eq!(idle["code_structure"]["done"], 3);
    assert_eq!(idle["code_structure"]["waiting"], 0);
    // A file added: now it looks.
    bench.write(
        "d.py",
        "class Added:\n    def go(self):\n        return 1\n",
    );
    service.sync_all().unwrap();
    service
        .indexer()
        .shared
        .backfill
        .store(true, Ordering::SeqCst);
    // (Its text has to be indexed first: the loop does that; here the pass says a file is waiting.)
    assert_eq!(service.structure_pass().unwrap(), RunEnd::SyncWanted);
}

#[test]
fn a_mark_of_another_file_or_another_choice_of_folders_is_not_believed() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    drop(service);
    // Another structure file under the same mark: the outlines are not the ones the mark counts.
    for name in ["symbols.sqlite", "symbols.sqlite-wal", "symbols.sqlite-shm"] {
        let _ = std::fs::remove_file(bench.code_index().join(name));
    }
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    assert_eq!(
        reader(&bench).stats().unwrap().outlines,
        3,
        "made again, not skipped"
    );
}

#[test]
fn removing_contents_in_the_same_process_collects_their_outlines() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, FakeHost::new());
    service.serve().unwrap();
    assert_eq!(reader(&bench).stats().unwrap().outlines, 3);
    std::fs::remove_file(bench.code().join("b.py")).unwrap();
    // The sync's own tidy takes the content out of the index and tells the level.
    service.sync_all().unwrap();
    assert_eq!(service.structure_pass().unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 2);
    assert_eq!(sink.named("structure_collected").len(), 1);
}

/// A sink that says `sync` to the indexer when the first progress of the pass is reported: a request that arrives while
/// the pass is at work.
struct SyncOnProgress {
    inner: Arc<Recorder>,
    shared: Arc<Shared>,
}

impl Sink for SyncOnProgress {
    fn emit(&self, event: &serde_json::Value) {
        if event["event"] == "structure" {
            self.shared.sync.store(true, Ordering::SeqCst);
        }
        self.inner.emit(event);
    }
}

#[test]
fn a_pass_cancelled_between_batches_keeps_what_it_did_and_goes_on_from_there() {
    let bench = Bench::new();
    for n in 0..130 {
        bench.write(
            &format!("f{n:03}.py"),
            &format!("class Thing{n}:\n    def run(self):\n        return {n}\n"),
        );
    }
    let (mut indexer, recorder) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let sink: Arc<dyn Sink> = Arc::new(SyncOnProgress {
        inner: recorder.clone(),
        shared: indexer.shared.clone(),
    });
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink).unwrap();
    // The sink, in the indexer, is the plain one: the pass says its progress through the indexer's sink.
    indexer.sink = sink.clone();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::SyncWanted);
    let stored = reader(&bench).stats().unwrap().outlines;
    assert!(
        (1..130).contains(&stored),
        "one batch (at most 64) was stored, not all and not none: {stored}"
    );
    assert!(stored <= 64, "{stored}");
    // The request is dealt with, and the pass goes on where it was.
    indexer.shared.sync.store(false, Ordering::SeqCst);
    indexer.sink = recorder.clone();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 130);
}

#[test]
fn the_governor_is_asked_before_each_unit_of_the_pass_and_told_its_cost_after() {
    let bench = Bench::new();
    for n in 0..130 {
        bench.write(
            &format!("f{n:03}.py"),
            &format!("class Thing{n}:\n    def run(self):\n        return {n}\n"),
        );
    }
    let (mut indexer, _sink) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let sink: Arc<dyn Sink> = Arc::new(Recorder::default());
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink).unwrap();
    let before = indexer.host.reads;
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    // Units: the look at the index, a page of the first walk and its count, the list's collection (nothing due:
    // none), a page of the second walk and its question, and the batches: 130 files in 64 + 64 + 2. Each unit reads the
    // computer twice: to be asked, and to be charged.
    let units = 1 + 2 + 2 + 3;
    assert_eq!(indexer.host.reads - before, 2 * units);
}

#[test]
fn a_pass_held_by_the_governor_does_not_hold_the_loop_and_a_fresh_file_is_indexed() {
    let bench = Bench::new();
    code_files(&bench);
    let host = FakeHost {
        low_power: true,
        stop_after_waits: Some(50),
        ..FakeHost::new()
    };
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, host);
    // Low Power Mode shuts backlog work: the files are fresh and pass; the pass is for the backlog and does not.
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert!(
        service.indexer().host.waits.is_empty(),
        "the loop never sat in a wait: {:?}",
        service.indexer().host.waits
    );
    let held = sink.named("held");
    assert!(
        held.iter().any(|e| e["structure"] == true),
        "said once that the level is held: {held:?}"
    );
    assert!(
        names(&sink).contains(&"idle".to_owned()),
        "the loop went on to idle"
    );
    assert_eq!(
        reader_outlines(&bench),
        0,
        "nothing was outlined while it was held"
    );
    assert!(
        sink.named("file").len() >= 4,
        "the files were indexed meanwhile"
    );
}

fn reader_outlines(bench: &Bench) -> u64 {
    let path = bench.code_index().join("symbols.sqlite");
    if !path.is_file() {
        return 0;
    }
    reader(bench).stats().unwrap().outlines
}

#[test]
fn a_file_damaged_under_a_running_level_is_found_by_the_writer_not_made_up_and_is_set_aside_next_time()
 {
    let bench = Bench::new();
    code_files(&bench);
    let (mut indexer, sink) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    drop(st);
    // Pages of the file are overwritten (the first, with the schema, is left, so that it opens).
    let path = bench.code_index().join("symbols.sqlite");
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 8192, "{}", bytes.len());
    for b in &mut bytes[4096..] {
        *b = 0xAB;
    }
    std::fs::write(&path, bytes).unwrap();
    // A new file in the code folder, so that the pass has to look at the file.
    bench.write("e.py", "class Late:\n    def go(self):\n        return 1\n");
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    let errors: Vec<_> = sink
        .named("error")
        .into_iter()
        .filter(|e| e["kind"] == "structure")
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!st.active());
    assert!(bench.code_index().join("symbols.damaged").is_file());
    drop(st);
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert!(!bench.code_index().join("symbols.damaged").exists());
    assert_eq!(set_aside_folders(&bench).len(), 1);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 4, "made again");
}

#[test]
fn switching_off_takes_what_was_set_aside_and_the_notes_and_happens_with_no_code_folder_left() {
    let bench = Bench::new();
    code_files(&bench);
    bench.write("../main/readme.txt", "plain notes\n");
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    drop(service);
    let dir = bench.code_index();
    std::fs::create_dir_all(dir.join("symbols-set-aside-000000000001-damaged")).unwrap();
    std::fs::write(
        dir.join("symbols-set-aside-000000000001-damaged/symbols.sqlite"),
        b"x",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("symbols-damaged")).unwrap();
    std::fs::write(dir.join("symbols.damaged"), b"note").unwrap();
    std::fs::write(dir.join("symbols.keep"), b"left by a kill").unwrap();
    // The code folder is taken away altogether: a document folder is all that is left.
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let mut config = crawl::Config::default();
    config.main.push(bench.root.path().join("main"));
    let mut opts = options(&bench, true);
    opts.config = config;
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        sink_dyn,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    drop(service);
    let left: Vec<String> = files(&bench)
        .into_iter()
        .filter(|n| n.starts_with("symbols"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(sink.named("structure_off").len(), 1);
}

#[test]
fn a_run_that_is_not_told_what_to_understand_leaves_the_structure_files_alone() {
    let bench = Bench::new();
    code_files(&bench);
    let (mut service, _sink, _shared) = open(&bench, true);
    service.serve().unwrap();
    drop(service);
    let before = std::fs::read(bench.code_index().join("symbols.sqlite")).unwrap();
    // The command line's `index`: the config has no `enhance` at all.
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let sink: Arc<dyn Sink> = Arc::new(Recorder::default());
    let mut service = Service::open_leaving_structure(
        options(&bench, false),
        FakeSource::new(),
        FakeHost::new(),
        sink,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.once().unwrap();
    drop(service);
    assert_eq!(
        std::fs::read(bench.code_index().join("symbols.sqlite")).unwrap(),
        before
    );
}

#[test]
fn a_bad_hash_on_a_full_page_does_not_end_the_walk() {
    let bench = Bench::new();
    for n in 0..1010 {
        bench.write(
            &format!("f{n:04}.py"),
            &format!("class Thing{n}:\n    pass\n"),
        );
    }
    let (mut indexer, sink) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    // One content of the first page has a hash that is not one this program wrote.
    {
        let conn = rusqlite::Connection::open(bench.code_index().join("engine.sqlite")).unwrap();
        let changed = conn
            .execute(
                "UPDATE contents SET hash = x'00' WHERE id = (SELECT content FROM files WHERE path LIKE '%f0003.py')",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(
        reader(&bench).stats().unwrap().outlines,
        1009,
        "every file but the one with no key, on both pages"
    );
}

#[test]
fn more_contents_than_the_list_holds_stop_the_level_growing_and_delete_nothing() {
    let bench = Bench::new();
    for n in 0..130 {
        bench.write(
            &format!("f{n:03}.py"),
            &format!("class Thing{n}:\n    def run(self):\n        return {n}\n"),
        );
    }
    let (mut indexer, recorder) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let sink: Arc<dyn Sink> = recorder.clone();
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink).unwrap();
    st.limit_keep(100);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    let stored = reader(&bench).stats().unwrap().outlines;
    assert_eq!(
        stored, 128,
        "two batches of 64: the third was not started over 100"
    );
    let said = |what: &str| {
        recorder
            .named("error")
            .iter()
            .filter(|e| e["message"].as_str().is_some_and(|m| m.contains(what)))
            .count()
    };
    assert_eq!(said("more than 100 contents"), 1);
    // Nothing more is added, and it is not said again.
    bench.write(
        "g.py",
        "class Later:\n    def go(self):\n        return 1\n",
    );
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 128);
    assert_eq!(said("more than 100 contents"), 1);
}

#[test]
fn a_collection_runs_a_chunk_at_a_time_and_gives_way_between_them() {
    let bench = Bench::new();
    for n in 0..250 {
        bench.write(
            &format!("f{n:03}.py"),
            &format!("class Thing{n}:\n    def run(self):\n        return {n}\n"),
        );
    }
    let shared = Arc::new(Shared::default());
    let host = FakeHost {
        sync_at_read: Some((usize::MAX, shared.clone())),
        ..FakeHost::new()
    };
    let (mut service, sink, shared, _tx) = open_sharing(&bench, true, host, shared);
    service.serve().unwrap();
    assert_eq!(reader(&bench).stats().unwrap().outlines, 250);
    // (Most of them would look like a folder that is gone, which the sync does not believe for a minute.)
    for n in 0..120 {
        std::fs::remove_file(bench.code().join(format!("f{n:03}.py"))).unwrap();
    }
    service.sync_all().unwrap();
    // A request arrives right after the first chunk of the collection was done and charged (the look, a page of the
    // walk and its count come first, two readings each).
    let base = service.indexer().host.reads;
    service.indexer().host.sync_at_read = Some((base + 8, shared.clone()));
    assert_eq!(service.structure_pass().unwrap(), RunEnd::SyncWanted);
    let left = reader(&bench).stats().unwrap().outlines;
    assert_eq!(left, 150, "one chunk of 100 was taken, no more");
    assert!(sink.named("structure_collected").is_empty());
    shared.sync.store(false, Ordering::SeqCst);
    assert_eq!(service.structure_pass().unwrap(), RunEnd::Done);
    assert_eq!(reader(&bench).stats().unwrap().outlines, 130);
    assert_eq!(sink.named("structure_collected").len(), 1);
}

#[test]
fn a_writer_that_is_busy_at_the_start_is_tried_again_at_the_next_pass_not_given_up_for_the_process()
{
    let bench = Bench::new();
    code_files(&bench);
    let (mut indexer, sink) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    // The helper before this one is still going: it holds the file.
    let (holder, _) =
        symbols::Writer::open(&bench.code_index(), structure::symbols_config()).unwrap();
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut st = Structure::open(&bench.code_index(), &config(&bench, true), &sink_dyn).unwrap();
    assert!(st.active(), "not given up");
    assert!(
        sink.named("error").iter().all(|e| e["kind"] != "structure"),
        "nothing was said: it is only early"
    );
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(
        reader(&bench).stats().unwrap().outlines,
        0,
        "nothing could be done yet"
    );
    drop(holder);
    assert_eq!(indexer.structure_pass(&mut st).unwrap(), RunEnd::Done);
    assert_eq!(
        reader(&bench).stats().unwrap().outlines,
        3,
        "the next pass did it"
    );
}
