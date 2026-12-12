//! Indexing in two stages: a file is found by its words as soon as they are committed, and its meaning (the vectors)
//! comes later. Every test that ends with the vectors made compares the index with what the one-stage engine (words and
//! vectors in one transaction, written here from the store's own calls) makes for the same files.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::indexer::{Indexer, RunEnd, Settings};
use app::read::Read;
use app::search::{Query, Searcher};
use common::*;
use engine::kinds::FileKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use store::{Batch, ContentKey, FileOutcome, NewContent, NewStretch, Outcome};

fn python(n: usize) -> String {
    format!(
        "def unique_name_{n}(a, b):\n    # computes something useful, number {n}\n    return a + b + {n}\n"
    )
}

/// Distinct files, one copy of one of them, and a note.
fn make(bench: &Bench) {
    for n in 0..25 {
        bench.write(&format!("d{}/f{n:02}.py", n % 3), &python(n));
    }
    bench.write("d1/copy_of_f01.py", &python(1));
    bench.write(
        "notes.md",
        "Some notes about the plan, with enough words to count as prose here.\n",
    );
}

type TestIndexer = Indexer<FakeSource, FakeHost>;

fn finished(end: app::error::Result<RunEnd>) -> RunEnd {
    must_finish(end)
}

fn tune(s: &mut Settings) {
    s.commit_stretches = 4;
}

/// What the one-stage engine leaves for the files that wait: every file read, cut, encoded, and committed with its
/// words and vectors in one transaction.
fn one_stage(indexer: &mut TestIndexer) {
    for info in indexer.writer.pending(10_000, None).unwrap() {
        let kind = if info.kind == "code" {
            FileKind::Code
        } else {
            FileKind::Doc
        };
        let Read::Bytes { data, hash, stamp } =
            app::read::read_file(Path::new(&info.path), 16 << 20)
        else {
            panic!("{} can't be read", info.path)
        };
        let key = ContentKey {
            hash,
            variant: app::stretch::variant(kind, &info.path),
        };
        let mut batch = Batch::default();
        if indexer.writer.known(&key).unwrap().is_none() {
            match app::stretch::prepare(
                kind,
                &info.path,
                &data,
                &indexer.settings.cut,
                &indexer.settings.home,
            ) {
                app::stretch::Prepared::Content { title, pieces, .. } => {
                    batch.contents.push(NewContent {
                        key: key.clone(),
                        title: Some(title),
                        stretches: pieces
                            .into_iter()
                            .map(|p| NewStretch {
                                first_line: p.first,
                                last_line: p.last,
                                vector: p.prompt.as_deref().map(vector_of),
                                owed: false,
                                text: p.text,
                            })
                            .collect(),
                    });
                }
                other => panic!("{other:?}"),
            }
        }
        batch.files.push(FileOutcome {
            path: info.path.clone(),
            outcome: Outcome::Content(key),
        });
        let read = [(info.path.clone(), stamp)].into_iter().collect();
        indexer.writer.commit_expecting(&batch, &read).unwrap();
    }
}

fn reference_dump() -> String {
    let reference = Bench::new();
    make(&reference);
    let (mut indexer, _) = reference.indexer(FakeSource::new(), FakeHost::new());
    reference.sync(&mut indexer);
    one_stage(&mut indexer);
    drop(indexer);
    reference.dump()
}

fn run_with_model(bench: &Bench) -> RunEnd {
    let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), tune);
    bench.sync(&mut indexer);
    let end = finished(indexer.run());
    drop(indexer);
    end
}

/// A run with no model: only the words stage can run.
fn words_only(bench: &Bench) -> (Option<FakeSource>, usize) {
    let mut source = FakeSource::new();
    source.available = false;
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    (None, log.opened.load(Ordering::SeqCst))
}

#[test]
fn the_reference_is_what_the_one_stage_engine_leaves() {
    let dump = reference_dump();
    assert!(dump.contains("unique_name_3"));
    assert!(!dump.contains("pending"));
}

#[test]
fn files_are_found_by_their_words_before_the_encoder_has_read_them() {
    let bench = Bench::new();
    make(&bench);
    let (_, opened) = words_only(&bench);
    assert_eq!(opened, 0, "no model was needed for the words");
    let dump = bench.dump();
    assert!(dump.contains("f07.py code done"), "{dump}");
    assert!(!dump.contains("pending"));
    let counts = store::Reader::open(&bench.code_index(), &app::identity::fingerprint())
        .unwrap()
        .snapshot()
        .unwrap()
        .counts()
        .unwrap();
    assert_eq!(counts.vectors, 0, "no vector yet");
    assert!(counts.owed > 0);
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let found = searcher.search(&Query::new("unique_name_7", true)).unwrap();
    assert_eq!(found.hits.len(), 1, "{found:?}");
    assert!(found.hits[0].path.ends_with("f07.py"));
}

#[test]
fn a_process_stopped_between_the_stages_goes_on_to_the_index_the_one_stage_engine_makes() {
    let bench = Bench::new();
    make(&bench);
    words_only(&bench);
    assert_eq!(run_with_model(&bench), RunEnd::Done);
    assert_eq!(bench.dump(), reference_dump());
}

#[test]
fn both_stages_in_one_run_make_the_same_index_and_every_file_is_done_before_the_encoder_starts() {
    let bench = Bench::new();
    make(&bench);
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, sink) = bench.indexer_with(source, FakeHost::new(), tune);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    let counts = app::service::counts_fields(&indexer.writer).unwrap();
    assert_eq!(counts["meaning_waiting"], 0);
    drop(indexer);
    assert_eq!(bench.dump(), reference_dump());
    let names: Vec<String> = sink
        .all()
        .iter()
        .map(|e| e["event"].as_str().unwrap_or("").to_owned())
        .collect();
    let last_file = names.iter().rposition(|n| n == "file").unwrap();
    let first_model = names.iter().position(|n| n == "model").unwrap();
    assert!(
        last_file < first_model,
        "breadth first: every file's words before the model loads: {names:?}"
    );
    assert_eq!(names.iter().filter(|n| *n == "file").count(), 27);
    assert!(log.batches.load(Ordering::SeqCst) > 1);
    let meaning = sink.named("meaning");
    assert_eq!(meaning.first().unwrap()["state"], "started");
    assert_eq!(meaning.last().unwrap()["state"], "done");
    assert_eq!(meaning.last().unwrap()["waiting"], 0);
}

#[test]
fn a_fresh_file_goes_through_both_stages_before_the_rest() {
    let bench = Bench::new();
    make(&bench);
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, sink) = bench.indexer_with(source, FakeHost::new(), tune);
    bench.sync(&mut indexer);
    let fresh = bench.code().join("d2/f20.py");
    indexer.mark_fresh([fresh.to_string_lossy().into_owned()]);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    let first = sink.named("file")[0]["path"].as_str().unwrap().to_owned();
    assert!(first.ends_with("f20.py"), "its words first: {first}");
    let texts = log.texts.lock().unwrap();
    assert!(
        texts[0].contains("unique_name_20"),
        "its vectors first: {}",
        texts[0]
    );
    drop(texts);
    drop(indexer);
    assert_eq!(bench.dump(), reference_dump());
}

#[test]
fn reading_and_cutting_takes_no_rest_for_the_graphics_chip() {
    let bench = Bench::new();
    make(&bench);
    let mut source = FakeSource::new();
    source.available = false;
    let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), |s| {
        s.limits.share = governor::GraphicsShare::Quiet;
        tune(s)
    });
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert!(
        indexer.host.waits.is_empty(),
        "{:?}",
        indexer.host.waits.len()
    );
}

#[test]
fn the_words_stage_still_waits_for_the_hours_heat_and_power_rules() {
    let bench = Bench::new();
    make(&bench);
    let mut host = FakeHost::new();
    host.hot = true;
    host.stop_after_waits = Some(2);
    let (mut indexer, sink) = bench.indexer_with(FakeSource::new(), host, tune);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Stopped);
    let held = sink.named("held");
    assert!(!held.is_empty());
    assert_eq!(held[0]["stage"], "words");
    assert!(bench.dump_of(&indexer).contains("pending"));
    assert!(!bench.dump_of(&indexer).contains("code done"));
}

#[test]
fn in_low_power_mode_a_fresh_file_is_read_and_the_backlog_waits() {
    let bench = Bench::new();
    make(&bench);
    let mut host = FakeHost::new();
    host.low_power = true;
    host.stop_after_waits = Some(1);
    let (mut indexer, _) = bench.indexer_with(FakeSource::new(), host, tune);
    bench.sync(&mut indexer);
    let fresh = bench.code().join("d2/f20.py");
    indexer.mark_fresh([fresh.to_string_lossy().into_owned()]);
    assert_eq!(finished(indexer.run()), RunEnd::Stopped);
    let dump = bench.dump_of(&indexer);
    assert!(dump.contains("f20.py code done"), "{dump}");
    assert!(dump.contains("f05.py code pending"), "{dump}");
}

#[test]
fn a_file_edited_between_the_stages_is_read_again_and_its_old_words_are_never_encoded() {
    let bench = Bench::new();
    make(&bench);
    words_only(&bench);
    let edited = bench.code().join("d0/f00.py");
    std::fs::write(&edited, python(500)).unwrap();
    std::fs::write(
        bench.code().join("notes.md"),
        "Another note with enough words in it to be prose.\n",
    )
    .unwrap();
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
    bench.sync(&mut indexer);
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    drop(indexer);
    let texts = log.texts.lock().unwrap().join("\n");
    assert!(
        !texts.contains("unique_name_0("),
        "the old text of the edited file was encoded"
    );
    assert!(texts.contains("unique_name_500"));
    // The index is that of the tree as it is now.
    let reference = Bench::new();
    make(&reference);
    std::fs::write(reference.code().join("d0/f00.py"), python(500)).unwrap();
    std::fs::write(
        reference.code().join("notes.md"),
        "Another note with enough words in it to be prose.\n",
    )
    .unwrap();
    let (mut r, _) = reference.indexer(FakeSource::new(), FakeHost::new());
    reference.sync(&mut r);
    one_stage(&mut r);
    drop(r);
    assert_eq!(bench.dump(), reference.dump());
}

#[test]
fn a_kill_during_the_words_stage_at_any_step_of_a_commit_ends_with_the_same_index() {
    let expected = reference_dump();
    for step in ["before-commit", "after-commit"] {
        let bench = Bench::new();
        make(&bench);
        let mut source = FakeSource::new();
        source.available = false;
        let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
        bench.sync(&mut indexer);
        indexer.writer.fail_at(step);
        assert!(indexer.run().is_err(), "{step}");
        drop(indexer);
        assert_eq!(run_with_model(&bench), RunEnd::Done);
        assert_eq!(bench.dump(), expected, "failed at {step}");
    }
}

static FAIL_STEP: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);
static FAILED_ONCE: AtomicBool = AtomicBool::new(false);

fn fail_the_first_payment(writer: &mut store::Writer) {
    if !FAILED_ONCE.swap(true, Ordering::SeqCst)
        && let Some(step) = *FAIL_STEP.lock().unwrap()
    {
        writer.fail_at(step);
    }
}

#[test]
fn a_kill_during_the_meaning_stage_at_any_step_of_a_commit_ends_with_the_same_index() {
    let expected = reference_dump();
    for step in [
        "after-vector-write",
        "after-vector-sync",
        "before-commit",
        "after-commit",
    ] {
        *FAIL_STEP.lock().unwrap() = Some(step);
        FAILED_ONCE.store(false, Ordering::SeqCst);
        let bench = Bench::new();
        make(&bench);
        let (mut indexer, _) = bench.indexer_with(FakeSource::new(), FakeHost::new(), |s| {
            tune(s);
            s.before_vectors = fail_the_first_payment;
        });
        bench.sync(&mut indexer);
        assert!(indexer.run().is_err(), "{step}");
        // The words were all committed before the first vector was.
        let dump = bench.dump_of(&indexer);
        assert!(!dump.contains("pending"), "{step}: {dump}");
        drop(indexer);
        assert_eq!(run_with_model(&bench), RunEnd::Done);
        assert_eq!(bench.dump(), expected, "failed at {step}");
    }
    *FAIL_STEP.lock().unwrap() = None;
}

#[test]
fn a_kill_at_any_batch_of_the_meaning_stage_leaves_whole_contents_and_ends_with_the_same_index() {
    let expected = reference_dump();
    let total = {
        let bench = Bench::new();
        make(&bench);
        let source = FakeSource::new();
        let log = source.log.clone();
        let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
        bench.sync(&mut indexer);
        finished(indexer.run());
        log.batches.load(Ordering::SeqCst)
    };
    assert!(total >= 3);
    for die in 0..total {
        let bench = Bench::new();
        make(&bench);
        let mut source = FakeSource::new();
        source.die_at_batch = Some(die);
        let (mut indexer, _) = bench.indexer_with(source, FakeHost::new(), tune);
        bench.sync(&mut indexer);
        assert!(indexer.run().is_err(), "die {die}");
        drop(indexer);
        // What is on disk now: every file found by its words, and each content with all its vectors or none.
        let dump = bench.dump();
        assert!(!dump.contains("pending"), "die {die}");
        assert_eq!(run_with_model(&bench), RunEnd::Done);
        assert_eq!(bench.dump(), expected, "killed at batch {die}");
    }
}

#[test]
fn an_index_made_the_old_way_is_opened_as_it_is_and_nothing_is_read_or_encoded_again() {
    let bench = Bench::new();
    make(&bench);
    let (mut old, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut old);
    one_stage(&mut old);
    // As the old engine left it: no table of what is owed.
    old.writer
        .connection()
        .execute_batch("DROP TABLE owed")
        .unwrap();
    drop(old);
    let before = bench.dump();
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, sink) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    assert!(!indexer.has_work().unwrap());
    assert_eq!(finished(indexer.run()), RunEnd::Done);
    assert_eq!(log.batches.load(Ordering::SeqCst), 0);
    assert!(sink.named("reindex").is_empty());
    drop(indexer);
    assert_eq!(bench.dump(), before);
}

#[test]
fn the_counts_say_how_many_contents_wait_for_their_vectors() {
    let bench = Bench::new();
    make(&bench);
    words_only(&bench);
    let (indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    let fields = app::service::counts_fields(&indexer.writer).unwrap();
    assert_eq!(
        fields["meaning_waiting"], 26,
        "25 distinct files and the note"
    );
    assert_eq!(fields["pending"], 0);
    assert_eq!(fields["searchable"], 27);
}

/// Files whose text the index changes on its way in (a notebook's cells, CRLF, non-breaking spaces, capitals, a NUL past
/// the 8,000 bytes that are looked at) and whose titles differ: the meaning stage must make the prompt the one-stage
/// engine made from the same file.
#[test]
fn the_prompt_the_meaning_stage_builds_is_the_one_the_cutter_built() {
    let bench = Bench::new();
    let notebook = r##"{"cells":[{"cell_type":"markdown","metadata":{},"source":["# A Notebook About Sorting\n","Some prose to explain what the next cell does, in plain words."]},{"cell_type":"code","metadata":{},"outputs":[],"execution_count":null,"source":["def sort_things(items):\n","    # Sorts the items\n","    return sorted(items)\n"]}],"metadata":{},"nbformat":4,"nbformat_minor":5}"##;
    bench.write("explore.ipynb", notebook);
    bench.write(
        "README.md",
        "# Plan\n\nThe plan has *several* steps, each explained in plain words.\n\n- first step\n- second step\n",
    );
    bench.write(
        "Mixed Case.txt",
        "Line One With CAPITALS And Words\r\nSecond\u{a0}line with a non-breaking space and MiXeD cAsE words\r\nThird line, ordinary.\r\n",
    );
    bench.write(
        "report.v2.final.md",
        "A report with a dotted file name, and enough words to be read as prose by the cutter.\n",
    );
    let mut nul = "Plain words go on and on in this text file. ".repeat(220);
    assert!(nul.len() > 8000);
    nul.push('\0');
    nul.push_str(
        " And then some more words after the NUL byte, which is past what is looked at.\n",
    );
    bench.write("after_nul.md", &nul);
    bench.write(
        "crlf.py",
        "def a():\r\n    # carriage returns\r\n    return 1\r\n",
    );
    words_only(&bench);

    let (w, _) = store::Writer::open(&bench.code_index(), app::identity::store_config("")).unwrap();
    let config = bench.config();
    let settings = Settings::new(
        governor::Limits::default(),
        config.limits.clone(),
        String::new(),
    );
    let mut compared = 0usize;
    for name in [
        "explore.ipynb",
        "README.md",
        "Mixed Case.txt",
        "report.v2.final.md",
        "after_nul.md",
        "crlf.py",
    ] {
        let path = bench.code().join(name).to_string_lossy().into_owned();
        let Some(info) = w.file(&path).unwrap() else {
            panic!("{name} is not in the index at {path}")
        };
        let kind = if info.kind == "code" {
            FileKind::Code
        } else {
            FileKind::Doc
        };
        let data = std::fs::read(&path).unwrap();
        let app::stretch::Prepared::Content { title, pieces, .. } =
            app::stretch::prepare(kind, &path, &data, &settings.cut, &settings.home)
        else {
            panic!("{name} is not cut into stretches")
        };
        let expected: Vec<String> = pieces.iter().filter_map(|p| p.prompt.clone()).collect();
        assert!(!expected.is_empty(), "{name} has no prompts to compare");
        let content = info
            .content
            .unwrap_or_else(|| panic!("{name} has no content"));
        let (owed, _) = w.owed_among(&[content], 100_000).unwrap();
        assert_eq!(owed.len(), 1, "{name}");
        assert_eq!(owed[0].title.as_deref(), Some(title.as_str()), "{name}");
        let built: Vec<String> = owed[0]
            .stretches
            .iter()
            .map(|s| engine::query::prompts::document(owed[0].title.as_deref(), &s.text))
            .collect();
        assert_eq!(built, expected, "{name}");
        compared += built.len();
    }
    assert!(compared >= 6);
}
