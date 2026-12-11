//! The second audit's findings. Each test was written, and seen failing, before the change that makes it pass.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::Path;
use store::{Batch, DIM, Error, Reader, Seen, State, Writer};
use tempfile::tempdir;

fn six_files_two_gone(dir: &Path) -> Writer {
    let mut w = open_writer(dir);
    for n in 0..6u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
    }
    w.mark_gone(&[
        "/Users/test/src/f0.rs".to_owned(),
        "/Users/test/src/f1.rs".to_owned(),
    ])
    .unwrap();
    w.purge_unreferenced(10).unwrap();
    w
}

fn pragma(w: &Writer, name: &str) -> i64 {
    w.connection()
        .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
        .unwrap()
}

// ----- S1: after the switch commit, nothing that follows may undo it ---------------------------------------------------

#[test]
fn a_failure_after_the_switch_commit_does_not_delete_the_file_the_index_now_names() {
    for step in ["compact-restore", "compact-sweep"] {
        let dir = tempdir().unwrap();
        let mut w = six_files_two_gone(dir.path());
        w.fail_at(step);
        let report = w.compact().unwrap_or_else(|e| {
            panic!("{step}: the switch is committed, so this is not an error: {e:?}")
        });
        assert_eq!(report.generation, 2);
        assert!(
            report.pragmas_not_restored || report.sweep_failed,
            "{step}: the failure is reported"
        );
        assert!(dir.path().join("vectors-2.f16").exists(), "{step}");
        assert_eq!(w.generation(), 2);
        add(&mut w, &[("/Users/test/src/late.rs", 99)], &[(99, 3)]);
        drop(w);
        verify(dir.path());
    }
}

#[test]
fn a_switch_that_fails_leaves_the_pragmas_as_they_were() {
    let dir = tempdir().unwrap();
    let mut w = six_files_two_gone(dir.path());
    let (sync, full) = (pragma(&w, "synchronous"), pragma(&w, "fullfsync"));
    w.fail_at("compact-before-commit");
    assert!(w.compact().is_err());
    assert_eq!(pragma(&w, "synchronous"), sync);
    assert_eq!(pragma(&w, "fullfsync"), full);
}

// ----- S3: a file that changed while it was being read ---------------------------------------------------------------

#[test]
fn a_commit_for_a_file_that_changed_meanwhile_leaves_it_pending() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let p = "/Users/test/src/a.rs";
    w.see_files(&[seen(p, 1)]).unwrap();
    let batch = Batch {
        contents: vec![content(1, 3)],
        files: vec![outcome(p, 1)],
    };
    // The file is written again before the result arrives.
    assert_eq!(w.see_files(&[seen(p, 2)]).unwrap(), vec![Seen::Changed]);
    let read = HashMap::from([(p.to_owned(), (100u64, 1i64))]);
    let report = w.commit_expecting(&batch, &read).unwrap();
    assert_eq!(report.files_changed, 1);
    let file = w.file(p).unwrap().unwrap();
    assert_eq!(file.state, State::Pending);
    assert_eq!(file.content, None);
    // Read again, with what it is now, it is done.
    let read = HashMap::from([(p.to_owned(), (100u64, 2i64))]);
    let report = w.commit_expecting(&batch, &read).unwrap();
    assert_eq!(report.files_changed, 0);
    assert_eq!(w.file(p).unwrap().unwrap().state, State::Done);
}

// ----- S4: a content that was answered `known` and purged before the link ----------------------------------------------

#[test]
fn a_known_content_that_was_purged_before_its_link_skips_the_file_and_not_the_batch() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    w.mark_gone(&["/Users/test/src/a.rs".to_owned()]).unwrap();
    assert!(w.known(&key(1)).unwrap().is_some());
    w.purge_unreferenced(10).unwrap();
    w.see_files(&[
        seen("/Users/test/src/b.rs", 1),
        seen("/Users/test/src/c.rs", 1),
    ])
    .unwrap();
    let batch = Batch {
        contents: vec![content(2, 2)],
        files: vec![
            outcome("/Users/test/src/b.rs", 1),
            outcome("/Users/test/src/c.rs", 2),
        ],
    };
    let report = w.commit(&batch).unwrap();
    assert_eq!(report.files_content_gone, 1);
    assert_eq!(
        w.file("/Users/test/src/b.rs").unwrap().unwrap().state,
        State::Pending
    );
    assert_eq!(
        w.file("/Users/test/src/c.rs").unwrap().unwrap().state,
        State::Done
    );
}

#[test]
fn the_automatic_purge_leaves_alone_what_this_writer_answered_known_since_its_last_commit() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    w.mark_gone(&["/Users/test/src/a.rs".to_owned()]).unwrap();
    assert!(w.known(&key(1)).unwrap().is_some());
    // Another commit, whose automatic purge would take content 1.
    add(&mut w, &[("/Users/test/src/z.rs", 9)], &[(9, 2)]);
    w.see_files(&[seen("/Users/test/src/b.rs", 1)]).unwrap();
    let report = w
        .commit(&Batch {
            contents: vec![],
            files: vec![outcome("/Users/test/src/b.rs", 1)],
        })
        .unwrap();
    assert_eq!(report.files_content_gone, 0);
    assert_eq!(
        w.file("/Users/test/src/b.rs").unwrap().unwrap().state,
        State::Done
    );
}

// ----- S5 --------------------------------------------------------------------------------------------------------------

#[test]
fn nearest_says_why_it_found_nothing() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q[0] = f32::NAN;
    assert!(matches!(
        snap.vectors().nearest(&q, 3, 1, None),
        Err(Error::Invalid(_))
    ));
}

// ----- S6: old vector files -----------------------------------------------------------------------------------------------

#[test]
fn at_most_two_old_vector_files_wait_and_a_commit_sweeps_them_in_time() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    w.compact().unwrap();
    w.compact().unwrap();
    assert!(
        matches!(w.compact(), Err(Error::Busy)),
        "a third waits its turn"
    );
    assert!(dir.path().join("vectors.f16").exists());
    drop(snap);
    // Nobody holds the old files now. A checkpoint was refused lately, so commits wait for the 50th to look again.
    for n in 10..60u64 {
        let p = format!("/Users/test/src/g{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 2)]);
    }
    assert!(!dir.path().join("vectors.f16").exists());
    assert!(!dir.path().join("vectors-2.f16").exists());
    assert!(dir.path().join("vectors-3.f16").exists());
    drop(w);
    verify(dir.path());
}

// ----- S7 ----------------------------------------------------------------------------------------------------------------

#[test]
fn a_keyword_check_leaves_out_contents_no_file_has() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    assert!(r.snapshot().unwrap().keyword_exists("content1").unwrap());
    w.mark_gone(&["/Users/test/src/a.rs".to_owned()]).unwrap();
    // Not purged yet: the automatic step takes it at the next commit.
    assert_eq!(w.unreferenced_count().unwrap(), 1);
    assert!(!r.snapshot().unwrap().keyword_exists("content1").unwrap());
}

#[test]
fn a_move_onto_a_path_in_the_index_replaces_it() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(
        &mut w,
        &[("/Users/test/src/a.rs", 1), ("/Users/test/src/b.rs", 2)],
        &[(1, 2), (2, 2)],
    );
    let moved = w.file("/Users/test/src/a.rs").unwrap().unwrap().content;
    assert!(
        w.move_file(
            "/Users/test/src/a.rs",
            "/Users/test/src/b.rs",
            "/Users/test/src"
        )
        .unwrap()
    );
    assert!(w.file("/Users/test/src/a.rs").unwrap().is_none());
    assert_eq!(
        w.file("/Users/test/src/b.rs").unwrap().unwrap().content,
        moved
    );
    drop(w);
    verify(dir.path());
}

#[test]
fn the_fingerprint_is_compared_before_the_index_is_migrated() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 2)]);
    drop(w);
    let c = Connection::open(dir.path().join("engine.sqlite")).unwrap();
    c.execute_batch(
        "DROP TABLE orphans; DELETE FROM meta WHERE key = 'state_check'; PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(c);
    let mut other = config();
    other.fingerprint = "another model".into();
    let (_w, report) = Writer::open(dir.path(), other).unwrap();
    let (moved, _) = report.set_aside.unwrap();
    let old = Connection::open(moved.join("engine.sqlite")).unwrap();
    let version: i64 = old
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        version, 1,
        "an index for another model is set aside as it was"
    );
}

#[test]
fn the_other_writing_calls_check_the_lock_too() {
    let dir = tempdir().unwrap();
    let mut a = open_writer(dir.path());
    add(&mut a, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    std::fs::remove_file(dir.path().join("writer.lock")).unwrap();
    let _b = open_writer(dir.path());
    assert!(matches!(
        a.mark_gone(&["/Users/test/src/a.rs".to_owned()]),
        Err(Error::LockLost)
    ));
    assert!(matches!(a.purge_unreferenced(5), Err(Error::LockLost)));
    assert!(matches!(
        a.move_file(
            "/Users/test/src/a.rs",
            "/Users/test/src/q.rs",
            "/Users/test/src"
        ),
        Err(Error::LockLost)
    ));
    assert!(matches!(
        a.prune_outside(&["/x".to_owned()], 5),
        Err(Error::LockLost)
    ));
}
