//! The "describe documents" level in the store: a description is one more stretch of its content, found by its words at
//! once and paid its vector by the same debt as any stretch; a mark says a content was looked at and has none. No schema
//! step: the tables are the ones every index has.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use common::*;
use store::{
    Batch, DescriptionOutcome, FileSeen, NewContent, NewDescription, NewStretch, NewVectors,
    Reader, Writer,
};
use tempfile::tempdir;

fn doc_seen(path: &str, kind: &str) -> FileSeen {
    FileSeen {
        kind: kind.to_owned(),
        ..seen(path, 1)
    }
}

/// A content of `n` document pieces (numbered from 1), every one with its vector, as a text document is stored.
fn document(n: u64, pieces: usize) -> NewContent {
    NewContent {
        key: key(n),
        title: Some(format!("Document {n}")),
        stretches: (0..pieces)
            .map(|i| {
                let text = format!("piece{i} of document{n}: the harbour lights were lit at dusk");
                NewStretch {
                    first_line: i as u32 + 1,
                    last_line: i as u32 + 1,
                    vector: Some(vector_for(&text)),
                    owed: false,
                    text,
                }
            })
            .collect(),
    }
}

fn add_document(w: &mut Writer, path: &str, kind: &str, n: u64, pieces: usize) -> i64 {
    w.see_files(&[doc_seen(path, kind)]).unwrap();
    w.commit(&Batch {
        contents: vec![document(n, pieces)],
        files: vec![outcome(path, n)],
    })
    .unwrap();
    w.known(&key(n)).unwrap().unwrap()
}

fn text(content: i64, words: &str) -> NewDescription {
    NewDescription {
        content,
        outcome: DescriptionOutcome::Text(words.to_owned()),
    }
}

fn pay(w: &mut Writer, content: i64) {
    let owed = w.owed_among(&[content], 1024).unwrap().0;
    let item = NewVectors {
        content,
        vectors: owed[0]
            .stretches
            .iter()
            .map(|s| (s.id, vector_for(&s.text)))
            .collect(),
    };
    w.commit_vectors(&[item]).unwrap();
}

#[test]
fn a_content_without_a_description_is_listed_with_the_start_of_its_text() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 8);
    let listed = w.to_describe(0, 10, 1000, false).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].content, id);
    assert_eq!(listed[0].title.as_deref(), Some("Document 1"));
    assert_eq!(
        listed[0].head.len(),
        store::HEAD_STRETCHES,
        "the start only: at most {} stretches",
        store::HEAD_STRETCHES
    );
    assert!(listed[0].head[0].starts_with("piece0 of document1"));
}

#[test]
fn code_contents_and_contents_nobody_points_at_are_not_listed() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_document(&mut w, "/Users/test/d/code.rs", "code", 1, 2);
    let gone = add_document(&mut w, "/Users/test/d/gone.txt", "doc", 2, 2);
    w.mark_gone(&["/Users/test/d/gone.txt".to_owned()]).unwrap();
    assert!(w.to_describe(0, 10, 1000, false).unwrap().is_empty());
    assert_eq!(gone, w.known(&key(2)).unwrap().unwrap());
}

#[test]
fn a_description_is_found_by_its_words_at_once_and_owes_its_vector() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    let report = w
        .add_descriptions(&[text(id, "A log of lighthouse keepers at the quay.")])
        .unwrap();
    assert_eq!((report.written, report.marked, report.skipped), (1, 0, 0));
    assert!(w.owes(id).unwrap(), "its vector is owed");
    let counts = w.counts().unwrap();
    assert_eq!((counts.stretches, counts.owed), (3, 1));
    drop(w);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    let hits = snap.keyword_search("lighthouse", 5).unwrap();
    assert_eq!(hits.len(), 1, "found by a word only the description has");
    let store::Target::Stretch { id: stretch, .. } = hits[0].target else {
        panic!("a stretch")
    };
    let found = snap.stretch(stretch).unwrap().unwrap();
    assert_eq!((found.first_line, found.last_line), (0, 0));
    assert_eq!(found.ordinal, 2, "after the document's own stretches");
    assert!(found.text.contains("lighthouse keepers"));
}

#[test]
fn the_vector_of_a_description_is_paid_like_any_stretchs_and_the_index_stays_whole() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    w.add_descriptions(&[text(id, "A log of lighthouse keepers.")])
        .unwrap();
    pay(&mut w, id);
    assert!(!w.owes(id).unwrap());
    let counts = w.counts().unwrap();
    assert_eq!((counts.stretches, counts.vectors, counts.owed), (3, 3, 0));
    drop(w);
    assert_eq!(verify(dir.path()), 3);
}

#[test]
fn a_content_is_described_once_whatever_the_outcome() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    w.add_descriptions(&[text(id, "First words about boats.")])
        .unwrap();
    let again = w
        .add_descriptions(&[text(id, "Other words about trains.")])
        .unwrap();
    assert_eq!((again.written, again.skipped), (0, 1));
    let marked = w
        .add_descriptions(&[NewDescription {
            content: id,
            outcome: DescriptionOutcome::GaveUp,
        }])
        .unwrap();
    assert_eq!((marked.marked, marked.skipped), (0, 1));
    assert_eq!(w.counts().unwrap().stretches, 2);
}

#[test]
fn a_mark_is_stored_so_the_content_is_not_listed_again_but_it_is_never_found() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let a = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    let b = add_document(&mut w, "/Users/test/d/b.txt", "doc", 2, 1);
    let report = w
        .add_descriptions(&[
            NewDescription {
                content: a,
                outcome: DescriptionOutcome::Nothing,
            },
            NewDescription {
                content: b,
                outcome: DescriptionOutcome::GaveUp,
            },
        ])
        .unwrap();
    assert_eq!((report.written, report.marked), (0, 2));
    assert!(w.to_describe(0, 10, 1000, false).unwrap().is_empty());
    assert!(!w.has_owed().unwrap(), "a mark owes nothing");
    let counts = w.description_counts().unwrap();
    assert_eq!(
        (
            counts.written,
            counts.nothing,
            counts.gave_up,
            counts.waiting
        ),
        (0, 1, 1, 0)
    );
    drop(w);
    // One keyword row per stretch and per file still holds, and no word finds a mark.
    verify(dir.path());
}

#[test]
fn a_description_goes_with_its_content_when_the_file_is_gone() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    w.add_descriptions(&[text(id, "A log of lighthouse keepers.")])
        .unwrap();
    pay(&mut w, id);
    w.mark_gone(&["/Users/test/d/a.txt".to_owned()]).unwrap();
    while w.purge_unreferenced(100).unwrap().contents > 0 {}
    let counts = w.counts().unwrap();
    assert_eq!((counts.contents, counts.stretches, counts.owed), (0, 0, 0));
    assert_eq!(w.description_counts().unwrap().written, 0);
    drop(w);
    verify(dir.path());
}

#[test]
fn dropping_the_descriptions_leaves_the_documents_and_lists_them_for_describing_again() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let a = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    let b = add_document(&mut w, "/Users/test/d/b.txt", "doc", 2, 2);
    w.add_descriptions(&[
        text(a, "A log of lighthouse keepers."),
        NewDescription {
            content: b,
            outcome: DescriptionOutcome::Nothing,
        },
    ])
    .unwrap();
    pay(&mut w, a);
    assert!(w.to_describe(0, 10, 1000, false).unwrap().is_empty());
    let mut dropped = 0;
    loop {
        let n = w.drop_descriptions(1).unwrap();
        dropped += n;
        if n == 0 {
            break;
        }
    }
    assert_eq!(dropped, 2);
    let counts = w.counts().unwrap();
    assert_eq!((counts.stretches, counts.dead_rows), (4, 1));
    assert_eq!(w.to_describe(0, 10, 1000, false).unwrap().len(), 2);
    assert!(!w.has_owed().unwrap());
    drop(w);
    assert_eq!(verify(dir.path()), 4);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    assert!(snap.keyword_search("lighthouse", 5).unwrap().is_empty());
}

#[test]
fn a_description_that_is_not_words_becomes_a_give_up_mark_and_the_rest_of_the_batch_is_written() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let a = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    let b = add_document(&mut w, "/Users/test/d/b.txt", "doc", 2, 1);
    let c = add_document(&mut w, "/Users/test/d/c.txt", "doc", 3, 1);
    let d = add_document(&mut w, "/Users/test/d/d.txt", "doc", 4, 1);
    let report = w
        .add_descriptions(&[
            text(a, "nul \u{0} in it"),
            text(b, "Good words about harbours."),
            text(c, &"x ".repeat(600)),
            text(d, "   "),
        ])
        .unwrap();
    assert_eq!(
        (report.written, report.marked, report.refused),
        (1, 3, 3),
        "one is written, three are given up on their own"
    );
    let counts = w.description_counts().unwrap();
    assert_eq!((counts.written, counts.gave_up), (1, 3));
    drop(w);
    verify(dir.path());
}

#[test]
fn a_first_give_up_is_tried_again_once_and_a_second_is_final() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    let give_up = |id| NewDescription {
        content: id,
        outcome: DescriptionOutcome::GaveUp,
    };
    w.add_descriptions(&[give_up(id)]).unwrap();
    assert!(
        w.to_describe(0, 10, 1000, false).unwrap().is_empty(),
        "not in the run that gave up"
    );
    assert_eq!(
        w.to_describe(0, 10, 1000, true).unwrap().len(),
        1,
        "at the next start"
    );
    let second = w.add_descriptions(&[give_up(id)]).unwrap();
    assert_eq!((second.marked, second.skipped), (1, 0));
    assert!(
        w.to_describe(0, 10, 1000, true).unwrap().is_empty(),
        "the second give-up is final"
    );
    assert_eq!(w.description_counts().unwrap().gave_up, 1);
    assert_eq!(w.counts().unwrap().stretches, 2, "still one mark, not two");
    drop(w);
    verify(dir.path());
}

#[test]
fn a_retry_that_works_replaces_the_mark_and_owes_a_vector() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    w.add_descriptions(&[NewDescription {
        content: id,
        outcome: DescriptionOutcome::GaveUp,
    }])
    .unwrap();
    let report = w
        .add_descriptions(&[text(id, "Words about lighthouse keepers.")])
        .unwrap();
    assert_eq!((report.written, report.marked), (1, 0));
    assert!(w.has_owed().unwrap());
    let counts = w.description_counts().unwrap();
    assert_eq!((counts.written, counts.gave_up), (1, 0));
    pay(&mut w, id);
    drop(w);
    verify(dir.path());
}

#[test]
fn a_nothing_mark_is_never_retried() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 1);
    w.add_descriptions(&[NewDescription {
        content: id,
        outcome: DescriptionOutcome::Nothing,
    }])
    .unwrap();
    assert!(w.to_describe(0, 10, 1000, true).unwrap().is_empty());
}

#[test]
fn a_refused_description_goes_and_the_document_keeps_its_stretches_and_vectors() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    w.add_descriptions(&[text(id, "Words about lighthouse keepers.")])
        .unwrap();
    let owed = w.owed_among(&[id], 100).unwrap().0;
    assert!(owed[0].stretches.iter().all(|s| s.description));
    assert!(w.refuse_description(id).unwrap());
    assert!(!w.has_owed().unwrap(), "no debt is left");
    assert!(!w.refuse_description(id).unwrap(), "nothing left to refuse");
    let counts = w.description_counts().unwrap();
    assert_eq!((counts.written, counts.gave_up), (0, 1));
    assert_eq!(w.counts().unwrap().contents, 1, "the content stays");
    assert_eq!(w.counts().unwrap().stretches, 3, "two pieces and the mark");
    drop(w);
    assert_eq!(verify(dir.path()), 3);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    assert!(snap.keyword_search("lighthouse", 5).unwrap().is_empty());
    assert!(!snap.keyword_search("harbour", 5).unwrap().is_empty());
}

#[test]
fn the_schema_is_the_one_every_index_has() {
    assert_eq!(store::SCHEMA_VERSION, 2, "descriptions need no schema step");
}

#[test]
fn counting_and_dropping_descriptions_use_the_index_not_a_scan_of_every_stretch() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    w.add_descriptions(&[text(id, "Words about lighthouse keepers.")])
        .unwrap();
    drop(w);
    let conn = rusqlite::Connection::open(dir.path().join("engine.sqlite")).unwrap();
    for sql in [
        "SELECT COUNT(*) FROM stretches WHERE first_line = 0 AND last_line = 1",
        "SELECT id, content, ordinal, vec_row FROM stretches WHERE first_line = 0 LIMIT 5",
    ] {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(
            plan.iter().any(|p| p.contains("stretches_description")),
            "{sql}: {plan:?}"
        );
    }
}

#[test]
fn an_index_made_before_the_description_index_gets_it_when_a_writer_opens_it() {
    let dir = tempdir().unwrap();
    drop(open_writer(dir.path()));
    let conn = rusqlite::Connection::open(dir.path().join("engine.sqlite")).unwrap();
    conn.execute("DROP INDEX stretches_description", [])
        .unwrap();
    drop(conn);
    drop(open_writer(dir.path()));
    let conn = rusqlite::Connection::open(dir.path().join("engine.sqlite")).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'stretches_description'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(store::SCHEMA_VERSION, 2, "an index, not a version step");
}

#[test]
fn the_first_line_of_a_content_is_the_first_real_stretch_not_the_description() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    // A PDF whose first two pages are pictures: its text starts on page 3.
    w.see_files(&[doc_seen("/Users/test/d/a.pdf", "pdf")])
        .unwrap();
    let page = "page three of a report about harbour lights".to_owned();
    w.commit(&Batch {
        contents: vec![NewContent {
            key: key(1),
            title: Some("Report".into()),
            stretches: vec![NewStretch {
                first_line: 3,
                last_line: 3,
                vector: Some(vector_for(&page)),
                owed: false,
                text: page,
            }],
        }],
        files: vec![outcome("/Users/test/d/a.pdf", 1)],
    })
    .unwrap();
    let id = w.known(&key(1)).unwrap().unwrap();
    w.add_descriptions(&[text(id, "A report about harbour lights.")])
        .unwrap();
    drop(w);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    assert_eq!(snap.first_line_of_content(id).unwrap(), Some(3));
    assert_eq!(snap.first_line_of_content(id + 99).unwrap(), None);
}

#[test]
fn a_description_is_left_out_of_the_scale_even_when_its_row_is_damaged() {
    use std::os::unix::fs::FileExt;
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let id = add_document(&mut w, "/Users/test/d/a.txt", "doc", 1, 2);
    w.add_descriptions(&[text(id, "A log of lighthouse keepers.")])
        .unwrap();
    pay(&mut w, id);
    drop(w);
    let mut q = [0f32; store::DIM];
    q.copy_from_slice(&vector_for("lighthouse"));
    let (pages, row) = {
        let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
        let snap = reader.snapshot().unwrap();
        let hits = snap.keyword_search("lighthouse", 5).unwrap();
        let store::Target::Stretch { id: stretch, .. } = hits[0].target else {
            panic!("a stretch")
        };
        let row = snap.stretch(stretch).unwrap().unwrap().vec_row.unwrap();
        assert!(snap.vectors().is_apart(row as usize));
        let found = snap.vectors().nearest(&q, 10, 1, None).unwrap();
        // Three rows, two of them pages: the scale is over the pages.
        assert_eq!(found.hits.len(), 3);
        assert_eq!(found.stats.count, 2);
        (found.stats, row)
    };
    // The description's row is now float16 infinity in its first component, as a damaged file could have it.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.path().join("vectors.f16"))
        .unwrap();
    file.write_all_at(
        &[0x00, 0x7C],
        store::HEADER_BYTES as u64 + row * store::ROW_BYTES as u64,
    )
    .unwrap();
    drop(file);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    let found = snap.vectors().nearest(&q, 10, 1, None).unwrap();
    assert_eq!(found.stats, pages, "the pages' scale does not move");
    assert!(found.stats.sum.is_finite() && found.stats.sum_sq.is_finite());
    assert_eq!(found.hits.last().unwrap().row as u64, row, "ranks last");
}
