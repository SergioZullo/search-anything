//! Words first, vectors later: a stretch written without its vector is searchable by its words at once, listed as owing a
//! vector, and paid whole content by whole content.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use common::*;
use store::{Batch, Error, NewContent, NewStretch, NewVectors, Reader, Writer};
use tempfile::tempdir;

/// Words only: every stretch but the last owes its vector; the last has none by design (as `content` makes it).
fn words(n: u64, stretches: usize) -> NewContent {
    let mut c = content(n, stretches);
    for s in &mut c.stretches {
        s.owed = s.vector.is_some();
        s.vector = None;
    }
    c
}

fn add_words(w: &mut Writer, path: &str, n: u64, stretches: usize) {
    w.see_files(&[seen(path, 1)]).unwrap();
    w.commit(&Batch {
        contents: vec![words(n, stretches)],
        files: vec![outcome(path, n)],
    })
    .unwrap();
}

/// The vectors that pay what content `n` owes, as the encoder would make them from each stretch's text.
fn payment(w: &Writer, content: i64) -> NewVectors {
    let owed = w.owed_among(&[content], 1024).unwrap().0;
    NewVectors {
        content,
        vectors: owed[0]
            .stretches
            .iter()
            .map(|s| (s.id, vector_for(&s.text)))
            .collect(),
    }
}

fn content_id(w: &Writer, n: u64) -> i64 {
    w.known(&key(n)).unwrap().unwrap()
}

#[test]
fn words_are_found_before_the_vectors_exist_and_the_debt_is_listed() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    let counts = w.counts().unwrap();
    assert_eq!((counts.stretches, counts.vectors, counts.owed), (4, 0, 1));
    assert_eq!(counts.files_in(store::State::Done), 1);
    drop(w);
    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    let hits = snap.keyword_search("handler_1_2", 5).unwrap();
    assert!(
        !hits.is_empty(),
        "the words of a stretch with no vector yet are found"
    );
    verify(dir.path());
}

#[test]
fn a_stretch_with_no_vector_by_design_is_not_owed() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    // `words` leaves the last of 4 stretches without a vector by design.
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    let owed = w.owed_among(&[content_id(&w, 1)], 1024).unwrap().0;
    assert_eq!(
        owed[0]
            .stretches
            .iter()
            .map(|s| s.ordinal)
            .collect::<Vec<_>>(),
        [0, 1, 2],
        "three owe, the fourth never will"
    );
    let id = content_id(&w, 1);
    w.commit_vectors(&[payment(&w, id)]).unwrap();
    assert_eq!(w.counts().unwrap().owed, 0);
    assert_eq!(w.counts().unwrap().vectors, 3);
    assert!(!w.has_owed().unwrap());
}

#[test]
fn what_the_encoder_is_given_is_the_text_as_it_was_written() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    // Normalising changes this text (case, accents, a ligature), so the words index holds it twice.
    let text = "Caf\u{e9} \u{FB01}le  HANDLER\tpath\\to  \u{1F600} end";
    let c = NewContent {
        key: key(9),
        title: Some("src/odd.rs".into()),
        stretches: vec![NewStretch {
            owed: true,
            first_line: 1,
            last_line: 1,
            vector: None,
            text: text.to_owned(),
        }],
    };
    w.see_files(&[seen("/Users/test/src/odd.rs", 1)]).unwrap();
    w.commit(&Batch {
        contents: vec![c],
        files: vec![outcome("/Users/test/src/odd.rs", 9)],
    })
    .unwrap();
    let owed = w.owed_contents(10, 10).unwrap();
    assert_eq!(owed[0].stretches[0].text, text);
    assert_eq!(owed[0].title.as_deref(), Some("src/odd.rs"));
    assert_eq!(owed[0].variant, "code");
}

#[test]
fn paying_gives_the_same_index_as_writing_words_and_vectors_together() {
    let together = tempdir().unwrap();
    let mut a = open_writer(together.path());
    add(
        &mut a,
        &[("/Users/test/src/a.rs", 1), ("/Users/test/src/b.rs", 2)],
        &[(1, 4), (2, 3)],
    );
    drop(a);

    let split = tempdir().unwrap();
    let mut b = open_writer(split.path());
    add_words(&mut b, "/Users/test/src/a.rs", 1, 4);
    add_words(&mut b, "/Users/test/src/b.rs", 2, 3);
    let (one, two) = (content_id(&b, 1), content_id(&b, 2));
    b.commit_vectors(&[payment(&b, one), payment(&b, two)])
        .unwrap();
    drop(b);

    let dump = |dir: &std::path::Path| {
        let mut reader = Reader::open(dir, FINGERPRINT).unwrap();
        let snap = reader.snapshot().unwrap();
        let mut out = Vec::new();
        let mut after = 0;
        loop {
            let ids = snap.stretch_ids(after, 100).unwrap();
            let Some(&last) = ids.last() else { break };
            for id in ids {
                let s = snap.stretch(id).unwrap().unwrap();
                let row = s
                    .vec_row
                    .map(|r| snap.vectors().row(r as usize).unwrap().to_vec());
                out.push((s.ordinal, s.first_line, s.last_line, s.text, row));
            }
            after = last;
        }
        (
            out,
            snap.counts().unwrap().vectors,
            snap.keyword_rows().unwrap(),
        )
    };
    assert_eq!(dump(together.path()), dump(split.path()));
    verify(split.path());
}

#[test]
fn a_content_is_paid_whole_or_the_payment_is_refused() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    let id = content_id(&w, 1);
    let mut part = payment(&w, id);
    part.vectors.pop();
    assert!(matches!(w.commit_vectors(&[part]), Err(Error::Invalid(_))));
    let mut strange = payment(&w, id);
    strange.vectors[0].0 = 999_999;
    assert!(matches!(
        w.commit_vectors(&[strange]),
        Err(Error::Invalid(_))
    ));
    assert_eq!(w.counts().unwrap().owed, 1, "nothing was paid");
    assert_eq!(w.counts().unwrap().vectors, 0);
    verify(dir.path());
}

#[test]
fn a_stretch_cannot_have_a_vector_and_owe_one() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let mut c = content(1, 2);
    c.stretches[0].owed = true;
    w.see_files(&[seen("/Users/test/src/a.rs", 1)]).unwrap();
    let err = w.commit(&Batch {
        contents: vec![c],
        files: vec![outcome("/Users/test/src/a.rs", 1)],
    });
    assert!(matches!(err, Err(Error::Invalid(_))));
}

#[test]
fn a_copy_shares_the_content_and_so_the_debt() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 3);
    w.see_files(&[seen("/Users/test/src/copy.rs", 1)]).unwrap();
    w.commit(&Batch {
        contents: vec![],
        files: vec![outcome("/Users/test/src/copy.rs", 1)],
    })
    .unwrap();
    assert_eq!(w.counts().unwrap().owed, 1, "one debt for two files");
    let id = content_id(&w, 1);
    w.commit_vectors(&[payment(&w, id)]).unwrap();
    assert_eq!(w.counts().unwrap().owed, 0);
}

#[test]
fn a_content_nobody_points_at_owes_nothing_that_is_asked_for_and_is_purged_with_its_debt() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 3);
    let id = content_id(&w, 1);
    let pay = payment(&w, id);
    w.mark_gone(&["/Users/test/src/a.rs".to_owned()]).unwrap();
    assert!(!w.has_owed().unwrap());
    assert!(w.owed_contents(10, 10).unwrap().is_empty());
    // A payment made out before the file left is not written.
    let report = w.commit_vectors(&[pay]).unwrap();
    assert_eq!((report.contents_paid, report.contents_gone), (0, 1));
    assert_eq!(w.counts().unwrap().rows, 0);
    w.purge_unreferenced(10).unwrap();
    let left: i64 = w
        .connection()
        .query_row("SELECT COUNT(*) FROM owed", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0, "the purge took the debt with the content");
}

#[test]
fn a_payment_stopped_at_any_step_leaves_a_whole_index_and_the_next_try_works() {
    for step in [
        "after-vector-write",
        "after-vector-sync",
        "before-commit",
        "commit-reports-error",
    ] {
        let dir = tempdir().unwrap();
        let mut w = open_writer(dir.path());
        add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
        add_words(&mut w, "/Users/test/src/b.rs", 2, 3);
        let (one, two) = (content_id(&w, 1), content_id(&w, 2));
        let pay = [payment(&w, one), payment(&w, two)];
        w.fail_at(step);
        assert!(
            matches!(w.commit_vectors(&pay), Err(Error::Injected(_))),
            "{step}"
        );
        drop(w);
        verify(dir.path());
        let (mut w, _) = Writer::open(dir.path(), config()).unwrap();
        let state = w.counts().unwrap();
        // Either the whole payment is in or none of it is, never half.
        assert!(
            (state.owed, state.vectors) == (2, 0) || (state.owed, state.vectors) == (0, 5),
            "{step}: {state:?}"
        );
        if state.owed == 2 {
            let pay = [payment(&w, one), payment(&w, two)];
            w.commit_vectors(&pay).unwrap();
        }
        assert_eq!(
            (w.counts().unwrap().owed, w.counts().unwrap().vectors),
            (0, 5)
        );
        drop(w);
        verify(dir.path());
    }
}

#[test]
fn giving_up_a_content_fails_its_files_and_removes_its_words() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 3);
    let id = content_id(&w, 1);
    assert_eq!(
        w.give_up_vectors(id, "the encoder refused a stretch")
            .unwrap(),
        ["/Users/test/src/a.rs"]
    );
    let file = w.file("/Users/test/src/a.rs").unwrap().unwrap();
    assert_eq!(file.state, store::State::Failed);
    assert_eq!(
        file.detail.as_deref(),
        Some("the encoder refused a stretch")
    );
    assert_eq!(file.content, None);
    assert!(!w.has_owed().unwrap());
    w.purge_unreferenced(10).unwrap();
    assert_eq!(w.counts().unwrap().contents, 0);
}

#[test]
fn an_index_made_before_vectors_could_come_later_is_opened_as_it_is_with_nothing_owed() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 4)]);
    // Make it as the old engine did: no table of what is owed.
    w.connection().execute_batch("DROP TABLE owed").unwrap();
    drop(w);
    let before = {
        let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
        let s = r.snapshot().unwrap();
        (s.counts().unwrap(), s.keyword_rows().unwrap())
    };
    assert_eq!(
        before.0.owed, 0,
        "a reader needs no table to say nothing is owed"
    );
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(!report.created, "it is not made again");
    assert!(report.set_aside.is_none(), "and not set aside");
    assert!(!w.has_owed().unwrap());
    let after = w.counts().unwrap();
    assert_eq!(after.stretches, before.0.stretches);
    assert_eq!(after.vectors, before.0.vectors);
    drop(w);
    verify(dir.path());
}

#[test]
fn contents_are_listed_oldest_first_with_the_stretches_bounded() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    for n in 1..=5 {
        add_words(&mut w, &format!("/Users/test/src/f{n}.rs"), n, 4);
    }
    let all = w.owed_contents(10, 1000).unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.windows(2).all(|p| p[0].content < p[1].content));
    // 3 stretches owed each: two contents reach 6 >= 4 stretches.
    assert_eq!(w.owed_contents(10, 4).unwrap().len(), 2);
    assert_eq!(w.owed_contents(1, 1000).unwrap().len(), 1);
}

/// What an older engine's purge does to a content: its words, stretches and the content row go, and it knows nothing of
/// `owed`.
fn purge_like_the_old_engine(w: &Writer, content: i64) {
    let c = w.connection();
    c.execute(
        "DELETE FROM fts WHERE rowid IN (SELECT id FROM stretches WHERE content = ?1)",
        [content],
    )
    .unwrap();
    c.execute("DELETE FROM stretches WHERE content = ?1", [content])
        .unwrap();
    c.execute("DELETE FROM contents WHERE id = ?1", [content])
        .unwrap();
}

fn owed_rows(w: &Writer) -> i64 {
    w.connection()
        .query_row("SELECT COUNT(*) FROM owed", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn an_older_engine_deleting_a_content_takes_its_debt_with_it() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    let id = content_id(&w, 1);
    assert_eq!(owed_rows(&w), 3);
    w.connection()
        .execute("UPDATE files SET content = NULL", [])
        .unwrap();
    purge_like_the_old_engine(&w, id);
    assert_eq!(owed_rows(&w), 0, "the schema's own trigger clears it");
}

/// An index left as an engine without the trigger would leave it: debts for a content that is gone, for a stretch that
/// does not exist and for a stretch that has its vector.
fn index_with_stale_debts(dir: &std::path::Path) -> (i64, i64) {
    let mut w = open_writer(dir);
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    add(&mut w, &[("/Users/test/src/b.rs", 2)], &[(2, 4)]);
    let (gone, paid) = (content_id(&w, 1), content_id(&w, 2));
    let c = w.connection();
    c.execute_batch("DROP TRIGGER owed_with_content").unwrap();
    c.execute(
        "UPDATE files SET content = NULL WHERE path LIKE '%a.rs'",
        [],
    )
    .unwrap();
    purge_like_the_old_engine(&w, gone);
    // The content is gone, a stretch that never was, and a stretch that has its vector (ordinal 0 of content 2).
    for (content, ordinal) in [(gone, 0), (paid, 9), (paid, 0), (777, 0)] {
        c.execute(
            "INSERT OR IGNORE INTO owed(content, ordinal) VALUES(?1, ?2)",
            [content, ordinal],
        )
        .unwrap();
    }
    assert!(owed_rows(&w) >= 4);
    (gone, paid)
}

#[test]
fn debts_left_behind_by_an_older_engine_are_not_debts_for_a_reader_or_a_writer() {
    let dir = tempdir().unwrap();
    index_with_stale_debts(dir.path());
    // A reader that arrives before any writer counts none of them.
    {
        let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
        let s = r.snapshot().unwrap();
        assert_eq!(s.counts().unwrap().owed, 0);
    }
    let (w, _) = Writer::open(dir.path(), config()).unwrap();
    assert!(!w.has_owed().unwrap());
    assert_eq!(w.owed_count().unwrap(), 0);
    assert!(w.owed_contents(10, 1000).unwrap().is_empty());
    assert_eq!(owed_rows(&w), 0, "and opening deletes them");
    assert_eq!(w.counts().unwrap().owed, 0);
    drop(w);
    verify(dir.path());
}

#[test]
fn a_content_given_a_dead_contents_id_does_not_inherit_its_debt() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 4);
    let id = content_id(&w, 1);
    w.connection()
        .execute("UPDATE files SET content = NULL", [])
        .unwrap();
    purge_like_the_old_engine(&w, id);
    // The id is free again: the next content that is not owed anything takes it.
    add(&mut w, &[("/Users/test/src/c.rs", 3)], &[(3, 4)]);
    assert_eq!(content_id(&w, 3), id, "the id is reused");
    assert!(!w.has_owed().unwrap());
    assert_eq!(w.owed_contents(10, 1000).unwrap().len(), 0);
}

#[test]
fn a_content_given_up_is_gone_whole_and_a_copy_that_comes_later_is_read_again() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add_words(&mut w, "/Users/test/src/a.rs", 1, 3);
    let id = content_id(&w, 1);
    w.give_up_vectors(id, "the encoder refused a stretch")
        .unwrap();
    // Gone at once, not at the next purge: nothing is left to be found, linked to, or counted.
    let c = w.counts().unwrap();
    assert_eq!((c.contents, c.stretches, c.owed), (0, 0, 0));
    assert_eq!(w.known(&key(1)).unwrap(), None);
    assert_eq!(w.unreferenced_count().unwrap(), 0);
    assert_eq!(owed_rows(&w), 0);
    // A copy of the same bytes arrives: it is new, with its words and its debt, as the first one was.
    add_words(&mut w, "/Users/test/src/copy.rs", 1, 3);
    assert_eq!(w.owed_count().unwrap(), 1);
    drop(w);
    verify(dir.path());
}

#[test]
fn giving_up_stopped_at_any_step_leaves_a_whole_index() {
    for step in ["before-commit", "commit-reports-error", "after-commit"] {
        let dir = tempdir().unwrap();
        let mut w = open_writer(dir.path());
        add_words(&mut w, "/Users/test/src/a.rs", 1, 3);
        let id = content_id(&w, 1);
        w.fail_at(step);
        assert!(
            matches!(w.give_up_vectors(id, "refused"), Err(Error::Injected(_))),
            "{step}"
        );
        drop(w);
        verify(dir.path());
        let (mut w, _) = Writer::open(dir.path(), config()).unwrap();
        let file = w.file("/Users/test/src/a.rs").unwrap().unwrap();
        let c = w.counts().unwrap();
        if step == "before-commit" {
            // Nothing happened: the content is whole and still owes.
            assert_eq!((c.contents, c.owed), (1, 1), "{step}");
            assert_eq!(file.content, Some(id), "{step}");
            w.give_up_vectors(id, "refused").unwrap();
        }
        let c = w.counts().unwrap();
        assert_eq!((c.contents, c.stretches, c.owed), (0, 0, 0), "{step}");
        let file = w.file("/Users/test/src/a.rs").unwrap().unwrap();
        assert_eq!(file.state, store::State::Failed, "{step}");
        drop(w);
        verify(dir.path());
    }
}

#[test]
fn a_list_of_fresh_contents_stops_at_the_stretch_cap() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let mut ids = Vec::new();
    for n in 1..=5 {
        add_words(&mut w, &format!("/Users/test/src/f{n}.rs"), n, 4);
        ids.push(content_id(&w, n));
    }
    // 3 stretches owed each: a cap of 4 lists two contents and looked at two.
    let (owed, looked) = w.owed_among(&ids, 4).unwrap();
    assert_eq!((owed.len(), looked), (2, 2));
    // The first is listed whatever the cap.
    let (owed, looked) = w.owed_among(&ids, 1).unwrap();
    assert_eq!((owed.len(), looked), (1, 1));
    let (owed, looked) = w.owed_among(&ids, 1000).unwrap();
    assert_eq!((owed.len(), looked), (5, 5));
}

#[test]
fn the_list_passes_by_debts_that_are_nobodys_and_still_fills_up() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    for n in 1..=6 {
        add_words(&mut w, &format!("/Users/test/src/f{n}.rs"), n, 4);
    }
    // Two of the contents in the middle lose their files: nobody's now, and their rows stay until a purge.
    for n in [2, 3] {
        w.connection()
            .execute(
                "UPDATE files SET content = NULL WHERE path = ?1",
                [format!("/Users/test/src/f{n}.rs")],
            )
            .unwrap();
        w.connection()
            .execute(
                "INSERT OR IGNORE INTO orphans(content) VALUES(?1)",
                [content_id(&w, n)],
            )
            .unwrap();
    }
    let listed = w.owed_contents(3, 1000).unwrap();
    let wanted: Vec<i64> = [1, 4, 5].iter().map(|&n| content_id(&w, n)).collect();
    assert_eq!(listed.iter().map(|o| o.content).collect::<Vec<_>>(), wanted);
    assert_eq!(w.owed_count().unwrap(), 4);
}
