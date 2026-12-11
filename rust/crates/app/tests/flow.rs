//! The indexing flow, with a fake encoder and a clock that is a number.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::indexer::RunEnd;
use common::*;
use std::sync::atomic::Ordering;

fn python(n: usize) -> String {
    format!(
        "def function_{n}(a, b):\n    # computes something useful, number {n}\n    return a + b + {n}\n"
    )
}

fn finished(end: app::error::Result<RunEnd>) -> RunEnd {
    must_finish(end)
}

fn texts(log: &Log) -> Vec<String> {
    log.texts.lock().unwrap().clone()
}

#[test]
fn known_content_never_reaches_the_encoder() {
    let bench = Bench::new();
    let a = python(1);
    bench.write("a.py", &a);
    bench.write("b.py", &a);
    bench.write("c.py", &python(2));
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    // Two contents went through the encoder, the copy did not.
    assert_eq!(texts(&log).len(), 2, "{:?}", texts(&log));
    assert_eq!(indexer.stats.duplicates, 1);
    drop(indexer);

    // A third copy, in a later run: the content is known by then.
    bench.write("d.py", &a);
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert_eq!(
        log.opened.load(Ordering::SeqCst),
        0,
        "the model was loaded for a copy"
    );
    assert_eq!(log.batches.load(Ordering::SeqCst), 0);
    let dump = bench.dump();
    let hash_of = |name: &str| {
        dump.lines()
            .find(|l| l.contains(name))
            .map(|l| l.split(' ').rev().nth(1).unwrap().to_owned())
    };
    assert_eq!(hash_of("/a.py"), hash_of("/d.py"));
    assert!(hash_of("/a.py").is_some_and(|h| h.len() == 64));
}

#[test]
fn a_sync_with_nothing_new_does_not_load_the_model() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    finished(indexer.run());
    drop(indexer);

    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    let summary = bench.sync(&mut indexer);
    assert_eq!((summary.added, summary.changed, summary.removed), (0, 0, 0));
    assert_eq!(summary.unchanged, 1);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
}

#[test]
fn files_with_nothing_for_the_encoder_never_load_it() {
    let bench = Bench::new();
    bench.write("numbers.py", "1 2 3 4 5 6\n7 8 9 10 11\n");
    bench.write(
        "key.py",
        "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\n",
    );
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
    let d = bench.dump();
    assert!(d.contains("numbers.py code done"), "{d}");
    assert!(d.contains("key.py code skipped"), "{d}");
}

#[test]
fn a_batch_mixes_several_files_and_a_long_stretch_runs_alone() {
    let bench = Bench::new();
    for n in 0..20 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    // Lines of single letters: one stretch of 1,800 characters is some 900 of the fake encoder's tokens, more than the
    // first batch size (512), so it runs alone.
    let line = "x ".repeat(30);
    let body: Vec<String> = (0..60)
        .map(|i| {
            if i == 0 {
                format!("# zzmarker {line}")
            } else {
                line.clone()
            }
        })
        .collect();
    bench.write("zlong.py", &(body.join("\n") + "\n"));
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    let sizes = log.sizes.lock().unwrap().clone();
    assert!(
        sizes.contains(&16),
        "short stretches share a batch up to 16: {sizes:?}"
    );
    assert!(sizes.iter().all(|&n| n <= 16));
    // The long one is alone in its batch.
    let all = texts(&log);
    let at = all.iter().position(|t| t.contains("zzmarker")).unwrap();
    let mut seen = 0;
    for size in &sizes {
        if at >= seen && at < seen + size {
            assert_eq!(*size, 1, "{sizes:?}");
        }
        seen += size;
    }
}

#[test]
fn the_governor_is_asked_before_every_batch() {
    let bench = Bench::new();
    for n in 0..40 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let mut host = FakeHost::new();
    host.tick = std::time::Duration::from_millis(1);
    let (mut indexer, _) = bench.indexer_with(source, host, |s| {
        s.limits.share = governor::GraphicsShare::Balanced
    });
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    let batches = log.batches.load(Ordering::SeqCst);
    assert!(batches >= 3);
    // Full share: a rest is owed after a batch only when the chip was busy more than the clock moved; the fake batches
    // take 20 ms of model time, and the clock moves 1 ms between readings, so rests were asked for and taken.
    assert!(
        indexer.host.waits.len() >= batches - 1,
        "waits {:?}",
        indexer.host.waits.len()
    );
}

#[test]
fn a_kill_at_any_batch_then_a_restart_ends_with_the_same_index() {
    let make = |bench: &Bench| {
        for n in 0..30 {
            bench.write(&format!("d{}/f{n:02}.py", n % 3), &python(n % 22));
        }
        bench.write(
            "notes.md",
            "Some notes about the plan, with enough words to count as prose here.\n",
        );
    };
    let tune = |s: &mut app::indexer::Settings| s.commit_stretches = 4;

    let reference = Bench::new();
    make(&reference);
    let (mut indexer, _) = reference.indexer_with(FakeSource::new(), FakeHost::new(), tune);
    reference.sync(&mut indexer);
    finished(indexer.run());
    let total = indexer.stats.batches;
    let expected = {
        drop(indexer);
        reference.dump()
    };
    assert!(total >= 2);

    for die in 0..=total {
        let bench = Bench::new();
        make(&bench);
        let mut source = FakeSource::new();
        source.die_at_batch = Some(die);
        let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
        bench.sync(&mut indexer);
        let first = indexer.run();
        assert_eq!(first.is_err(), die < total, "die {die}: {first:?}");
        drop(indexer);
        // The next process goes on from what the index holds.
        let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), tune);
        bench.sync(&mut indexer);
        assert_eq!(finished(indexer.run()), RunEnd::Done);
        drop(indexer);
        assert_eq!(bench.dump(), expected, "killed at batch {die}");
    }
}

#[test]
fn a_failure_at_every_step_of_a_commit_leaves_the_same_index_after_a_restart() {
    let make = |bench: &Bench| {
        for n in 0..12 {
            bench.write(&format!("f{n:02}.py"), &python(n));
        }
    };
    let reference = Bench::new();
    make(&reference);
    let (mut indexer, _) = reference.indexer(FakeSource::new(), FakeHost::new());
    reference.sync(&mut indexer);
    finished(indexer.run());
    drop(indexer);
    let expected = reference.dump();

    for step in [
        "after-vector-write",
        "after-vector-sync",
        "before-commit",
        "after-commit",
    ] {
        let bench = Bench::new();
        make(&bench);
        let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| {
            s.commit_stretches = 5
        });
        bench.sync(&mut indexer);
        indexer.writer.fail_at(step);
        assert!(indexer.run().is_err(), "{step}");
        drop(indexer);
        let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
        bench.sync(&mut indexer);
        assert_eq!(finished(indexer.run()), RunEnd::Done);
        drop(indexer);
        assert_eq!(bench.dump(), expected, "failed at {step}");
    }
}

#[test]
fn over_the_memory_limit_the_open_file_is_finished_and_the_run_ends_with_restart() {
    let bench = Bench::new();
    for n in 0..30 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let mut host = FakeHost::new();
    // 500 MB more once a model is open, against a limit of 400.
    host.footprint_when = Some((log, 500 << 20));
    let (mut indexer, _) = bench.indexer_with(source, host, |s| s.commit_stretches = 1000);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Restart);
    let d = bench.dump();
    let done = d
        .lines()
        .filter(|l| l.starts_with("file ") && l.contains(" code done "))
        .count();
    assert!(done >= 1, "nothing was committed:\n{d}");
    // Whatever is done has all its stretches: a file done has a content with stretches.
    for line in d
        .lines()
        .filter(|l| l.starts_with("file ") && l.contains(" code done "))
    {
        let hash = line.split(' ').rev().nth(1).unwrap();
        assert!(
            d.lines()
                .any(|l| l.starts_with("stretch ") && l.contains(hash)),
            "{line}"
        );
    }
    drop(indexer);

    // A fresh process, started after a restart, goes on and ends with everything done.
    let (mut indexer, _) =
        bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| s.restarted = true);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    let reference = Bench::new();
    for n in 0..30 {
        reference.write(&format!("f{n:02}.py"), &python(n));
    }
    let (mut indexer, _) = reference.indexer(FakeSource::new(), FakeHost::new());
    reference.sync(&mut indexer);
    finished(indexer.run());
    drop(indexer);
    assert_eq!(bench.dump(), reference.dump());
}

#[test]
fn a_restarted_process_that_goes_over_again_early_is_stopped_not_restarted() {
    let bench = Bench::new();
    for n in 0..30 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let mut host = FakeHost::new();
    host.footprint_when = Some((log, 500 << 20));
    let (mut indexer, _) = bench.indexer_with(source, host, |s| s.restarted = true);
    bench.sync(&mut indexer);
    match finished(indexer.run()) {
        RunEnd::GovernorStop(why) => assert!(why.contains("memory limit"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn waiting_with_the_model_loaded_for_over_thirty_seconds_ends_the_run_so_a_fresh_one_waits_without_it()
 {
    let bench = Bench::new();
    for n in 0..30 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let mut host = FakeHost::new();
    host.hot_when = Some(log.clone());
    let (mut indexer, _) = bench.indexer_with(source, host, |s| s.commit_stretches = 1000);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::WaitedLong);
    let waited: std::time::Duration = indexer.host.waits.iter().sum();
    assert!(waited >= std::time::Duration::from_secs(30), "{waited:?}");
    assert!(waited < std::time::Duration::from_secs(60), "{waited:?}");
    assert_eq!(log.opened.load(Ordering::SeqCst), 1);
}

#[test]
fn waiting_without_the_model_loaded_never_ends_the_run_and_never_loads_it() {
    let bench = Bench::new();
    for n in 0..5 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let mut host = FakeHost::new();
    host.hot = true;
    host.stop_after_waits = Some(20); // 20 waits of 10 s: far past 30 s
    let (mut indexer, _) = bench.indexer(source, host);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Stopped);
    assert_eq!(indexer.host.waits.len(), 20);
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
}

#[test]
fn a_stop_command_ends_the_run_with_nothing_half_written() {
    let bench = Bench::new();
    for n in 0..10 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.shared.stop.stop();
    assert_eq!(finished(indexer.run()), RunEnd::Stopped);
    drop(indexer);
    let d = bench.dump();
    assert_eq!(
        d.lines().filter(|l| l.contains(" code done ")).count(),
        0,
        "{d}"
    );
}

#[test]
fn a_file_that_changes_while_it_is_read_is_tried_again_and_then_left_pending() {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static ATTEMPTS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    fn flaky(path: &std::path::Path, limit: u64) -> app::read::Read {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let n = {
            let mut guard = ATTEMPTS.lock().unwrap();
            let map = guard.get_or_insert_with(HashMap::new);
            let n = map.entry(name.clone()).or_default();
            *n += 1;
            *n
        };
        if name == "flaky.py" && n < 3 || name == "hopeless.py" {
            return app::read::Read::Changed;
        }
        app::read::read_file(path, limit)
    }
    let bench = Bench::new();
    bench.write("flaky.py", &python(1));
    bench.write("hopeless.py", &python(2));
    bench.write("fine.py", &python(3));
    let (mut indexer, _) =
        bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| s.reader = flaky);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    let d = bench.dump();
    assert!(d.contains("flaky.py code done"), "{d}");
    assert!(d.contains("fine.py code done"), "{d}");
    assert!(d.contains("hopeless.py code pending"), "{d}");
    assert_eq!(ATTEMPTS.lock().unwrap().as_ref().unwrap()["hopeless.py"], 3);
}

#[test]
fn a_file_that_cannot_be_read_is_recorded_with_its_reason_and_the_run_goes_on() {
    use std::os::unix::fs::PermissionsExt;
    let bench = Bench::new();
    let locked = bench.write("locked.py", &python(1));
    bench.write("fine.py", &python(2));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    let d = bench.dump();
    assert!(
        d.contains("locked.py code failed can't be opened: permission denied"),
        "{d}"
    );
    assert!(d.contains("fine.py code done"), "{d}");
}

#[test]
fn a_full_disk_pauses_with_an_event_and_nothing_is_lost() {
    let bench = Bench::new();
    for n in 0..6 {
        bench.write(&format!("f{n:02}.py"), &python(n));
    }
    let mut host = FakeHost::new();
    host.stop_after_waits = Some(2);
    let (mut indexer, sink) = bench.indexer(FakeSource::new(), host);
    bench.sync(&mut indexer);
    indexer.writer.set_disk_full(true);
    assert!(indexer.run().is_err());
    assert_eq!(sink.named("paused").len(), 1);
    assert_eq!(sink.named("paused")[0]["why"], "The disk is full");
    drop(indexer);
    // Room again: the next run finishes the work.
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    assert_eq!(
        bench
            .dump()
            .lines()
            .filter(|l| l.contains(" code done "))
            .count(),
        6
    );
}

#[test]
fn document_folders_are_read_as_chunks_titled_by_the_file_name() {
    let bench = Bench::new();
    let notes = bench.root.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
        notes.join("Plan.md"),
        "The plan for the spring has enough words to count as prose for sure.\n",
    )
    .unwrap();
    let main = app::identity::Side::Main.dir(&bench.index);
    let (writer, _) = store::Writer::open(&main, app::identity::store_config("")).unwrap();
    let view = app::index_view::IndexView::open(&main).unwrap();
    let mut config = crawl::Config::default();
    config.main.push(notes.clone());
    let plan = crawl::Plan::new(&config);
    let source = FakeSource::new();
    let log = source.log.clone();
    let settings = app::indexer::Settings::new(
        governor::Limits::default(),
        config.limits.clone(),
        String::new(),
    );
    let sink = std::sync::Arc::new(app::emit::Recorder::default());
    let shared = std::sync::Arc::new(app::indexer::Shared::default());
    shared.backfill.store(true, Ordering::SeqCst);
    let mut indexer = app::indexer::Indexer::new(
        writer,
        view,
        plan,
        settings,
        FakeHost::new(),
        source,
        sink,
        shared,
    );
    let cancel = std::sync::atomic::AtomicBool::new(false);
    app::sync::full(
        &mut indexer.writer,
        &indexer.view,
        &indexer.plan,
        &mut app::sync::Held::default(),
        std::time::Instant::now(),
        &cancel,
    )
    .unwrap();
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert_eq!(
        texts(&log),
        [
            "title: Plan | text: The plan for the spring has enough words to count as prose for sure."
        ]
    );
}

#[test]
fn a_file_edited_between_the_sync_and_the_read_stays_pending_three_tries_then_a_new_sync_reads_it()
{
    use std::sync::atomic::AtomicUsize;
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn edited_first(path: &std::path::Path, limit: u64) -> app::read::Read {
        if path.file_name().is_some_and(|n| n == "edit.py")
            && CALLS.fetch_add(1, Ordering::SeqCst) == 0
        {
            // After the sync saw the file, before the reader opens it: the store's record is of the old file.
            std::fs::write(path, python(99)).unwrap();
        }
        app::read::read_file(path, limit)
    }
    let bench = Bench::new();
    bench.write("edit.py", &python(1));
    bench.write("other.py", &python(2));
    let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| {
        s.reader = edited_first
    });
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    // What the reader saw is not what the record says: the file is not called done on a record of something else.
    assert!(bench.dump_of(&indexer).contains("edit.py code pending"));
    assert!(bench.dump_of(&indexer).contains("other.py code done"));
    assert_eq!(CALLS.load(Ordering::SeqCst), 3, "three tries");
    // The run asks for a sync, which updates the record; then the file is read and done.
    assert!(indexer.shared.sync.load(Ordering::SeqCst));
    bench.sync(&mut indexer);
    indexer.sync_done();
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    let new_hash = blake3::hash(python(99).as_bytes()).to_hex().to_string();
    assert!(
        bench
            .dump()
            .contains(&format!("edit.py code done  {new_hash}"))
    );
}

#[test]
fn content_purged_between_the_look_at_what_is_known_and_the_commit_is_read_again() {
    use std::sync::atomic::AtomicBool;
    static PURGED: AtomicBool = AtomicBool::new(false);
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    {
        let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
        bench.sync(&mut indexer);
        assert_eq!(finished(indexer.run()), RunEnd::Done);
    }
    // a.py becomes something else, so its old content is referenced by nothing; b.py is that old content, which the
    // indexer finds known and links without reading it into the encoder.
    bench.write("a.py", &python(2));
    bench.write("b.py", &python(1));
    let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| {
        s.before_commit = |writer| {
            if !PURGED.swap(true, Ordering::SeqCst) {
                writer.purge_unreferenced(100).unwrap();
            }
        }
    });
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert!(PURGED.load(Ordering::SeqCst));
    let dump = bench.dump_of(&indexer);
    assert!(dump.contains("b.py code done"), "{dump}");
    assert!(dump.contains("a.py code done"), "{dump}");
    assert!(!dump.contains("pending"), "{dump}");
    assert_eq!(indexer.writer.counts().unwrap().vectors, 2);
}

#[test]
fn a_move_the_store_refuses_is_said_and_the_sync_goes_on_with_the_rest() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    bench.write("b.py", &python(2));
    {
        let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
        bench.sync(&mut indexer);
        assert_eq!(finished(indexer.run()), RunEnd::Done);
    }
    // The store refuses to change the path of a.py, as a damaged row or a locked file might.
    let side = rusqlite::Connection::open(bench.code_index().join("engine.sqlite")).unwrap();
    side.execute_batch(
        "CREATE TRIGGER refuse BEFORE UPDATE OF path ON files WHEN OLD.path LIKE '%/a.py'
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    drop(side);
    std::fs::rename(bench.code().join("a.py"), bench.code().join("a2.py")).unwrap();
    std::fs::rename(bench.code().join("b.py"), bench.code().join("b2.py")).unwrap();
    bench.write("c.py", &python(3));
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    let summary = bench.sync(&mut indexer);
    assert_eq!(summary.moved, 1, "the other rename still happened");
    assert_eq!(summary.problems.len(), 1, "{:?}", summary.problems);
    assert!(summary.problems[0].contains("a.py"));
    // The refused one comes through as gone and new; c.py was found too.
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    let dump = bench.dump_of(&indexer);
    assert!(dump.contains("b2.py code done"), "{dump}");
    assert!(dump.contains("c.py code done"), "{dump}");
}

fn busy_disk(_: &std::path::Path, _: u64) -> app::read::Read {
    app::read::Read::Transient("couldn't be read for now".into())
}

#[test]
fn a_read_that_failed_for_a_passing_reason_stays_pending_and_is_tried_at_the_next_sync() {
    let bench = Bench::new();
    bench.write("a.py", "def a():\n    return 1\n");
    let (mut indexer, _) =
        bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| s.reader = busy_disk);
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    assert!(
        bench.dump_of(&indexer).contains("a.py code pending"),
        "{}",
        bench.dump_of(&indexer)
    );
    // The disk is fine again: the next sync's run reads it.
    indexer.settings.reader = app::read::read_file;
    indexer.sync_done();
    indexer.run().unwrap();
    assert!(bench.dump_of(&indexer).contains("a.py code done"));
}
