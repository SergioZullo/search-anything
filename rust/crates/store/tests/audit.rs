//! What an independent audit found that the first tests missed. Each test here was written, and seen failing, before
//! the change that makes it pass.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use store::{Batch, DIM, Error, ROW_BYTES, Reader, Seen, Writer};
use tempfile::tempdir;

fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join("engine.sqlite")).unwrap()
}

fn setup(dir: &Path) -> u64 {
    let mut w = open_writer(dir);
    for n in 1..=3u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
    }
    let rows = w.rows();
    drop(w);
    rows
}

fn vec_len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("vectors.f16")).unwrap().len()
}

fn set_meta(dir: &Path, key: &str, value: &str) {
    let n = raw(dir)
        .execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, value])
        .unwrap();
    assert_eq!(n, 1, "meta {key}");
}

fn meta(dir: &Path, key: &str) -> String {
    raw(dir)
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .unwrap()
}

/// Writes `vec_rows` as given, with the checksum right (`fix`) or left as it was.
fn damage_rows(dir: &Path, rows: &str, fix: bool) {
    set_meta(dir, "vec_rows", rows);
    if fix {
        let generation: u64 = meta(dir, "vec_generation").parse().unwrap();
        let next: i64 = meta(dir, "next_row").parse().unwrap();
        let rows: u64 = rows.parse::<i128>().unwrap() as u64;
        set_meta(
            dir,
            "state_check",
            &store::state_checksum(generation, rows, next),
        );
    }
}

// ----- 1. a damaged row count ---------------------------------------------------------------------------------------

#[test]
fn a_damaged_row_count_is_damage_and_the_writer_never_cuts_the_vectors() {
    for (value, fix) in [
        ("36028797018963968", false), // 2^55
        ("36028797018963968", true),
        ("-1", false),
        ("-1", true),
        ("9223372036854775807", true),
    ] {
        let dir = tempdir().unwrap();
        setup(dir.path());
        let before = vec_len(dir.path());
        damage_rows(dir.path(), value, fix);
        let err = Writer::open(dir.path(), config()).map(|_| ()).unwrap_err();
        let Error::Corrupt { set_aside, .. } = err else {
            panic!("vec_rows {value} (checksum fixed: {fix}): {err:?}");
        };
        let moved = set_aside.expect("set aside");
        assert_eq!(
            std::fs::metadata(moved.join("vectors.f16")).unwrap().len(),
            before,
            "vec_rows {value} (checksum fixed: {fix}): the vectors were cut"
        );
    }
}

#[test]
fn a_damaged_row_count_is_an_error_for_a_reader_not_an_abort() {
    for (value, fix) in [
        ("36028797018963968", true),
        ("-1", true),
        ("36028797018963968", false),
    ] {
        let dir = tempdir().unwrap();
        setup(dir.path());
        damage_rows(dir.path(), value, fix);
        let result =
            Reader::open(dir.path(), FINGERPRINT).and_then(|mut r| r.snapshot().map(|_| ()));
        assert!(
            matches!(result, Err(Error::Corrupt { .. })),
            "vec_rows {value}: {result:?}"
        );
    }
}

#[test]
fn a_row_count_that_disagrees_with_the_tables_is_damage() {
    // Fewer rows than a stretch uses.
    let dir = tempdir().unwrap();
    let rows = setup(dir.path());
    damage_rows(dir.path(), &(rows - 2).to_string(), true);
    assert!(matches!(
        Writer::open(dir.path(), config()).map(|_| ()),
        Err(Error::Corrupt { .. })
    ));
    // A dead row that doesn't exist: rows are not all accounted for.
    let dir = tempdir().unwrap();
    setup(dir.path());
    raw(dir.path())
        .execute("INSERT INTO dead_rows(row) VALUES (1)", [])
        .unwrap();
    assert!(matches!(
        Writer::open(dir.path(), config()).map(|_| ()),
        Err(Error::Corrupt { .. })
    ));
}

#[test]
fn a_flipped_state_value_is_noticed_by_its_checksum() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    set_meta(dir.path(), "next_row", "5");
    let result = Reader::open(dir.path(), FINGERPRINT).and_then(|mut r| r.snapshot().map(|_| ()));
    assert!(matches!(result, Err(Error::Corrupt { .. })), "{result:?}");
}

/// A power cut can lose several WAL commits that were never synced while the vector file (synced for real) keeps their
/// rows: the tail can be as long as the lost commits together. When the state is whole it is cut, whatever its length.
#[test]
fn a_tail_of_any_length_is_cut_when_the_state_agrees_with_the_tables() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    let before = vec_len(dir.path());
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.path().join("vectors.f16"))
        .unwrap();
    file.set_len(before + 9000 * ROW_BYTES as u64).unwrap();
    drop(file);
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert_eq!(report.tail_cut_bytes, 9000 * ROW_BYTES as u64);
    assert!(report.set_aside.is_none());
    drop(w);
    assert_eq!(vec_len(dir.path()), before);
    verify(dir.path());
}

#[test]
fn a_migration_from_the_first_schema_adds_the_checksum_and_the_orphan_table() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    let c = raw(dir.path());
    c.execute_batch(
        "DROP TABLE orphans; DELETE FROM meta WHERE key = 'state_check'; PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(c);
    let (w, _) = Writer::open(dir.path(), config()).unwrap();
    assert_eq!(w.counts().unwrap().stretches, 12);
    drop(w);
    verify(dir.path());
}

// ----- 2. numbers that are not numbers -------------------------------------------------------------------------------

#[test]
fn a_component_that_is_infinite_as_float16_is_refused_before_anything_is_written() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let mut v = vector_for("big");
    v[3] = 70000.0;
    let batch = Batch {
        contents: vec![store::NewContent {
            key: key(1),
            title: None,
            stretches: vec![store::NewStretch {
                owed: false,
                first_line: 1,
                last_line: 1,
                text: "big".into(),
                vector: Some(v),
            }],
        }],
        files: vec![],
    };
    assert!(matches!(w.commit(&batch), Err(Error::Invalid(_))));
    assert_eq!(w.rows(), 0);
}

#[test]
fn a_query_with_a_nan_is_refused_and_a_filter_of_the_wrong_length_too() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for("q"));
    q[7] = f32::NAN;
    assert!(matches!(
        snap.vectors().try_nearest(&q, 5, 1, None),
        Err(Error::Invalid(_))
    ));
    q[7] = f32::INFINITY;
    assert!(matches!(
        snap.vectors().try_nearest(&q, 5, 1, None),
        Err(Error::Invalid(_))
    ));
    q.copy_from_slice(&vector_for("q"));
    let wrong = store::RowMask::empty(snap.vectors().rows() + 1);
    assert!(matches!(
        snap.vectors().try_nearest(&q, 5, 1, Some(&wrong)),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_row_that_scores_as_infinity_ranks_last_and_stays_out_of_the_stats() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    // Row 0's first component is now float16 infinity (as a damaged file could have it).
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.path().join("vectors.f16"))
        .unwrap();
    store_write_at(&file, store::HEADER_BYTES as u64, &[0x00, 0x7C]);
    drop(file);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q[0] = 1.0;
    let found = snap.vectors().nearest(&q, 100, 1, None).unwrap();
    assert_ne!(found.hits[0].row, 0, "the broken row ranked first");
    assert_eq!(found.hits.last().unwrap().row, 0);
    assert_eq!(found.stats.count as usize, snap.vectors().rows() - 1);
    assert!(found.stats.sum.is_finite() && found.stats.sum_sq.is_finite());
}

fn store_write_at(file: &std::fs::File, at: u64, bytes: &[u8]) {
    use std::os::unix::fs::FileExt;
    file.write_all_at(bytes, at).unwrap();
}

// ----- 3. a commit whose outcome is unknown --------------------------------------------------------------------------

fn batch_for(w: &mut Writer, path: &str, n: u64) -> Batch {
    w.see_files(&[seen(path, 1)]).unwrap();
    Batch {
        contents: vec![content(n, 5)],
        files: vec![outcome(path, n)],
    }
}

#[test]
fn a_commit_that_reports_an_error_after_taking_effect_does_not_let_the_next_commit_overwrite_it() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 4)]);
    let first = batch_for(&mut w, "/Users/test/src/b.rs", 2);
    w.fail_at("commit-reports-error");
    assert!(w.commit(&first).is_err(), "the fault must report an error");
    // The same writer goes on. What it believes must be what the database holds.
    assert_eq!(w.counts().unwrap().stretches, 4 + 5);
    let second = batch_for(&mut w, "/Users/test/src/c.rs", 3);
    w.commit(&second).unwrap();
    drop(w);
    verify(dir.path());
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    assert_eq!(r.snapshot().unwrap().counts().unwrap().stretches, 4 + 5 + 5);
}

#[test]
fn a_compaction_that_reports_an_error_after_the_switch_leaves_a_writer_that_knows_the_new_generation()
 {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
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
    w.fail_at("compact-commit-reports-error");
    assert!(w.compact().is_err());
    assert_eq!(w.generation(), 2, "the switch took effect");
    add(&mut w, &[("/Users/test/src/late.rs", 99)], &[(99, 3)]);
    drop(w);
    verify(dir.path());
}

#[test]
fn a_writer_that_cannot_find_out_where_it_stands_refuses_everything() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let batch = batch_for(&mut w, "/Users/test/src/b.rs", 2);
    w.fail_at("commit-reports-error");
    w.poison_next_resync();
    assert!(w.commit(&batch).is_err());
    assert!(matches!(w.commit(&batch), Err(Error::Poisoned)));
    assert!(matches!(w.counts(), Err(Error::Poisoned)));
    assert!(matches!(w.compact(), Err(Error::Poisoned)));
    drop(w);
    // A new writer finds a whole index.
    let (w, _) = Writer::open(dir.path(), config()).unwrap();
    drop(w);
    verify(dir.path());
}

// ----- 4. the lock file ------------------------------------------------------------------------------------------

#[test]
fn a_writer_whose_lock_file_was_deleted_stops_before_it_cuts_or_writes_anything() {
    let dir = tempdir().unwrap();
    let mut a = open_writer(dir.path());
    add(&mut a, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    std::fs::remove_file(dir.path().join("writer.lock")).unwrap();
    let mut b = open_writer(dir.path()); // the only way in; and now A must know it is not alone
    let batch = batch_for(&mut b, "/Users/test/src/b.rs", 2);
    b.commit(&batch).unwrap();
    let again = Batch {
        contents: vec![content(7, 3)],
        files: vec![],
    };
    assert!(matches!(a.commit(&again), Err(Error::LockLost)));
    assert!(matches!(a.compact(), Err(Error::LockLost)));
    drop(a);
    drop(b);
    verify(dir.path());
}

// ----- 5. fsync on macOS, and the old vector file -------------------------------------------------------------------

#[test]
fn checkpoints_flush_for_real_and_the_old_vector_file_stays_while_a_reader_could_still_need_a_checkpoint()
 {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let flush: i64 = w
        .connection()
        .query_row("PRAGMA checkpoint_fullfsync", [], |r| r.get(0))
        .unwrap();
    assert_eq!(flush, 1, "checkpoints must use F_FULLFSYNC");
    for n in 0..4u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
    }
    w.mark_gone(&["/Users/test/src/f0.rs".to_owned()]).unwrap();
    w.purge_unreferenced(10).unwrap();
    // A reader's snapshot older than the switch keeps the checkpoint from covering it.
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    w.compact().unwrap();
    assert!(
        dir.path().join("vectors.f16").exists(),
        "deleted before a checkpoint had passed the switch"
    );
    let sync: i64 = w
        .connection()
        .query_row("PRAGMA fullfsync", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sync, 0, "the setting for the switch is put back");
    drop(snap);
    drop(w);
    // The next writer finds nothing refers to it and removes it.
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert_eq!(report.stale_files_removed, 1);
    drop(w);
    assert!(!dir.path().join("vectors.f16").exists());
}

// ----- 6. folder ranges ---------------------------------------------------------------------------------------------

#[test]
fn a_file_name_made_of_the_highest_characters_is_still_inside_its_folder() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let odd = "/Users/test/src/d/\u{10FFFF}\u{10FFFF}x.rs";
    add(
        &mut w,
        &[(odd, 1), ("/Users/test/src/d/plain.rs", 2)],
        &[(1, 3), (2, 3)],
    );
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mask = snap
        .folder_mask(&["/Users/test/src/d".to_owned()], None)
        .unwrap();
    assert_eq!(mask.count(), 4, "both files' vectors");
    assert!(matches!(
        snap.folder_mask(&[String::new()], None),
        Err(Error::Invalid(_))
    ));
}

// ----- 7. limits of a scan --------------------------------------------------------------------------------------------

#[test]
fn a_huge_k_is_limited_to_the_rows() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for("q"));
    let found = snap.vectors().nearest(&q, usize::MAX, 2, None).unwrap();
    assert_eq!(found.hits.len(), snap.vectors().rows());
}

// ----- 8. contents nobody points at -----------------------------------------------------------------------------------

#[test]
fn a_content_a_file_has_left_is_out_of_the_results_and_the_stats_at_once_and_goes_by_itself() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    add(&mut w, &[("/Users/test/src/a.rs", 1)], &[(1, 3)]);
    add(&mut w, &[("/Users/test/src/b.rs", 2)], &[(2, 3)]);
    // a.rs changes: it is read again as another content.
    assert_eq!(
        w.see_files(&[seen("/Users/test/src/a.rs", 2)]).unwrap(),
        vec![Seen::Changed]
    );
    drop(w);
    {
        let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
        let snap = r.snapshot().unwrap();
        let mut q = [0f32; DIM];
        q.copy_from_slice(&vector_for(&text_of(1, 0)));
        let found = snap.vectors().nearest(&q, 10, 1, None).unwrap();
        let texts: Vec<String> = found
            .hits
            .iter()
            .map(|h| {
                snap.stretch(snap.stretch_of_row(h.row).unwrap().unwrap())
                    .unwrap()
                    .unwrap()
                    .text
            })
            .collect();
        assert!(
            texts.iter().all(|t| !t.contains("content1 ")),
            "scored: {texts:?}"
        );
        assert_eq!(
            found.stats.count, 2,
            "counted: the other content's two vectors"
        );
        assert!(
            snap.keyword_search("\"handler_1_0\"", 10)
                .unwrap()
                .is_empty(),
            "found by words"
        );
    }
    // It goes by itself, a few at a time, in the next commits.
    let (mut w, _) = Writer::open(dir.path(), config()).unwrap();
    add(&mut w, &[("/Users/test/src/a.rs", 3)], &[(3, 3)]);
    assert_eq!(
        w.unreferenced_count().unwrap(),
        0,
        "the automatic purge took it"
    );
    drop(w);
    verify(dir.path());
}

#[test]
fn a_content_committed_without_a_file_is_nobodys_and_goes_with_the_same_commit() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    w.commit(&Batch {
        contents: vec![content(5, 3)],
        files: vec![],
    })
    .unwrap();
    assert_eq!(w.unreferenced_count().unwrap(), 0);
    assert_eq!(w.counts().unwrap().stretches, 0);
}

// ----- 9. failures that leave nothing behind --------------------------------------------------------------------------

#[test]
fn a_compaction_that_fails_removes_its_half_written_file_and_can_be_tried_again() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    for n in 0..6u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
    }
    w.mark_gone(&["/Users/test/src/f0.rs".to_owned()]).unwrap();
    w.purge_unreferenced(10).unwrap();
    w.set_disk_full(true);
    assert!(matches!(w.compact(), Err(Error::DiskFull)));
    assert!(
        !dir.path().join("vectors-2.f16").exists(),
        "the half-written file was left"
    );
    w.set_disk_full(false);
    w.compact().unwrap();
    drop(w);
    verify(dir.path());
}

#[test]
fn vector_files_without_a_database_are_set_aside_not_deleted() {
    for how in ["missing", "empty"] {
        let dir = tempdir().unwrap();
        setup(dir.path());
        let before = vec_len(dir.path());
        for ext in ["", "-wal", "-shm"] {
            let p = dir.path().join(format!("engine.sqlite{ext}"));
            if how == "empty" && ext.is_empty() {
                std::fs::write(&p, b"").unwrap();
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
        let (w, report) = Writer::open(dir.path(), config()).unwrap();
        let (moved, _) = report.set_aside.expect(how);
        assert_eq!(
            std::fs::metadata(moved.join("vectors.f16")).unwrap().len(),
            before,
            "{how}"
        );
        assert_eq!(w.counts().unwrap().stretches, 0);
    }
}

#[test]
fn a_reader_whose_index_was_replaced_says_so() {
    let dir = tempdir().unwrap();
    setup(dir.path());
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let mut other = config();
    other.fingerprint = "another/model".into();
    let (w, report) = Writer::open(dir.path(), other).unwrap();
    assert!(report.set_aside.is_some());
    drop(w);
    assert!(matches!(r.snapshot().map(|_| ()), Err(Error::Replaced)));
    // Opened again, it is told what is true now.
    assert!(matches!(
        Reader::open(dir.path(), FINGERPRINT).map(|_| ()),
        Err(Error::FingerprintMismatch { .. })
    ));
}

#[test]
fn a_snapshot_outlives_two_compactions_and_a_set_aside() {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    for n in 0..8u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 4)]);
    }
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for(&text_of(5, 1)));
    let before = snap.vectors().nearest(&q, 10, 2, None).unwrap();
    for round in 0..2u64 {
        let gone = [format!("/Users/test/src/f{round}.rs")];
        w.mark_gone(&gone).unwrap();
        w.purge_unreferenced(10).unwrap();
        w.compact().unwrap();
    }
    drop(w);
    let mut other = config();
    other.fingerprint = "another/model".into();
    let (w, report) = Writer::open(dir.path(), other).unwrap();
    assert!(report.set_aside.is_some());
    drop(w);
    let again = snap.vectors().nearest(&q, 10, 2, None).unwrap();
    let rows = |n: &store::Nearest| {
        n.hits
            .iter()
            .map(|h| (h.row, h.score.to_bits()))
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(&before), rows(&again));
    verify_snapshot(&snap);
}

// ----- another process holds a map while the writer cuts and compacts ----------------------------------------------------

#[test]
fn map_child() {
    let Ok(dir) = std::env::var("STORE_MAP_DIR") else {
        return;
    };
    use std::io::{BufRead, Write};
    let mut r = Reader::open(Path::new(&dir), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector_for("q"));
    let mut told = false;
    loop {
        // Touch every committed row of the snapshot, as a search does.
        let found = snap.vectors().nearest(&q, 3, 2, None).unwrap();
        assert_eq!(found.stats.count as usize, snap.vectors().live_rows());
        if !told {
            println!("ready");
            std::io::stdout().flush().unwrap();
            told = true;
        }
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
    }
}

#[test]
fn another_process_can_hold_the_map_while_the_writer_cuts_a_tail_and_compacts() {
    use std::io::{BufRead, Write};
    use std::process::{Command, Stdio};
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    for n in 0..30u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 6)]);
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["map_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("STORE_MAP_DIR", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill(); // a failed assertion must not leave the reader spinning
            let _ = self.0.wait();
        }
    }
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut child = Guard(child);
    let mut line = String::new();
    while !line.trim().ends_with("ready") {
        line.clear();
        assert!(
            out.read_line(&mut line).unwrap() > 0,
            "the child ended before it was ready"
        );
    }
    // A killed commit leaves a tail; the next writer cuts it while the child has the file mapped.
    let batch = batch_for(&mut w, "/Users/test/src/new.rs", 500);
    w.fail_at("after-vector-sync");
    assert!(w.commit(&batch).is_err());
    drop(w);
    let (mut w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.tail_cut_bytes > 0);
    // And it compacts and deletes while the child still reads the old generation.
    let gone: Vec<String> = (0..15)
        .map(|n| format!("/Users/test/src/f{n}.rs"))
        .collect();
    w.mark_gone(&gone).unwrap();
    w.purge_unreferenced(100).unwrap();
    w.compact().unwrap();
    drop(w);
    std::thread::sleep(std::time::Duration::from_millis(300));
    writeln!(child.0.stdin.take().unwrap()).unwrap();
    let status = child.0.wait().unwrap();
    assert!(status.success(), "the reading process died: {status:?}");
}

// ----- flipping bytes -------------------------------------------------------------------------------------------------

#[test]
fn flipped_bytes_in_the_database_the_log_and_the_vector_header_give_an_answer_or_a_typed_error() {
    let seed: u64 = std::env::var("STORE_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_f00d);
    eprintln!("fuzz seed {seed} (STORE_FUZZ_SEED=<n> repeats it)");
    let golden = tempdir().unwrap();
    // Copy the files while the writer is still open, so the log is there.
    let src = tempdir().unwrap();
    let mut w = open_writer(src.path());
    for n in 1..=6u64 {
        let p = format!("/Users/test/src/f{n}.rs");
        add(&mut w, &[(p.as_str(), n)], &[(n, 3)]);
    }
    let rows = w.rows();
    for name in ["engine.sqlite", "engine.sqlite-wal", "vectors.f16"] {
        let _ = std::fs::copy(src.path().join(name), golden.path().join(name));
    }
    drop(w);
    let has_wal = golden.path().join("engine.sqlite-wal").exists();
    let vec_size = vec_len(golden.path());
    let mut rng = Rng(seed | 1);
    let (mut errors, mut answers, mut set_aside) = (0, 0, 0);
    for i in 0..500 {
        let work = tempdir().unwrap();
        for e in std::fs::read_dir(golden.path()).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), work.path().join(e.file_name())).unwrap();
        }
        let target = match rng.below(3) {
            0 => "engine.sqlite",
            1 if has_wal => "engine.sqlite-wal",
            1 => "engine.sqlite",
            _ => "vectors.f16",
        };
        let path = work.path().join(target);
        let mut bytes = std::fs::read(&path).unwrap();
        let limit = if target == "vectors.f16" {
            256
        } else {
            bytes.len()
        };
        let flips = 1 + rng.below(3);
        let mut where_ = Vec::new();
        for _ in 0..flips {
            let at = rng.below(limit as u64) as usize;
            bytes[at] ^= 1 + rng.below(255) as u8;
            where_.push(at);
        }
        std::fs::write(&path, &bytes).unwrap();
        let context = format!("iteration {i}: {target} bytes {where_:?}");
        let wd: PathBuf = work.path().to_owned();
        let outcome = std::panic::catch_unwind(move || {
            exercise(&wd, rows, vec_size, target == "engine.sqlite-wal")
        });
        match outcome {
            Err(_) => panic!("panic. {context}"),
            Ok(Err(typed)) => {
                errors += 1;
                let _ = typed;
            }
            Ok(Ok(sa)) => {
                answers += 1;
                set_aside += usize::from(sa);
            }
        }
    }
    eprintln!(
        "500 damaged copies: {answers} gave answers ({set_aside} after setting the index aside), {errors} typed errors"
    );
}

/// Opens as a reader and searches, then as a writer. Returns Ok(true) when the writer set the index aside, Ok(false) for
/// a whole answer, Err for a typed error; panics (or wrong answers) are failures.
fn exercise(dir: &Path, rows: u64, vec_size: u64, wal: bool) -> Result<bool, Error> {
    let reader_result = (|| -> Result<(), Error> {
        let mut r = Reader::open(dir, FINGERPRINT)?;
        let snap = r.snapshot()?;
        assert!(
            snap.vectors().rows() as u64 == rows || wal,
            "a reader saw {} rows of {rows}",
            snap.vectors().rows()
        );
        let mut q = [0f32; DIM];
        q.copy_from_slice(&vector_for("q"));
        let found = snap.vectors().try_nearest(&q, 5, 2, None)?;
        assert!(found.hits.len() <= 5);
        snap.keyword_search("\"handler_1_0\"", 10)?;
        snap.counts()?;
        let mut after = 0;
        loop {
            let ids = snap.stretch_ids(after, 50)?;
            let Some(&last) = ids.last() else { break };
            for id in ids {
                snap.stretch(id)?;
            }
            after = last;
        }
        Ok(())
    })();
    let _ = reader_result;
    let (w, report) = Writer::open(dir, config())?;
    if report.set_aside.is_some() {
        return Ok(true);
    }
    assert!(
        w.rows() == rows || wal,
        "writer opened with {} rows of {rows}",
        w.rows()
    );
    let size = vec_len(dir);
    assert!(
        size == vec_size || wal,
        "the vector file went from {vec_size} to {size} bytes silently"
    );
    w.counts()?;
    Ok(false)
}

#[allow(dead_code)]
fn unused(_: ()) -> PathBuf {
    PathBuf::new()
}
