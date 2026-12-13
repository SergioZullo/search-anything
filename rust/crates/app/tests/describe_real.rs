//! The describe-documents level with the real language model, on a few documents. Needs the model file and a graphics chip,
//! so it is ignored unless asked for:
//! `PURPOSE_MODEL=<Qwen3.5-2B-Q4_K_M.gguf> [DESCRIBE_TESTBED=<folder of documents>] cargo test -p search-anything-engine
//! --test describe_real -- --ignored --nocapture`
//! The encoder is the fake one. Nothing is downloaded. It prints what the model wrote for each document and how long each
//! call took (the first with the model's loading in it); run it under `/usr/bin/time -l` for the peak memory.
//!
//! With `DESCRIBE_TESTBED` naming the testbed's `synthetic` folder it describes six of its documents (English, Arabic and
//! Bengali, plain text and Markdown, which this engine reads without a worker) and, of each non-English one, a longer copy
//! (the text eight times over) to see the cut and the time with a full prompt. Without it, three small English documents.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::describe::LlamaDescribeSource;
use app::emit::{Recorder, Sink};
use app::host::RealHost;
use app::indexer::Shared;
use app::service::{Options, Service};
use common::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn documents(folder: &Path) {
    let Some(from) = std::env::var("DESCRIBE_TESTBED").ok().map(PathBuf::from) else {
        let one = "The harbour committee met on Tuesday to talk about the new ferry timetable. Members asked for an earlier boat on market days and a later one on Fridays, and the clerk was asked to price both. The treasurer reported that the pier repairs were under budget by a small amount.";
        let two = "To make the soup, soften two onions in butter, add a litre of stock and four chopped carrots, and simmer for half an hour. Blend until smooth, season with salt and pepper, and serve with bread. It keeps for three days in the fridge and freezes well.";
        let three = "Release notes for version 4.2. The importer now reads dates in the local format, the export dialog remembers its last folder, and a crash when closing a window during a save is fixed. Known problem: very large files can take a minute to open.";
        for (name, text) in [
            ("committee.txt", one),
            ("soup.md", two),
            ("release.txt", three),
        ] {
            std::fs::write(folder.join(name), text).unwrap();
        }
        return;
    };
    // The Arabic and Bengali files are named by their letters, found by listing the folder, so that the names are
    // not spelled in a source file twice.
    let find = |dir: &str, ext: &str, nth: usize| -> PathBuf {
        let mut names: Vec<PathBuf> = std::fs::read_dir(from.join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == ext))
            .collect();
        names.sort();
        names[nth].clone()
    };
    for (path, name, times) in [
        (
            from.join("long/Team notes 2026.md"),
            "Team notes 2026.md",
            1,
        ),
        (find("lang/ar", "txt", 0), "ar-recipe.txt", 1),
        (find("lang/ar", "txt", 0), "ar-recipe-long.txt", 8),
        (find("lang/bn", "md", 0), "bn-recipe.md", 1),
        (find("lang/bn", "md", 0), "bn-recipe-long.md", 8),
        (find("lang/bn", "txt", 0), "bn-results.txt", 1),
    ] {
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        // The notes file is 150 KB: the first 20 KB is what the pass reads of it anyway.
        let text: String = text.chars().take(20_000).collect();
        std::fs::write(folder.join(name), text.repeat(times)).unwrap();
    }
}

#[test]
#[ignore = "needs the model file (PURPOSE_MODEL) and a graphics chip"]
fn the_real_model_describes_documents_and_they_are_stored_with_vectors() {
    let model = std::env::var("PURPOSE_MODEL").expect("PURPOSE_MODEL names the model file");
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    documents(&docs);
    let mut config = crawl::Config::default();
    config.main.push(docs.clone());
    config.describe_documents = true;
    let options = Options {
        index: root.path().join("index"),
        config,
        limits: governor::Limits {
            memory_mb: 2000,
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
    };
    let index = options.index.clone();
    let sink = Arc::new(Recorder::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        options,
        FakeSource::new(),
        RealHost::new(),
        sink_dyn,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.set_describe_source(Box::new(LlamaDescribeSource::new(
        Some(model.into()),
        false,
    )));
    service.serve().unwrap();
    for event in sink.named("describe") {
        eprintln!("DESCRIBE_EVENT {event}");
    }
    for event in sink.named("describe_unavailable") {
        eprintln!("UNAVAILABLE {event}");
    }
    let view = app::index_view::IndexView::open(&app::identity::Side::Main.dir(&index)).unwrap();
    let mut written = 0;
    for s in view.stretch_dump().unwrap() {
        if s.first == 0 {
            let what = match s.last {
                0 => "DESCRIPTION",
                1 => "MARK-NOTHING",
                _ => "MARK-GAVE-UP",
            };
            eprintln!(
                "{what}\t{}\t{}\tvector={}",
                s.title,
                s.text,
                s.row.is_some()
            );
            if s.last == 0 {
                written += 1;
                assert!(s.row.is_some(), "its vector was paid");
                assert!(s.text.chars().count() <= store::MAX_DESCRIPTION_CHARS);
            }
        }
    }
    assert!(written >= 3, "the model described at least three documents");
}
