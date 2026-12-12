//! The index service with a fake encoder: the `changed` command, the protocol, and the ways a run ends.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::service::{Command, Options, Service};
use common::*;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn python(n: usize) -> String {
    format!(
        "def function_{n}(a, b):\n    # computes something useful, number {n}\n    return a + b + {n}\n"
    )
}

fn options(bench: &Bench) -> Options {
    Options {
        index: bench.index.clone(),
        config: bench.config(),
        limits: governor::Limits {
            memory_mb: 400,
            share: governor::GraphicsShare::Full,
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

type Tx = std::sync::mpsc::SyncSender<Command>;

fn open(
    bench: &Bench,
    source: FakeSource,
) -> (
    Service<FakeSource, FakeHost>,
    Arc<Recorder>,
    Tx,
    Arc<Shared>,
) {
    let sink = Arc::new(Recorder::default());
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let shared = Arc::new(Shared::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let service = Service::open(
        options(bench),
        source,
        FakeHost::new(),
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    (service, sink, tx, shared)
}

fn full_index(files: &[(String, String)]) -> Bench {
    let reference = Bench::new();
    for (name, text) in files {
        reference.write(name, text);
    }
    let (mut indexer, _) = reference.indexer(FakeSource::new(), FakeHost::new());
    reference.sync(&mut indexer);
    indexer.run().unwrap();
    drop(indexer);
    reference
}

#[test]
fn the_service_syncs_indexes_says_idle_and_ends_with_nothing_loaded_when_nothing_is_new() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut service, sink, _tx, _shared) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    let names: Vec<String> = sink
        .all()
        .iter()
        .map(|e| e["event"].as_str().unwrap().to_owned())
        .collect();
    for wanted in ["scanning", "sync", "file", "summary", "idle", "exit"] {
        assert!(
            names.contains(&wanted.to_owned()),
            "{wanted} missing in {names:?}"
        );
    }
    assert_eq!(log.opened.load(Ordering::SeqCst), 1);
    assert_eq!(sink.named("exit")[0]["reason"], "idle");
    drop(service);

    // The second process: nothing changed, so the model is not loaded.
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut service, sink, _tx, _shared) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
    assert!(sink.named("file").is_empty());
    assert_eq!(sink.named("sync")[0]["unchanged"], 1);
}

#[test]
fn stop_ends_the_service_with_a_reason() {
    let bench = Bench::new();
    for n in 0..5 {
        bench.write(&format!("f{n}.py"), &python(n));
    }
    let (mut service, sink, tx, _shared) = open(&bench, FakeSource::new());
    tx.send(Command::Stop).unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert_eq!(sink.named("exit")[0]["reason"], "stop");
}

#[test]
fn a_model_that_is_not_there_is_said_not_loaded_for() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let mut source = FakeSource::new();
    source.available = false;
    let (mut service, sink, _tx, _shared) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert_eq!(sink.named("waiting")[0]["for"], "model");
}

#[test]
fn without_a_model_the_files_are_still_found_by_their_words_and_the_service_says_it_waits_for_the_model()
 {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    bench.write("b.py", &python(2));
    let mut source = FakeSource::new();
    source.available = false;
    let log = source.log.clone();
    let (mut service, sink, _tx, _shared) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    let dump = bench.dump();
    assert!(
        dump.contains("a.py code done") && dump.contains("b.py code done"),
        "{dump}"
    );
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
    let waiting = &sink.named("waiting")[0];
    assert_eq!(waiting["for"], "model");
    assert_eq!(waiting["pending"], 0);
    assert_eq!(waiting["code_meaning_waiting"], 2);
    // The model comes: the vectors are made and the index is the one a full run makes.
    let (mut service, _, _tx, _shared) = open(&bench, FakeSource::new());
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    let reference = full_index(&[
        ("a.py".to_owned(), python(1)),
        ("b.py".to_owned(), python(2)),
    ]);
    assert_eq!(bench.dump(), reference.dump());
}

#[test]
fn the_exit_codes_are_the_documented_ones() {
    assert_eq!(
        [
            app::exit::DONE,
            app::exit::FAILED,
            app::exit::RESTART,
            app::exit::WAITED,
            app::exit::STOPPED
        ],
        [0, 1, 75, 76, 77]
    );
}

#[test]
fn the_service_ends_with_the_restart_code_over_the_memory_limit_and_the_stop_code_when_it_cannot_go_on()
 {
    let bench = Bench::new();
    for n in 0..200 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut host = FakeHost::new();
    host.footprint_when = Some((log, 500 << 20));
    let mut service = Service::open(
        options(&bench),
        source,
        host,
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::RESTART);
    assert_eq!(sink.named("restart").len(), 1);
    assert_eq!(sink.named("exit")[0]["status"], 75);
    drop(service);

    // A process started after a restart that goes over the limit again before it has finished ten files is the end,
    // not another restart.
    let bench = Bench::new();
    for n in 0..30 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut host = FakeHost::new();
    host.footprint_when = Some((log, 500 << 20));
    let mut opts = options(&bench);
    opts.restarted = true;
    let mut service = Service::open(
        opts,
        source,
        host,
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::STOPPED);
    assert_eq!(sink.named("stop").len(), 1);
}

#[test]
fn waiting_long_with_the_model_ends_with_its_own_code() {
    let bench = Bench::new();
    for n in 0..20 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut host = FakeHost::new();
    host.hot_when = Some(log);
    let mut service = Service::open(
        options(&bench),
        source,
        host,
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::WAITED);
    assert_eq!(sink.named("exit")[0]["status"], 76);
    assert!(!sink.named("held").is_empty());
}

fn tree() -> Vec<(String, String)> {
    (0..12)
        .map(|n| (format!("src/f{n:02}.py"), python(n)))
        .collect()
}

fn built(files: &[(String, String)]) -> (Bench, Service<FakeSource, FakeHost>, Arc<Recorder>) {
    let bench = Bench::new();
    for (name, text) in files {
        bench.write(name, text);
    }
    let (mut service, sink, tx, _shared) = open(&bench, FakeSource::new());
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(tx);
    (bench, service, sink)
}

fn after_changed(service: &mut Service<FakeSource, FakeHost>, paths: Vec<PathBuf>) {
    service.queue_changed(paths);
    service.sync_changed().unwrap();
    app_run(service);
}

fn app_run(service: &mut Service<FakeSource, FakeHost>) {
    service.indexer().shared.sync.store(false, Ordering::SeqCst);
    service.indexer().run().unwrap();
}

#[test]
fn changed_for_an_edit_and_a_delete_ends_with_the_index_of_the_new_tree() {
    let files = tree();
    let (bench, mut service, _sink) = built(&files);
    let mut final_tree = files.clone();

    // An edit.
    let edited = bench.write("src/f03.py", &python(103));
    final_tree[3].1 = python(103);
    after_changed(&mut service, vec![edited]);

    // A delete.
    let gone = bench.code().join("src/f05.py");
    std::fs::remove_file(&gone).unwrap();
    final_tree.retain(|(n, _)| n != "src/f05.py");
    after_changed(&mut service, vec![gone]);

    drop(service);
    let reference = full_index(&final_tree);
    assert_eq!(bench.dump(), reference.dump());
}

#[test]
fn changed_for_a_whole_folder_added_and_removed() {
    let files = tree();
    let (bench, mut service, _sink) = built(&files);
    let mut final_tree = files.clone();

    for n in 0..4 {
        let name = format!("new/n{n}.py");
        bench.write(&name, &python(200 + n));
        final_tree.push((name, python(200 + n)));
    }
    after_changed(&mut service, vec![bench.code().join("new")]);
    let mid = bench.dump();
    assert!(mid.contains("/new/n0.py code done"), "{mid}");

    std::fs::remove_dir_all(bench.code().join("src")).unwrap();
    final_tree.retain(|(n, _)| !n.starts_with("src/"));
    after_changed(&mut service, vec![bench.code().join("src")]);

    drop(service);
    let reference = full_index(&final_tree);
    assert_eq!(bench.dump(), reference.dump());
}

#[test]
fn changed_paths_are_worked_first_and_known_content_stays_out_of_the_encoder() {
    let files = tree();
    let bench = Bench::new();
    for (name, text) in &files {
        bench.write(name, text);
    }
    let (mut service, sink, tx, _shared) = open(&bench, FakeSource::new());
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(tx);
    // A copy of known content, named by `changed`: the sync sees a new file and the run never opens the model.
    let copy = bench.write("src/copy.py", &python(1));
    drop(service);
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut service, _sink2, _tx, _shared) = open(&bench, source);
    service.queue_changed(vec![copy]);
    service.sync_changed().unwrap();
    app_run(&mut service);
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
    assert!(sink.named("sync")[0]["added"].as_u64().unwrap() >= 12);
    let _: Value = Value::Null;
}

#[test]
fn changed_for_a_rename_moves_the_file_and_the_encoder_is_never_asked() {
    let files = tree();
    let (bench, mut service, _sink) = built(&files);
    let before = bench.dump();
    let from = bench.code().join("src/f07.py");
    let to = bench.code().join("src/renamed.py");
    std::fs::rename(&from, &to).unwrap();
    let source_log = {
        // A service of its own over the same index, so the model count is its own.
        drop(service);
        let source = FakeSource::new();
        let log = source.log.clone();
        let (s, _sink, _tx, _shared) = open(&bench, source);
        service = s;
        log
    };
    after_changed(&mut service, vec![from, to]);
    assert_eq!(
        source_log.opened.load(Ordering::SeqCst),
        0,
        "a moved file has known content"
    );
    drop(service);
    let after = bench.dump();
    // The same content under the new name, and nothing else different: the one line with the file's name changes.
    let moved_line = |text: &str| {
        text.lines()
            .find(|l| l.starts_with("file ") && l.contains("f07.py") || l.contains("renamed.py"))
            .map(str::to_owned)
    };
    assert!(moved_line(&before).unwrap().contains("f07.py"));
    let hash = |l: &str| l.split(' ').rev().nth(1).unwrap().to_owned();
    assert_eq!(
        hash(&moved_line(&before).unwrap()),
        hash(&moved_line(&after).unwrap())
    );
    assert!(moved_line(&after).unwrap().contains("renamed.py"));
    assert_eq!(before.lines().count(), after.lines().count());
}

#[test]
fn documents_and_code_go_to_two_indexes_with_one_model_and_a_code_search_opens_only_the_code_one() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
        notes.join("plan.md"),
        "The plan for the spring has enough words to count as prose for sure.\n",
    )
    .unwrap();
    let mut opts = options(&bench);
    opts.config.main.push(notes);
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        source,
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert_eq!(log.opened.load(Ordering::SeqCst), 1, "one model for both");
    assert!(bench.index.join("main/engine.sqlite").is_file());
    assert!(bench.index.join("code/engine.sqlite").is_file());
    assert!(bench.dump().contains("a.py code done"));
    assert!(!bench.dump().contains("plan.md"));
    let main = app::index_view::IndexView::open(&bench.index.join("main")).unwrap();
    assert_eq!(main.known_files().count(), 1);
    // The sync events say which index they are about.
    let syncs = sink.named("sync");
    assert_eq!(syncs.len(), 2);
    assert!(syncs.iter().any(|e| e["code"] == true));
    assert!(syncs.iter().any(|e| e["code"] == false));
    // A code search opens the code index and leaves the other closed.
    let mut found = app::search::Searcher::open(&bench.index.join("code")).unwrap();
    assert_eq!(
        found
            .search(&app::search::Query::new("function_1", true))
            .unwrap()
            .hits
            .len(),
        1
    );
}

/// More new files than `new_limit`, as a first run over a person's folders is: the service doesn't call them fresh,
/// `index` does.
fn many_files(bench: &Bench) {
    for n in 0..80 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
}

#[test]
fn index_and_the_service_make_the_same_batches_and_commits_for_the_same_files() {
    let once = Bench::new();
    many_files(&once);
    let source = FakeSource::new();
    let once_log = source.log.clone();
    let (mut service, _sink, _tx, _shared) = open(&once, source);
    service.once().unwrap();
    let once_commits = service.indexer().stats.commits;
    drop(service);

    let served = Bench::new();
    many_files(&served);
    let source = FakeSource::new();
    let served_log = source.log.clone();
    let (mut service, _sink, _tx, _shared) = open(&served, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    let served_commits = service.indexer().stats.commits;

    assert_eq!(
        served_log.batches.load(Ordering::SeqCst),
        once_log.batches.load(Ordering::SeqCst)
    );
    assert_eq!(served_commits, once_commits);
}

#[test]
fn the_service_encodes_at_utility_priority_not_background() {
    let bench = Bench::new();
    many_files(&bench);
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut service, _sink, _tx, _shared) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    let classes = log.qos.lock().unwrap().clone();
    assert!(!classes.is_empty());
    assert!(
        classes.iter().all(|c| *c == Some(0x11)),
        "the encoding thread ran at {classes:?}, not utility (0x11)"
    );
}

#[test]
fn the_summary_carries_the_rests() {
    let bench = Bench::new();
    many_files(&bench);
    let (mut service, sink, _tx, _shared) = open(&bench, FakeSource::new());
    service.serve().unwrap();
    let stats = &sink.named("summary")[0]["stats"];
    for key in [
        "rests",
        "rests_asked_ms",
        "rests_slept_ms",
        "rests_worst_over_ms",
    ] {
        assert!(stats[key].is_u64(), "{key} missing in {stats}");
    }
}

/// A process started by a restart that goes over the limit after it has finished enough files is asked to restart
/// again, not stopped for good as "limit too low".
#[test]
fn a_restarted_process_over_the_limit_after_many_files_restarts_again() {
    let bench = Bench::new();
    for n in 0..200 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut host = FakeHost::new();
    host.over_after_batches = Some((log, 5));
    let mut opts = options(&bench);
    opts.restarted = true;
    let mut service = Service::open(
        opts,
        source,
        host,
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    // A commit every 16 stretches, so files are finished while the run goes on.
    service.indexer().settings.commit_stretches = 16;
    let code = service.serve().unwrap();
    let done = sink.named("file").len();
    assert!(done >= 21, "only {done} files finished before the limit");
    assert_eq!(code, app::exit::RESTART);
}

/// Documents waiting as backlog (backfill off) must not hide a fresh file on the code side.
#[test]
fn fresh_code_is_indexed_while_document_backlog_waits_with_backfill_off() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for n in 0..5 {
        std::fs::write(
            notes.join(format!("n{n}.md")),
            format!("Note number {n} has enough words to count as prose for sure, really.\n"),
        )
        .unwrap();
    }
    let mut opts = options(&bench);
    opts.config.main.push(notes);
    opts.backfill = false;
    opts.new_limit = 1; // 5 documents are backlog, the 1 code file is fresh
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert!(bench.dump().contains("a.py code done"), "{}", bench.dump());
}

#[test]
fn a_side_whose_folders_were_all_taken_away_is_emptied_by_a_prune() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let (mut service, _sink, _tx, _shared) = open(&bench, FakeSource::new());
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert!(bench.dump().contains("a.py code done"));

    // The code folder is taken away; only a documents folder is left, and the service is started with --prune.
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let mut opts = options(&bench);
    opts.config.code.clear();
    opts.config.main.push(notes);
    opts.prune = true;
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert!(!bench.dump().contains("a.py"), "{}", bench.dump());
    assert_eq!(sink.named("pruned")[0]["code"], true);
}

/// A second start of the service over the same index, with these folders and `--prune`.
fn prune_run(bench: &Bench, code: Vec<PathBuf>) -> (Arc<Recorder>, Arc<common::Log>) {
    let mut opts = options(bench);
    opts.config.code = code.into_iter().map(crawl::CodeFolder::new).collect();
    opts.prune = true;
    let sink = Arc::new(Recorder::default());
    let source = FakeSource::new();
    let log = source.log.clone();
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        source,
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    (sink, log)
}

#[test]
fn a_prune_keeps_the_files_of_a_folder_that_is_still_chosen_even_when_a_folder_inside_it_was_taken_away()
 {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    bench.write("lib/b.py", &python(2));
    // Both the code folder and the one inside it were chosen: b.py is filed under the inner one.
    let (code, inner) = (bench.code(), bench.code().join("lib"));
    let mut opts = options(&bench);
    opts.config.code = vec![
        crawl::CodeFolder::new(code.clone()),
        crawl::CodeFolder::new(inner),
    ];
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        Arc::new(Recorder::default()) as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert!(bench.dump().contains("b.py code done"), "{}", bench.dump());

    // The inner folder is taken away; the outer one stays, and the start has --prune.
    let (sink, log) = prune_run(&bench, vec![code]);
    assert!(
        sink.named("pruned").is_empty(),
        "{:?}",
        sink.named("pruned")
    );
    assert!(
        log.texts.lock().unwrap().is_empty(),
        "nothing was read again: {:?}",
        log.texts.lock().unwrap()
    );
    let dump = bench.dump();
    assert!(
        dump.contains("a.py code done") && dump.contains("b.py code done"),
        "{dump}"
    );
}

#[test]
fn a_prune_keeps_the_files_of_a_chosen_folder_that_is_not_there_now() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let (_sink, _log) = prune_run(&bench, vec![bench.code()]);
    assert!(bench.dump().contains("a.py code done"), "{}", bench.dump());
    // An unplugged drive: the folder is chosen and gone (its real name can't be asked for either).
    std::fs::rename(bench.code(), bench.root.path().join("away")).unwrap();
    let (sink, _log) = prune_run(&bench, vec![bench.code()]);
    assert!(
        sink.named("pruned").is_empty(),
        "{:?}",
        sink.named("pruned")
    );
    assert!(bench.dump().contains("a.py code done"), "{}", bench.dump());
}

#[cfg(unix)]
#[test]
fn a_prune_keeps_the_files_of_a_folder_that_is_now_given_by_a_link() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    // (First by the folder's real name: the files are filed under the spelling they were found by.)
    let real = std::fs::canonicalize(bench.code()).unwrap();
    let (_sink, _log) = prune_run(&bench, vec![real]);
    assert!(bench.dump().contains("a.py code done"), "{}", bench.dump());
    // The same folder, named through a link (as /var is for /private/var): its files are where they were.
    let link = bench.root.path().join("link");
    std::os::unix::fs::symlink(bench.code(), &link).unwrap();
    let (sink, log) = prune_run(&bench, vec![link]);
    assert!(
        sink.named("pruned").is_empty(),
        "{:?}",
        sink.named("pruned")
    );
    assert!(
        log.texts.lock().unwrap().is_empty(),
        "nothing was encoded again: {:?}",
        log.texts.lock().unwrap()
    );
}

#[test]
fn an_index_held_by_another_process_is_waited_for_once_said_and_not_a_crash() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::write(code.join("a.py"), "def a():\n    return 1\n").unwrap();
    let index = dir.path().join("index");
    let held = app::identity::Side::Code.dir(&index);
    let (writer, _) = store::Writer::open(&held, app::identity::store_config("")).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--linger", "0"])
        .arg("--index")
        .arg(&index)
        .arg("--code-root")
        .arg(&code)
        .env("HOME", "")
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(v);
            }
        }
    });
    let first = rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(first["event"], "waiting", "{first}");
    assert_eq!(first["for"], "other process");
    // Still waiting 6 s later (one retry has passed), and nothing else was said meanwhile.
    std::thread::sleep(Duration::from_secs(6));
    drop(writer);
    let mut saw_sync = false;
    while let Ok(v) = rx.recv_timeout(Duration::from_secs(20)) {
        assert_ne!(v["event"], "waiting", "said twice: {v}");
        if v["event"] == "sync" {
            saw_sync = true;
            break;
        }
    }
    assert!(saw_sync);
    stdin.write_all(b"stop\n").unwrap();
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn when_stdout_is_gone_the_service_stops_in_order_and_exits_with_zero() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--linger", "600"])
        .arg("--index")
        .arg(dir.path().join("index"))
        .arg("--code-root")
        .arg(&code)
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    // Idle (nothing to index): the program waits for commands. Close the reading end, then ask for something to say.
    std::thread::sleep(Duration::from_secs(2));
    drop(out);
    stdin.write_all(b"sync\n").unwrap();
    stdin.flush().unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            panic!("still running 20 s after its stdout went away");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(status.code(), Some(0));
}

// ---- fresh files that can never run, a lost settings file, and the other side's fresh files ----

fn main_states(bench: &Bench) -> Vec<(String, String)> {
    let view = app::index_view::IndexView::open(&bench.index.join("main")).unwrap();
    view.file_dump()
        .unwrap()
        .into_iter()
        .map(|(path, _, state, ..)| (path, state))
        .collect()
}

/// Five documents with nothing in them: each is finished without the encoder, so nothing but the loop itself can wait.
fn empty_notes(bench: &Bench) -> PathBuf {
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for n in 0..5 {
        std::fs::write(notes.join(format!("n{n}.md")), "").unwrap();
    }
    notes
}

#[test]
fn a_fresh_path_that_will_never_run_does_not_make_the_backlog_of_the_other_side_give_way_for_ever()
{
    let bench = Bench::new();
    let notes = empty_notes(&bench);
    let mut opts = options(&bench);
    opts.config.main.push(notes);
    opts.new_limit = 0; // the documents are backlog
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let sink = Arc::new(Recorder::default());
        let mut service = Service::open(
            opts,
            FakeSource::new(),
            FakeHost::new(),
            sink.clone() as Arc<dyn Sink>,
            rx,
            Arc::new(Shared::default()),
        )
        .unwrap();
        // A file the watcher named that was gone before its turn: it stays in the code side's list of fresh files.
        service.indexer().activate(app::identity::Side::Code);
        service
            .indexer()
            .mark_fresh(["/gone/before/its/run.py".to_owned()]);
        service.indexer().activate(app::identity::Side::Main);
        let code = service.serve().unwrap();
        let _ = done_tx.send(());
        let waited: Duration = service.indexer().host.waits.iter().sum();
        let turns = service.indexer().host.waits.len();
        (code, sink.named("exit"), waited, turns)
    });
    let spun = done_rx.recv_timeout(Duration::from_secs(5)).is_err();
    if spun {
        tx.send(Command::Stop).unwrap();
    }
    let (code, exit, waited, turns) = handle.join().unwrap();
    assert_eq!(code, app::exit::DONE);
    assert!(!spun, "the loop went round without end: {exit:?}");
    let states = main_states(&bench);
    assert_eq!(states.len(), 5, "{states:?}");
    assert!(states.iter().all(|(_, s)| s != "pending"), "{states:?}");
    // A turn that does nothing waits; over a minute of the fake clock there are few of them.
    assert!(
        waited <= Duration::from_secs(60) && turns <= 120,
        "{turns} turns, {waited:?}"
    );
}

#[test]
fn a_fresh_file_that_is_renamed_before_its_run_is_still_fresh_under_its_new_name() {
    let (bench, mut service, _sink) = built(&tree());
    let before = bench.write("src/before.py", &python(500));
    service.queue_changed(vec![before.clone()]);
    service.sync_changed().unwrap();
    let before = before.to_string_lossy().into_owned();
    assert!(service.indexer().fresh.contains(&before));

    let after = bench.code().join("src/after.py");
    std::fs::rename(&before, &after).unwrap();
    service.queue_changed(vec![PathBuf::from(&before), after.clone()]);
    service.sync_changed().unwrap();
    let after = after.to_string_lossy().into_owned();
    let fresh = service.indexer().fresh.clone();
    assert!(fresh.contains(&after), "{fresh:?}");
    assert!(!fresh.contains(&before), "{fresh:?}");
}

#[test]
fn with_no_folders_at_all_a_prune_removes_nothing_from_either_index_and_says_so() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let (mut service, _sink, _tx, _shared) = open(&bench, FakeSource::new());
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert!(bench.dump().contains("a.py code done"));

    // The settings file was lost: no folder is chosen on either side.
    let mut opts = options(&bench);
    opts.config.code.clear();
    opts.prune = true;
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    drop(service);
    assert!(bench.dump().contains("a.py code done"), "{}", bench.dump());
    assert_eq!(sink.named("prune_skipped").len(), 1, "{:?}", sink.all());
    assert!(sink.named("pruned").is_empty());
}

/// The reverse of the code-first test above: fresh documents are indexed while a code backlog waits.
#[test]
fn fresh_documents_are_indexed_while_code_backlog_waits_with_backfill_off() {
    let bench = Bench::new();
    for n in 0..5 {
        bench.write(&format!("f{n}.py"), &python(n));
    }
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
        notes.join("plan.md"),
        "The plan for the spring has enough words to count as prose for sure, really.\n",
    )
    .unwrap();
    let mut opts = options(&bench);
    opts.config.main.push(notes);
    opts.backfill = false;
    opts.new_limit = 1; // 5 code files are backlog, the 1 document is fresh
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        opts,
        FakeSource::new(),
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    let states = main_states(&bench);
    assert!(
        states
            .iter()
            .any(|(p, s)| p.ends_with("plan.md") && s == "done"),
        "{states:?}"
    );
    assert!(!bench.dump().contains("code done"), "{}", bench.dump());
}
