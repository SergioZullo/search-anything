//! What the audit did not try: a search while the index is compacted, an index made for another model, a read-only
//! index folder, a code folder that goes away and comes back, and a service killed again and again.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::search::{Query, Searcher};
use app::service::{Options, Service};
use common::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

fn serve(bench: &Bench) -> (i32, Arc<Recorder>, Arc<Log>) {
    let source = FakeSource::new();
    let log = source.log.clone();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        options(bench),
        source,
        FakeHost::new(),
        sink.clone() as Arc<dyn Sink>,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    (service.serve().unwrap(), sink, log)
}

#[test]
fn searches_made_while_the_index_is_compacted_all_succeed() {
    let bench = Bench::new();
    for n in 0..120 {
        bench.write(&format!("f{n:03}.py"), &python(n));
    }
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    // Most of the files go: their stretches become dead rows in the vector file. No `tidy` here, so they stay dead.
    for n in 0..100 {
        std::fs::remove_file(bench.code().join(format!("f{n:03}.py"))).unwrap();
    }
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    let held = std::sync::Mutex::new(Searcher::open(&bench.code_index()).unwrap());
    let done = AtomicBool::new(false);
    let failures = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                if held
                    .lock()
                    .unwrap()
                    .search(&Query::new("function", true))
                    .is_err()
                {
                    failures.fetch_add(1, Ordering::SeqCst);
                }
                match Searcher::open(&bench.code_index()) {
                    Ok(mut fresh) => {
                        if fresh.search(&Query::new("computes", true)).is_err() {
                            failures.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Err(_) => {
                        failures.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        });
        let writer = &mut indexer.writer;
        while writer.purge_unreferenced(10).unwrap().contents == 10 {}
        let compacted = writer.compact().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        done.store(true, Ordering::SeqCst);
        assert!(compacted.generation >= 2, "{compacted:?}");
    });
    assert_eq!(failures.load(Ordering::SeqCst), 0);
}

#[test]
fn an_index_made_for_another_model_is_unreadable_to_search_and_made_again_by_the_service() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let other = store::Config {
        fingerprint: "another-model text 768 | other cutters".into(),
        home: None,
    };
    let (writer, _) = store::Writer::open(&bench.code_index(), other).unwrap();
    drop(writer);
    // A reader says so, and says what it is.
    let opened = Searcher::open(&bench.code_index());
    assert!(opened.is_err());
    // The service sets the old one aside and indexes again for its own model.
    let (code, sink, _) = serve(&bench);
    assert_eq!(code, app::exit::DONE);
    assert_eq!(sink.named("reindex").len(), 1, "{:?}", sink.all());
    assert!(bench.dump().contains("a.py code done"));
}

#[test]
fn a_set_aside_copy_deleted_to_keep_to_the_limit_is_said() {
    let bench = Bench::new();
    bench.write("a.py", &python(1));
    let other = store::Config {
        fingerprint: "another-model text 768 | other cutters".into(),
        home: None,
    };
    let (writer, _) = store::Writer::open(&bench.code_index(), other).unwrap();
    drop(writer);
    for n in [5, 6] {
        let old = bench
            .code_index()
            .join(format!("set-aside-{n}-other-model"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("engine.sqlite"), b"old").unwrap();
    }
    let (code, sink, _) = serve(&bench);
    assert_eq!(code, app::exit::DONE);
    let said = sink.named("set_aside_removed");
    assert_eq!(said.len(), 1, "{:?}", sink.all());
    assert!(
        said[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("set-aside-5-other-model"),
        "{said:?}"
    );
    assert!(!bench.code_index().join("set-aside-5-other-model").exists());
}

#[test]
fn a_read_only_index_folder_is_an_error_event_and_exit_1_not_a_panic() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index");
    std::fs::create_dir_all(&index).unwrap();
    std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o555)).unwrap();
    let code = dir.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    std::fs::write(code.join("a.py"), python(1)).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .args(["index-service", "--linger", "0"])
        .arg("--index")
        .arg(&index)
        .arg("--code-root")
        .arg(&code)
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o755)).unwrap();
    if std::fs::create_dir_all(index.join("probe")).is_ok() && is_root() {
        return; // root writes anywhere: the case can't be made
    }
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("\"event\":\"error\""), "{text}");
}

fn is_root() -> bool {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn a_code_folder_that_goes_away_and_comes_back_loses_nothing_and_is_not_read_again() {
    let bench = Bench::new();
    for n in 0..5 {
        bench.write(&format!("f{n}.py"), &python(n));
    }
    serve(&bench);
    let before = bench.dump();
    assert!(before.contains("f0.py code done"));

    // Gone (renamed): the first look finds no folder. Nothing may leave the index because of that.
    let away = bench.root.path().join("code-away");
    std::fs::rename(bench.code(), &away).unwrap();
    let (_, sink, _) = serve(&bench);
    assert_eq!(
        bench.dump(),
        before,
        "something left the index while the folder was away"
    );
    assert!(
        !sink.named("missing").is_empty() || !sink.named("held_folders").is_empty(),
        "{:?}",
        sink.all()
    );

    // Back: the second look sees the same files, so nothing is read or encoded again.
    std::fs::rename(&away, bench.code()).unwrap();
    let (_, _, log) = serve(&bench);
    assert_eq!(bench.dump(), before);
    assert_eq!(log.batches.load(Ordering::SeqCst), 0);
}
