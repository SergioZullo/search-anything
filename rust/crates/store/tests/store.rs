#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use half::f16;
use std::path::Path;
use store::{
    Batch, DIM, Error, FileOutcome, Outcome, Reader, SetAsideReason, State, Target, Writer,
};
use tempfile::tempdir;

fn row_vector(snap: &store::Snapshot<'_>, row: usize) -> Vec<f16> {
    snap.vectors().row(row).expect("row").to_vec()
}

#[test]
fn round_trip_gives_back_text_lines_vector_and_words() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a/one.rs", 1)], &[(1, 3)]);
    drop(w);

    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let hits = snap.keyword_search("\"handler_1_0\"", 10).unwrap();
    let Target::Stretch { id, content } = hits[0].target else {
        panic!("a stretch was expected, got {:?}", hits[0]);
    };
    let s = snap.stretch(id).unwrap().unwrap();
    assert_eq!(s.text, text_of(1, 0));
    assert_eq!((s.first_line, s.last_line, s.ordinal), (1, 10, 0));
    let expected: Vec<f16> = vector_for(&s.text)
        .iter()
        .map(|&x| f16::from_f32(x))
        .collect();
    assert_eq!(row_vector(&snap, s.vec_row.unwrap() as usize), expected);
    let files = snap.files_of_content(content).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "/Users/test/src/a/one.rs");
    assert_eq!(files[0].state, State::Done);
    // The last stretch of a content of more than one has no vector, and no row.
    assert_eq!(snap.counts().unwrap().vectors, 2);
    drop(snap);
    verify(dir.path());
}

#[test]
fn same_content_under_two_names_is_stored_once_and_found_under_both() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/alpha/copy.rs", 5)], &[(5, 4)]);
    let rows_before = w.rows();
    // The second copy: known, so only a row.
    let second = seen("/Users/test/src/beta/zebra_copy.rs", 1);
    w.see_files(&[second]).unwrap();
    assert!(w.known(&key(5)).unwrap().is_some());
    let report = w
        .commit(&Batch {
            contents: vec![],
            files: vec![outcome("/Users/test/src/beta/zebra_copy.rs", 5)],
        })
        .unwrap();
    assert_eq!(report.vectors_added, 0);
    assert_eq!(w.rows(), rows_before, "a copy adds no vector rows");
    drop(w);

    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let c = snap.counts().unwrap();
    assert_eq!((c.contents, c.stretches), (1, 4));
    // The words are shared: one hit, every path of the content.
    let hits = snap.keyword_search("\"handler_5_1\"", 10).unwrap();
    assert_eq!(hits.len(), 1);
    let Target::Stretch { content, .. } = hits[0].target else {
        panic!()
    };
    let paths: Vec<_> = snap
        .files_of_content(content)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(
        paths,
        vec![
            "/Users/test/src/alpha/copy.rs",
            "/Users/test/src/beta/zebra_copy.rs"
        ]
    );
    // The names are not: each copy matches its own name and the other's doesn't.
    let by_name = snap.keyword_search("\"zebra_copy\" OR zebra", 10).unwrap();
    assert_eq!(by_name.len(), 1);
    let Target::Name { file } = by_name[0].target else {
        panic!()
    };
    assert_eq!(
        snap.file(file).unwrap().unwrap().path,
        "/Users/test/src/beta/zebra_copy.rs"
    );
    // Folders count as words: "alpha" finds the first copy by its folder.
    let by_folder = snap.keyword_search("alpha", 10).unwrap();
    let Target::Name { file } = by_folder[0].target else {
        panic!()
    };
    assert_eq!(
        snap.file(file).unwrap().unwrap().path,
        "/Users/test/src/alpha/copy.rs"
    );
    drop(snap);
    verify(dir.path());
}

#[test]
fn deleting_one_copy_leaves_the_other_findable_and_deleting_both_frees_the_content() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(
        &mut w,
        &[("/Users/test/src/a.rs", 9), ("/Users/test/src/b.rs", 9)],
        &[(9, 3)],
    );
    assert_eq!(
        w.mark_gone(&["/Users/test/src/a.rs".to_owned()]).unwrap(),
        1
    );
    assert_eq!(
        w.purge_unreferenced(10).unwrap().contents,
        0,
        "b still has it"
    );
    drop(w);
    {
        let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
        let snap = r.snapshot().unwrap();
        let hits = snap.keyword_search("\"handler_9_0\"", 10).unwrap();
        let Target::Stretch { content, .. } = hits[0].target else {
            panic!()
        };
        let files = snap.files_of_content(content).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "/Users/test/src/b.rs");
        // The removed copy's name is gone with it; the other copy's name is still there.
        assert!(snap.keyword_search("\"a\"", 10).unwrap().is_empty());
        assert_eq!(snap.keyword_search("\"b\"", 10).unwrap().len(), 1);
    }
    verify(dir.path());

    let mut w = open_writer(dir.path());
    w.mark_gone(&["/Users/test/src/b.rs".to_owned()]).unwrap();
    assert_eq!(w.unreferenced_count().unwrap(), 1);
    let purged = w.purge_unreferenced(10).unwrap();
    assert_eq!(
        (purged.contents, purged.stretches, purged.rows_freed),
        (1, 3, 2)
    );
    assert_eq!(w.counts().unwrap().dead_rows, 2);
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    assert!(
        snap.keyword_search("\"handler_9_0\"", 10)
            .unwrap()
            .is_empty()
    );
    drop(snap);
    verify(dir.path());
}

#[test]
fn a_changed_file_is_pending_again_and_a_moved_file_is_found_by_its_new_name() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/old.rs", 3)], &[(3, 2)]);
    let again = w.see_files(&[seen("/Users/test/src/old.rs", 1)]).unwrap();
    assert_eq!(again, vec![store::Seen::Unchanged]);
    let changed = w.see_files(&[seen("/Users/test/src/old.rs", 2)]).unwrap();
    assert_eq!(changed, vec![store::Seen::Changed]);
    let f = w.file("/Users/test/src/old.rs").unwrap().unwrap();
    assert_eq!((f.state, f.content), (State::Pending, None));
    assert_eq!(w.unreferenced_count().unwrap(), 1);
    assert!(
        w.move_file(
            "/Users/test/src/old.rs",
            "/Users/test/src/sub/newname.rs",
            "/Users/test/src"
        )
        .unwrap()
    );
    assert!(
        !w.move_file("/Users/test/src/nothing.rs", "/x", "/")
            .unwrap()
    );
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    assert_eq!(snap.keyword_search("newname", 10).unwrap().len(), 1);
    assert!(snap.keyword_search("old", 10).unwrap().is_empty());
}

#[test]
fn pending_comes_in_the_order_the_swift_engine_reads_them() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let mk = |path: &str, kind: &str, mtime: i64| {
        let mut f = seen(path, mtime);
        f.kind = kind.to_owned();
        f
    };
    w.see_files(&[
        mk("/Users/test/src/code1", "code", 50),
        mk("/Users/test/src/doc_old", "doc", 10),
        mk("/Users/test/src/doc_new", "doc", 20),
        mk("/Users/test/src/shot", "screenshot", 1),
        mk("/Users/test/src/pdf", "pdf", 99),
        mk("/Users/test/src/video", "video", 5),
        mk("/Users/test/src/doc_same_a", "doc", 15),
        mk("/Users/test/src/doc_same_b", "doc", 15),
    ])
    .unwrap();
    let order: Vec<String> = w
        .pending(100, None)
        .unwrap()
        .into_iter()
        .map(|f| f.path.rsplit('/').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        order,
        [
            "shot",
            "pdf",
            "doc_new",
            "doc_same_a",
            "doc_same_b",
            "doc_old",
            "video",
            "code1"
        ]
    );
    assert_eq!(w.pending(3, None).unwrap().len(), 3);
    assert_eq!(w.pending_count(None).unwrap(), 8);
    assert_eq!(
        w.pending_count(Some(&["/elsewhere".to_owned()])).unwrap(),
        0
    );
    assert_eq!(w.pending_count(Some(&[])).unwrap(), 0);
    assert_eq!(
        w.pending_count(Some(&["/Users/test/src".to_owned()]))
            .unwrap(),
        8
    );
    // A finished file leaves the list.
    w.commit(&Batch {
        contents: vec![],
        files: vec![FileOutcome {
            path: "/Users/test/src/shot".into(),
            outcome: Outcome::Mark {
                state: State::Skipped,
                detail: Some("too small".into()),
            },
        }],
    })
    .unwrap();
    assert_eq!(w.pending(1, None).unwrap()[0].path, "/Users/test/src/pdf");
}

#[test]
fn prune_takes_out_files_of_folders_that_are_no_longer_kept() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let mut other = seen("/elsewhere/x.rs", 1);
    other.root = "/elsewhere".into();
    w.see_files(&[seen("/Users/test/src/a.rs", 1), other])
        .unwrap();
    assert!(matches!(w.prune_outside(&[], 10), Err(Error::Invalid(_))));
    assert_eq!(
        w.prune_outside(&["/Users/test/src".to_owned()], 10)
            .unwrap(),
        1
    );
    assert_eq!(
        w.prune_outside(&["/Users/test/src".to_owned()], 10)
            .unwrap(),
        0
    );
    assert!(w.file("/elsewhere/x.rs").unwrap().is_none());
    assert_eq!(w.keyword_rows().unwrap(), 1);
}

#[test]
fn prune_keeps_what_is_under_a_kept_folder_whichever_folder_it_was_filed_under() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    // A folder inside a kept one was chosen too (its files are filed under it), and is now taken away: its files are still
    // under the kept folder, and stay (the Swift engine prunes by where a file is).
    let mut inner = seen("/Users/test/src/vendor/b.rs", 2);
    inner.root = "/Users/test/src/vendor".into();
    let mut sibling = seen("/Users/test/src-old/c.rs", 3);
    sibling.root = "/Users/test/src-old".into();
    let mut other = seen("/elsewhere/x.rs", 4);
    other.root = "/elsewhere".into();
    w.see_files(&[seen("/Users/test/src/a.rs", 1), inner, sibling, other])
        .unwrap();
    // A trailing slash on the kept folder is the same folder; `src-old` is not under `src`.
    assert_eq!(
        w.prune_outside(&["/Users/test/src/".to_owned()], 10)
            .unwrap(),
        2
    );
    assert!(w.file("/Users/test/src/a.rs").unwrap().is_some());
    assert!(w.file("/Users/test/src/vendor/b.rs").unwrap().is_some());
    assert!(w.file("/Users/test/src-old/c.rs").unwrap().is_none());
    assert!(w.file("/elsewhere/x.rs").unwrap().is_none());
}

// ----- vectors --------------------------------------------------------------------------------------------------

fn many(w: &mut Writer, contents: u64, per: usize) {
    for n in 0..contents {
        let path = format!("/Users/test/src/f{n}.rs");
        add(w, &[(path.as_str(), n)], &[(n, per)]);
    }
}

#[test]
fn nearest_finds_the_stretch_whose_vector_it_is_given_and_agrees_with_a_plain_scan() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 40, 5);
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for(&text_of(17, 2)));
    let found = snap.vectors().nearest(&q, 5, 1, None).unwrap();
    let top = snap.stretch_of_row(found.hits[0].row).unwrap().unwrap();
    assert_eq!(snap.stretch(top).unwrap().unwrap().text, text_of(17, 2));
    assert!(found.hits[0].score > 0.99);
    // A plain scan over the same rows, in f64, gives the same order.
    let map = snap.vectors();
    let mut plain: Vec<(f64, usize)> = (0..map.rows())
        .map(|row| {
            let dot: f64 = map
                .row(row)
                .unwrap()
                .iter()
                .zip(q.iter())
                .map(|(a, b)| f64::from(a.to_f32()) * f64::from(*b))
                .sum();
            (dot, row)
        })
        .collect();
    plain.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let got: Vec<usize> = found.hits.iter().map(|h| h.row).collect();
    let want: Vec<usize> = plain.iter().take(5).map(|p| p.1).collect();
    assert_eq!(got, want);
    assert_eq!(found.stats.count as usize, map.rows());
}

#[test]
fn nearest_gives_the_same_answer_with_one_thread_and_four() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 120, 12);
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    assert!(snap.vectors().rows() > 1024, "more than one block of rows");
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for("some query"));
    let one = snap.vectors().nearest(&q, 50, 1, None).unwrap();
    for threads in [2, 4, 7, 64] {
        let many = snap.vectors().nearest(&q, 50, threads, None).unwrap();
        let rows = |n: &store::Nearest| {
            n.hits
                .iter()
                .map(|h| (h.row, h.score.to_bits()))
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&one), rows(&many), "{threads} threads");
        assert_eq!(one.stats, many.stats, "{threads} threads");
    }
}

#[test]
fn equal_scores_rank_the_lower_row_first() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    // Three stretches with the same vector.
    let same = vector_for("same");
    let stretch = |text: &str| store::NewStretch {
        owed: false,
        first_line: 1,
        last_line: 2,
        text: text.to_owned(),
        vector: Some(same.clone()),
    };
    let contents: Vec<_> = (0..3)
        .map(|n| store::NewContent {
            key: key(100 + n),
            title: None,
            stretches: vec![stretch(&format!("twin{n}"))],
        })
        .collect();
    let paths: Vec<String> = (0..3)
        .map(|n| format!("/Users/test/src/twin{n}.rs"))
        .collect();
    let seen_files: Vec<_> = paths.iter().map(|p| seen(p, 1)).collect();
    w.see_files(&seen_files).unwrap();
    w.commit(&Batch {
        contents,
        files: paths
            .iter()
            .enumerate()
            .map(|(n, p)| outcome(p, 100 + n as u64))
            .collect(),
    })
    .unwrap();
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&same);
    for threads in [1, 3] {
        let rows: Vec<usize> = snap
            .vectors()
            .nearest(&q, 3, threads, None)
            .unwrap()
            .hits
            .iter()
            .map(|h| h.row)
            .collect();
        assert_eq!(rows, vec![0, 1, 2]);
    }
}

#[test]
fn dead_rows_are_not_scored_and_the_filter_limits_hits_but_not_the_distribution() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/keep/a.rs", 1)], &[(1, 3)]);
    add(&mut w, &[("/Users/test/src/drop/b.rs", 2)], &[(2, 3)]);
    add(&mut w, &[("/Users/test/src/keep/sub/c.rs", 3)], &[(3, 3)]);
    w.mark_gone(&["/Users/test/src/drop/b.rs".to_owned()])
        .unwrap();
    w.purge_unreferenced(10).unwrap();
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let map = snap.vectors();
    assert_eq!((map.rows(), map.live_rows()), (6, 4));
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for(&text_of(2, 0)));
    let all = map.nearest(&q, 10, 1, None).unwrap();
    assert_eq!(all.stats.count, 4, "dead rows aren't scored");
    assert_eq!(all.hits.len(), 4);
    assert!(all.hits.iter().all(|h| map.is_live(h.row)));
    let mask = snap
        .folder_mask(&["/Users/test/src/keep/sub".to_owned()], None)
        .unwrap();
    assert_eq!(mask.count(), 2);
    let filtered = map.nearest(&q, 10, 1, Some(&mask)).unwrap();
    assert_eq!(filtered.hits.len(), 2);
    assert_eq!(filtered.stats, all.stats);
    let both = snap
        .folder_mask(
            &["/Users/test/src/keep".to_owned()],
            Some(&["code".to_owned()]),
        )
        .unwrap();
    assert_eq!(both.count(), 4);
    let none = snap
        .folder_mask(
            &["/Users/test/src/keep".to_owned()],
            Some(&["pdf".to_owned()]),
        )
        .unwrap();
    assert_eq!(none.count(), 0);
    // "/Users/test/src/kee" is not a folder of the files.
    assert_eq!(
        snap.folder_mask(&["/Users/test/src/kee".to_owned()], None)
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn zero_vectors_and_wrong_lengths_are_refused_and_nothing_is_written() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let bad = |vector: Vec<f32>| Batch {
        contents: vec![store::NewContent {
            key: key(1),
            title: None,
            stretches: vec![store::NewStretch {
                owed: false,
                first_line: 1,
                last_line: 1,
                text: "x".into(),
                vector: Some(vector),
            }],
        }],
        files: vec![],
    };
    assert!(matches!(
        w.commit(&bad(vec![0.0; DIM])),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        w.commit(&bad(vec![1.0; 10])),
        Err(Error::Invalid(_))
    ));
    let mut nan = vec![0.1; DIM];
    nan[5] = f32::NAN;
    assert!(matches!(w.commit(&bad(nan)), Err(Error::Invalid(_))));
    assert_eq!(w.rows(), 0);
    assert_eq!(w.counts().unwrap().stretches, 0);
}

#[test]
fn a_batch_over_the_limit_is_refused() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let too_many = Batch {
        contents: vec![store::NewContent {
            key: key(1),
            title: None,
            stretches: (0..store::MAX_BATCH_STRETCHES + 1)
                .map(|i| store::NewStretch {
                    owed: false,
                    first_line: 1,
                    last_line: 1,
                    text: format!("s{i}"),
                    vector: None,
                })
                .collect(),
        }],
        files: vec![],
    };
    assert!(matches!(w.commit(&too_many), Err(Error::Invalid(_))));
}

// ----- compaction -----------------------------------------------------------------------------------------------

#[test]
fn compaction_keeps_every_stretch_with_its_own_vector_and_the_order_of_rows() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 30, 4);
    let gone: Vec<String> = (0..30)
        .filter(|n| n % 2 == 0)
        .map(|n| format!("/Users/test/src/f{n}.rs"))
        .collect();
    w.mark_gone(&gone).unwrap();
    w.purge_unreferenced(100).unwrap();
    assert!(w.dead_share().unwrap() > 0.4);
    let before = stretch_order(dir.path());
    let report = w.compact().unwrap();
    assert_eq!(
        (report.rows_before, report.rows_after, report.generation),
        (90, 45, 2)
    );
    assert!(
        !dir.path().join("vectors.f16").exists(),
        "the old generation is gone"
    );
    assert!(dir.path().join("vectors-2.f16").exists());
    assert_eq!(w.counts().unwrap().dead_rows, 0);
    drop(w);
    // The same stretches in the same order, in fewer rows.
    let after = stretch_order(dir.path());
    assert_eq!(before, after);
    verify(dir.path());
    // And the writer can go on, and compact again.
    let mut w = open_writer(dir.path());
    assert_eq!(w.generation(), 2);
    add(&mut w, &[("/Users/test/src/new.rs", 500)], &[(500, 3)]);
    w.mark_gone(&["/Users/test/src/new.rs".to_owned()]).unwrap();
    w.purge_unreferenced(10).unwrap();
    w.compact().unwrap();
    assert_eq!(w.generation(), 3);
    drop(w);
    verify(dir.path());
}

fn stretch_order(dir: &Path) -> Vec<String> {
    let mut r = Reader::open(dir, FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut out = Vec::new();
    let mut after = 0;
    loop {
        let ids = snap.stretch_ids(after, 100).unwrap();
        let Some(&last) = ids.last() else { break };
        for id in ids {
            let s = snap.stretch(id).unwrap().unwrap();
            if s.vec_row.is_some() {
                out.push(s.text);
            }
        }
        after = last;
    }
    // Rows follow the order of the stretches.
    let rows: Vec<u64> = {
        let mut rows = Vec::new();
        let mut after = 0;
        loop {
            let ids = snap.stretch_ids(after, 100).unwrap();
            let Some(&last) = ids.last() else { break };
            for id in ids {
                if let Some(r) = snap.stretch(id).unwrap().unwrap().vec_row {
                    rows.push(r);
                }
            }
            after = last;
        }
        rows
    };
    assert!(
        rows.windows(2).all(|p| p[0] < p[1]),
        "rows are in stretch order"
    );
    out
}

#[test]
fn a_snapshot_taken_before_a_compaction_goes_on_answering_from_its_own_file() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 20, 4);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for(&text_of(11, 1)));
    let before = snap.vectors().nearest(&q, 8, 1, None).unwrap();
    let texts_before: Vec<String> = before
        .hits
        .iter()
        .map(|h| {
            snap.stretch(snap.stretch_of_row(h.row).unwrap().unwrap())
                .unwrap()
                .unwrap()
                .text
        })
        .collect();

    // The writer goes on while the snapshot is open: it deletes, compacts, deletes the old file, adds more.
    let gone: Vec<String> = (0..20)
        .filter(|n| n % 3 != 0)
        .map(|n| format!("/Users/test/src/f{n}.rs"))
        .collect();
    w.mark_gone(&gone).unwrap();
    w.purge_unreferenced(100).unwrap();
    w.compact().unwrap();
    // With a snapshot from before the switch open, no checkpoint can cover it yet: the old file is kept.
    assert!(dir.path().join("vectors.f16").exists());
    add(&mut w, &[("/Users/test/src/late.rs", 900)], &[(900, 5)]);

    // Same rows, same stretches, same answer: the old file stays mapped, and the database view is the old one.
    let again = snap.vectors().nearest(&q, 8, 1, None).unwrap();
    let texts_again: Vec<String> = again
        .hits
        .iter()
        .map(|h| {
            snap.stretch(snap.stretch_of_row(h.row).unwrap().unwrap())
                .unwrap()
                .unwrap()
                .text
        })
        .collect();
    assert_eq!(texts_before, texts_again);
    verify_snapshot(&snap);
    drop(snap);
    // A new snapshot sees the new generation and the new file.
    let snap = r.snapshot().unwrap();
    assert_eq!(snap.generation(), 2);
    verify_snapshot(&snap);
    assert!(snap.keyword_search("\"handler_900_0\"", 5).unwrap().len() == 1);
}

#[test]
fn a_reader_in_another_thread_sees_a_whole_index_while_the_writer_commits_deletes_and_compacts() {
    let dir = tempdir().unwrap();
    {
        let mut w = open_writer(dir.path());
        many(&mut w, 10, 3);
    }
    let path = dir.path().to_owned();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (path, stop) = (path.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut r = Reader::open(&path, FINGERPRINT).unwrap();
            let (mut snapshots, mut generations) = (0, std::collections::BTreeSet::new());
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let snap = r.snapshot().unwrap();
                verify_snapshot(&snap);
                generations.insert(snap.generation());
                snapshots += 1;
            }
            (snapshots, generations)
        })
    };
    let mut w = open_writer(&path);
    for round in 0..12u64 {
        for k in 0..6u64 {
            let n = 1000 + round * 10 + k;
            let p = format!("/Users/test/src/r{n}.rs");
            add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
        }
        let gone: Vec<String> = (0..6u64)
            .filter(|k| k % 2 == 0)
            .map(|k| format!("/Users/test/src/r{}.rs", 1000 + round * 10 + k))
            .collect();
        w.mark_gone(&gone).unwrap();
        w.purge_unreferenced(50).unwrap();
        if round % 3 == 2 {
            w.compact().unwrap();
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (snapshots, generations) = reader.join().unwrap();
    assert!(snapshots > 3, "the reader got {snapshots} snapshots");
    assert!(
        generations.len() > 1,
        "the reader saw generations {generations:?}"
    );
    drop(w);
    verify(&path);
}

// ----- opening, crashes in process, errors ----------------------------------------------------------------------

#[test]
fn a_second_writer_is_refused_until_the_first_is_gone() {
    let dir = tempdir().unwrap();
    let first = open_writer(dir.path());
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::WriterBusy)
    ));
    drop(first);
    assert!(Writer::open(dir.path(), config()).is_ok());
}

#[test]
fn another_fingerprint_sets_the_index_aside_and_starts_again() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 3, 3);
    drop(w);
    let mut other = config();
    other.fingerprint = "other-model/vectors2/cutter1".into();
    let (w, report) = Writer::open(dir.path(), other.clone()).unwrap();
    let (moved, why) = report.set_aside.expect("set aside");
    assert_eq!(why, SetAsideReason::Fingerprint);
    assert!(report.created);
    assert!(moved.join("engine.sqlite").exists());
    assert!(moved.join("vectors.f16").exists());
    assert_eq!(w.counts().unwrap().stretches, 0);
    assert_eq!(w.rows(), 0);
    drop(w);
    // A reader that expects the old fingerprint doesn't touch the new index.
    assert!(matches!(
        Reader::open(dir.path(), FINGERPRINT),
        Err(Error::FingerprintMismatch { .. })
    ));
    // The old index is whole where it was put.
    let (mut old, _) = (Reader::open(&moved, FINGERPRINT).unwrap(), ());
    assert_eq!(old.snapshot().unwrap().counts().unwrap().stretches, 9);
}

#[test]
fn the_indexes_set_aside_for_other_models_are_kept_to_the_newest_few() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 2, 2);
    drop(w);
    let mut moved = Vec::new();
    // Six changes of model in a row, quicker than the clock's second: the folders' names differ only by their number.
    for n in 0..6 {
        let mut other = config();
        other.fingerprint = format!("model-{n}/vectors2/cutter1");
        let (mut w, report) = Writer::open(dir.path(), other).unwrap();
        moved.push(report.set_aside.expect("set aside").0);
        many(&mut w, 1, 1);
    }
    let left = |dir: &std::path::Path| {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("set-aside-")
            })
            .count()
    };
    assert_eq!(left(dir.path()), store::MAX_SET_ASIDE);
    let (older, newest) = moved.split_at(moved.len() - store::MAX_SET_ASIDE);
    assert!(
        newest
            .iter()
            .all(|folder| folder.join("engine.sqlite").exists()),
        "the newest are kept: {newest:?}"
    );
    assert!(
        older.iter().all(|folder| !folder.exists()),
        "the oldest are gone: {older:?}"
    );
}

/// An index folder as a set-aside leaves it: what makes it ours is the database in it.
fn fake_aside(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("engine.sqlite"), b"old").unwrap();
    folder
}

/// The folder the old index was put in, and the old set-asides this open deleted.
fn change_model_reporting(
    dir: &std::path::Path,
    n: u32,
) -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
    let mut other = config();
    other.fingerprint = format!("model-{n}/vectors2/cutter1");
    let (mut w, report) = Writer::open(dir, other).unwrap();
    many(&mut w, 1, 1);
    (
        report.set_aside.expect("set aside").0,
        report.set_aside_removed,
    )
}

fn change_model(dir: &std::path::Path, n: u32) -> std::path::PathBuf {
    change_model_reporting(dir, n).0
}

#[test]
fn after_the_clock_was_set_back_the_newest_set_asides_are_still_the_ones_kept() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 1, 1);
    drop(w);
    // Two made when the clock was ahead of what it says now.
    fake_aside(dir.path(), "set-aside-4000000000-other-model");
    fake_aside(dir.path(), "set-aside-4000000001-other-model");
    let first = change_model(dir.path(), 1);
    let second = change_model(dir.path(), 2);
    assert!(
        first.exists() && second.exists(),
        "the two newest are kept: {first:?} {second:?}"
    );
    assert!(!dir.path().join("set-aside-4000000001-other-model").exists());
}

#[test]
fn a_damaged_copy_is_not_pushed_out_by_changes_of_model() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 1, 1);
    drop(w);
    let damaged = fake_aside(dir.path(), "set-aside-1-damaged");
    for n in 1..=5 {
        change_model(dir.path(), n);
    }
    assert!(damaged.exists(), "the damaged copy stays");
    let models = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("other-model"))
        .count();
    assert_eq!(models, store::MAX_SET_ASIDE);
}

#[test]
fn a_folder_that_only_looks_like_a_set_aside_is_neither_counted_nor_deleted() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 1, 1);
    drop(w);
    // Names with `%` and `_` (what a pattern match would trip on), and one holding someone's own files.
    let lookalikes: Vec<_> = [
        "set-aside-2-100%_done",
        "set-aside-3-a_b-c",
        "set-aside-7-other-model",
    ]
    .iter()
    .map(|name| {
        let folder = dir.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), b"mine").unwrap();
        folder
    })
    .collect();
    for n in 1..=4 {
        change_model(dir.path(), n);
    }
    assert!(
        lookalikes
            .iter()
            .all(|folder| folder.join("notes.txt").exists()),
        "someone's folders are left alone"
    );
}

#[test]
fn every_set_aside_that_is_deleted_is_reported_by_the_open_that_deleted_it() {
    let dir = tempdir().unwrap();
    let other_dir = tempdir().unwrap();
    for folder in [dir.path(), other_dir.path()] {
        let mut w = open_writer(folder);
        many(&mut w, 1, 1);
    }
    // Two stores at once in this process: each says its own.
    let mut moved = Vec::new();
    let mut removed = Vec::new();
    for n in 1..=4 {
        let (m, r) = change_model_reporting(dir.path(), n);
        moved.push(m);
        removed.extend(r);
        let (_, others) = change_model_reporting(other_dir.path(), n + 100);
        assert!(
            others
                .iter()
                .all(|folder| folder.starts_with(other_dir.path())),
            "{others:?}"
        );
    }
    assert_eq!(removed, moved[..2].to_vec());
}

#[test]
fn a_set_aside_still_works_when_a_failed_move_left_an_empty_folder_with_the_next_number() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 1, 1);
    drop(w);
    fake_aside(dir.path(), "set-aside-5-other-model");
    // What a move that stopped after making its folder leaves.
    std::fs::create_dir(dir.path().join("set-aside-6-other-model")).unwrap();
    let moved = change_model(dir.path(), 1);
    assert!(moved.join("engine.sqlite").exists(), "{moved:?}");
}

#[test]
fn a_damaged_database_is_renamed_and_reported_never_deleted() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 3, 3);
    drop(w);
    let db = dir.path().join("engine.sqlite");
    let mut bytes = std::fs::read(&db).unwrap();
    bytes[..100].fill(0x5a);
    std::fs::write(&db, &bytes).unwrap();
    let _ = std::fs::remove_file(dir.path().join("engine.sqlite-wal"));
    let _ = std::fs::remove_file(dir.path().join("engine.sqlite-shm"));
    let Err(Error::Corrupt { set_aside, .. }) = Writer::open(dir.path(), config()).map(|_| ())
    else {
        panic!("a damaged database is an error");
    };
    let moved = set_aside.expect("renamed aside");
    assert_eq!(std::fs::read(moved.join("engine.sqlite")).unwrap(), bytes);
    assert!(moved.join("vectors.f16").exists());
    // The next open starts an empty index.
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.created);
    assert_eq!(w.counts().unwrap().stretches, 0);
}

#[test]
fn a_reader_reports_damage_and_leaves_the_files_alone() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 2, 2);
    drop(w);
    let db = dir.path().join("engine.sqlite");
    let mut bytes = std::fs::read(&db).unwrap();
    bytes[..100].fill(0x5a);
    std::fs::write(&db, &bytes).unwrap();
    let _ = std::fs::remove_file(dir.path().join("engine.sqlite-wal"));
    let _ = std::fs::remove_file(dir.path().join("engine.sqlite-shm"));
    let err = Reader::open(dir.path(), FINGERPRINT)
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Corrupt {
                set_aside: None,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(db.exists());
}

#[test]
fn a_vector_file_shorter_than_the_index_says_is_damage_not_a_silent_fix() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 3, 3);
    drop(w);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.path().join("vectors.f16"))
        .unwrap();
    file.set_len(store::HEADER_BYTES as u64 + 3 * store::ROW_BYTES as u64)
        .unwrap();
    drop(file);
    let err = Writer::open(dir.path(), config()).map(|_| ()).unwrap_err();
    let Error::Corrupt { set_aside, .. } = err else {
        panic!("{err:?}")
    };
    assert!(set_aside.is_some());
}

#[test]
fn a_folder_that_cannot_be_written_is_its_own_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let sub = dir.path().join("index");
    std::fs::create_dir(&sub).unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = Writer::open(&sub, config()).map(|_| ());
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
    if std::fs::File::create(sub.join("probe")).is_ok() && result.is_ok() {
        // Running as a user the mode doesn't bind (root): nothing to test.
        return;
    }
    assert!(matches!(result, Err(Error::ReadOnly(_))), "{result:?}");
}

#[test]
fn a_full_vector_disk_is_refused_cleanly_and_the_same_batch_goes_in_when_there_is_room() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    w.set_disk_full(true);
    w.see_files(&[seen("/Users/test/src/b.rs", 1)]).unwrap();
    let batch = Batch {
        contents: vec![content(2, 5)],
        files: vec![outcome("/Users/test/src/b.rs", 2)],
    };
    assert!(matches!(w.commit(&batch), Err(Error::DiskFull)));
    assert_eq!(w.counts().unwrap().stretches, 3);
    w.set_disk_full(false);
    w.commit(&batch).unwrap();
    drop(w);
    verify(dir.path());
}

#[test]
fn a_full_database_is_refused_after_the_vectors_are_written_and_the_next_commit_lands_on_the_right_rows()
 {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    // The database may not grow: a real SQLITE_FULL, not an injected one.
    let pages: i64 = w
        .connection()
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap();
    w.connection()
        .pragma_update(None, "max_page_count", pages)
        .unwrap();
    let big = Batch {
        contents: vec![store::NewContent {
            key: key(2),
            title: None,
            stretches: (0..40)
                .map(|i| store::NewStretch {
                    owed: false,
                    first_line: 1,
                    last_line: 2,
                    text: format!("big{i} {}", "word ".repeat(400)),
                    vector: Some(vector_for(&format!("big{i} {}", "word ".repeat(400)))),
                })
                .collect(),
        }],
        files: vec![],
    };
    let rows_before = w.rows();
    let err = w.commit(&big).unwrap_err();
    assert!(matches!(err, Error::DiskFull), "{err:?}");
    assert_eq!(w.rows(), rows_before);
    // Room again. The vector file is longer than the database believes; the next commit writes at the committed
    // offset, so every row is still where its stretch says.
    w.connection()
        .pragma_update(None, "max_page_count", 1_000_000)
        .unwrap();
    w.commit(&big).unwrap();
    add(&mut w, &[("/Users/test/src/c.rs", 3)], &[(3, 3)]);
    drop(w);
    verify(dir.path());
}

#[test]
fn a_commit_stopped_at_any_step_leaves_a_whole_index_and_the_next_commit_works() {
    for step in ["after-vector-write", "after-vector-sync", "before-commit"] {
        let dir = tempdir().unwrap();
        let mut w = open_writer(dir.path());
        add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 4)]);
        w.see_files(&[seen("/Users/test/src/b.rs", 1)]).unwrap();
        w.fail_at(step);
        let batch = Batch {
            contents: vec![content(2, 5)],
            files: vec![outcome("/Users/test/src/b.rs", 2)],
        };
        assert!(
            matches!(w.commit(&batch), Err(Error::Injected(_))),
            "{step}"
        );
        drop(w); // what a killed process leaves behind
        let size = std::fs::metadata(dir.path().join("vectors.f16"))
            .unwrap()
            .len();
        assert!(
            size > store::HEADER_BYTES as u64 + 3 * store::ROW_BYTES as u64,
            "{step}: a tail is there"
        );
        let (mut w, report) = Writer::open(dir.path(), config()).unwrap();
        assert_eq!(
            report.tail_cut_bytes,
            4 * store::ROW_BYTES as u64,
            "{step}: the tail is cut off by the writer"
        );
        assert_eq!(w.counts().unwrap().stretches, 4, "{step}");
        verify(dir.path());
        w.commit(&batch).unwrap();
        drop(w);
        verify(dir.path());
    }
}

#[test]
fn a_commit_stopped_after_the_transaction_is_complete() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    w.see_files(&[seen("/Users/test/src/b.rs", 1)]).unwrap();
    w.fail_at("after-commit");
    let batch = Batch {
        contents: vec![content(2, 5)],
        files: vec![outcome("/Users/test/src/b.rs", 2)],
    };
    assert!(matches!(w.commit(&batch), Err(Error::Injected(_))));
    drop(w);
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert_eq!(report.tail_cut_bytes, 0);
    assert_eq!(w.counts().unwrap().stretches, 5);
    drop(w);
    verify(dir.path());
}

#[test]
fn a_compaction_stopped_at_any_step_leaves_a_whole_index_and_no_stray_files() {
    for step in [
        "compact-after-file",
        "compact-before-commit",
        "compact-after-commit",
    ] {
        let dir = tempdir().unwrap();
        let mut w = open_writer(dir.path());
        many(&mut w, 8, 4);
        let gone: Vec<String> = (0..4).map(|n| format!("/Users/test/src/f{n}.rs")).collect();
        w.mark_gone(&gone).unwrap();
        w.purge_unreferenced(100).unwrap();
        w.fail_at(step);
        assert!(matches!(w.compact(), Err(Error::Injected(_))), "{step}");
        drop(w);
        verify(dir.path());
        let (w, report) = Writer::open(dir.path(), config()).unwrap();
        assert_eq!(report.stale_files_removed, 1, "{step}");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("vectors"))
            .collect();
        assert_eq!(names.len(), 1, "{step}: {names:?}");
        // After the switch the new generation is the one; before it, the old one.
        assert_eq!(
            w.generation(),
            if step == "compact-after-commit" { 2 } else { 1 },
            "{step}"
        );
        drop(w);
        verify(dir.path());
        let mut w = open_writer(dir.path());
        w.compact().unwrap();
        drop(w);
        verify(dir.path());
    }
}

#[test]
fn compaction_is_triggered_by_the_share_of_dead_rows() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    many(&mut w, 10, 4);
    let gone: Vec<String> = (0..8).map(|n| format!("/Users/test/src/f{n}.rs")).collect();
    w.mark_gone(&gone).unwrap();
    w.purge_unreferenced(100).unwrap();
    // 24 of 30 rows are dead, but fewer than MIN_DEAD_ROWS: not worth a rewrite.
    assert!(w.dead_share().unwrap() > 0.5);
    assert!(w.compact_if_over(0.25).unwrap().is_none());
    assert!(w.compact().is_ok());
}

#[test]
fn the_keyword_index_keeps_arabic_as_written_and_finds_it_normalised() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let text = "مَدْرَسَة جميلة"; // with harakat
    w.see_files(&[seen("/Users/test/src/ar.txt", 1)]).unwrap();
    w.commit(&Batch {
        contents: vec![store::NewContent {
            key: key(77),
            title: None,
            stretches: vec![store::NewStretch {
                owed: false,
                first_line: 1,
                last_line: 1,
                text: text.into(),
                vector: None,
            }],
        }],
        files: vec![outcome("/Users/test/src/ar.txt", 77)],
    })
    .unwrap();
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let hits = snap.keyword_search("\"مدرسة\"*", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].original.as_deref(), Some(text));
    let Target::Stretch { id, .. } = hits[0].target else {
        panic!()
    };
    assert_eq!(snap.stretch(id).unwrap().unwrap().text, text);
}

#[test]
fn files_matching_and_keyword_exists_cover_names_and_shared_stretches() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(
        &mut w,
        &[
            ("/Users/test/src/p/one.rs", 4),
            ("/Users/test/src/q/two.rs", 4),
            ("/Users/test/src/q/three.rs", 8),
        ],
        &[(4, 2), (8, 2)],
    );
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    assert!(snap.keyword_exists("\"handler_4_0\"").unwrap());
    assert!(!snap.keyword_exists("\"handler_99_0\"").unwrap());
    let ids: Vec<i64> = ["one.rs", "two.rs", "three.rs"]
        .iter()
        .map(|n| {
            snap.file_by_path(&format!(
                "/Users/test/src/{}/{n}",
                if *n == "one.rs" { "p" } else { "q" }
            ))
            .unwrap()
            .unwrap()
            .id
        })
        .collect();
    let mut matching = snap.files_matching("\"handler_4_0\"", &ids).unwrap();
    matching.sort_unstable();
    assert_eq!(matching, vec![ids[0], ids[1]]);
    assert_eq!(snap.files_matching("three", &ids).unwrap(), vec![ids[2]]);
    assert!(snap.files_matching("three", &[]).unwrap().is_empty());
}
