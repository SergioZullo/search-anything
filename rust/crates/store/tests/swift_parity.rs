//! Keyword search over the same rows gives the same answers as the Swift engine's own index.
//!
//! Needs an index the Swift engine built (`digup index --code --index .dev/store-agent/<name> <folders>`), so it is
//! ignored by default and says why. Run it with
//! `STORE_SWIFT_INDEX=<code.sqlite>[:<code.sqlite>...] cargo test -p store --test swift_parity -- --ignored --nocapture`.
//! The Swift index is copied to a temporary folder first and never written to; nothing of it is kept.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use store::{
    Batch, ContentKey, FileOutcome, FileSeen, NewContent, NewStretch, Outcome, Reader, Writer,
};
use tempfile::tempdir;

/// Thirty queries of the kind people type into a code search: concepts, identifiers, names of files, and a prefix.
const QUERIES: [&str; 30] = [
    "database connection",
    "keyword search",
    "vector scan",
    "file crawler",
    "index store",
    "embedding model",
    "settings",
    "open file at line",
    "transaction rollback",
    "memory limit",
    "thread",
    "unsafe",
    "package manifest",
    "readme",
    "retry",
    "invoice",
    "gateway webhooks",
    "error handling",
    "cache size",
    "sqlite",
    "struct",
    "func",
    "the quick brown fox",
    "Searcher",
    "fts",
    "stretch",
    "normalized text",
    "store.swift",
    "download model",
    "xyzzyplugh",
];

struct Imported {
    files: usize,
    stretches: usize,
}

/// Puts the Swift index's files and stretches into a store, in the Swift engine's order, with one content per file so
/// that no copy is merged (the Swift index has a row for every copy, and ranking depends on the number of rows).
fn import(swift: &Connection, dir: &Path, home: &str) -> Imported {
    let (mut w, _) = Writer::open(
        dir,
        store::Config {
            fingerprint: FINGERPRINT.to_owned(),
            home: Some(home.to_owned()),
        },
    )
    .unwrap();
    let mut files: Vec<(i64, String, String, i64, f64, i64, i64)> = Vec::new();
    {
        let mut st = swift
            .prepare("SELECT id, path, kind, size, mtime, inode, device FROM files ORDER BY id")
            .unwrap();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            files.push((
                r.get(0).unwrap(),
                r.get(1).unwrap(),
                r.get(2).unwrap(),
                r.get(3).unwrap(),
                r.get(4).unwrap(),
                r.get(5).unwrap(),
                r.get(6).unwrap(),
            ));
        }
    }
    let seen: Vec<FileSeen> = files
        .iter()
        .map(|(_, path, kind, size, mtime, inode, device)| FileSeen {
            path: path.clone(),
            root: "/root".into(),
            size: *size as u64,
            mtime_ns: (*mtime * 1e9) as i64,
            device: *device as u64,
            inode: *inode as u64,
            kind: kind.clone(),
        })
        .collect();
    w.see_files(&seen).unwrap();

    // The files in the order the Swift engine wrote their stretches (a file's stretches are one run of ids).
    let mut order: Vec<(i64, i64)> = Vec::new();
    {
        let mut st = swift
            .prepare("SELECT file, MIN(id) FROM segments WHERE kind != 'name' GROUP BY file ORDER BY MIN(id)")
            .unwrap();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            order.push((r.get(0).unwrap(), r.get(1).unwrap()));
        }
    }
    let mut stretches = 0;
    let mut batch = Batch::default();
    let mut in_batch = 0;
    for (file_id, _) in order {
        let path = &files.iter().find(|f| f.0 == file_id).unwrap().1;
        let mut st = swift
            .prepare(
                "SELECT s.loc, s.loc_end, coalesce(fts.original, fts.body) FROM segments s JOIN fts ON fts.rowid = s.id
                 WHERE s.file = ?1 AND s.kind != 'name' ORDER BY s.id",
            )
            .unwrap();
        let mut rows = st.query([file_id]).unwrap();
        let mut list = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            list.push(NewStretch {
                owed: false,
                first_line: r.get::<_, Option<f64>>(0).unwrap().unwrap_or(0.0) as u32,
                last_line: r.get::<_, Option<f64>>(1).unwrap().unwrap_or(0.0) as u32,
                text: r.get(2).unwrap(),
                vector: None,
            });
        }
        if list.is_empty() {
            continue;
        }
        if in_batch + list.len() > store::MAX_BATCH_STRETCHES {
            w.commit(&std::mem::take(&mut batch)).unwrap();
            in_batch = 0;
        }
        let key = ContentKey {
            hash: {
                let mut h = [0u8; 32];
                h[..8].copy_from_slice(&(file_id as u64).to_le_bytes());
                h
            },
            variant: "code".into(),
        };
        stretches += list.len();
        in_batch += list.len();
        batch.contents.push(NewContent {
            key: key.clone(),
            title: None,
            stretches: list,
        });
        batch.files.push(FileOutcome {
            path: path.clone(),
            outcome: Outcome::Content(key),
        });
    }
    w.commit(&batch).unwrap();
    Imported {
        files: files.len(),
        stretches,
    }
}

fn run(swift_db: &str) {
    let scratch = tempdir().unwrap();
    let copy = scratch.path().join("swift.sqlite");
    std::fs::copy(swift_db, &copy).unwrap();
    for ext in ["-wal", "-shm"] {
        let from = format!("{swift_db}{ext}");
        if Path::new(&from).exists() {
            std::fs::copy(&from, scratch.path().join(format!("swift.sqlite{ext}"))).unwrap();
        }
    }
    let swift = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    let home = std::env::var("HOME").unwrap();
    let index = scratch.path().join("index");
    let imported = import(&swift, &index, &home);

    // The keyword index itself: same rowids, and `name`, `body` and `original` equal byte for byte.
    let mine = Connection::open_with_flags(
        index.join("engine.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let dump = |c: &Connection| -> Vec<(i64, String, String, Option<String>)> {
        let mut st = c
            .prepare("SELECT rowid, name, body, original FROM fts ORDER BY rowid")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let (theirs, ours) = (dump(&swift), dump(&mine));
    assert_eq!(theirs.len(), ours.len(), "rows in the keyword index");
    for (a, b) in theirs.iter().zip(&ours) {
        assert_eq!(a, b, "keyword row {} differs", a.0);
    }

    let mut reader = Reader::open(&index, FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    let (mut with_hits, mut total_hits) = (0, 0);
    for (n, text) in QUERIES.iter().enumerate() {
        for prefix_last in [false, true] {
            let Some(expression) = engine::query::fts_query(text, prefix_last) else {
                continue;
            };
            // The Swift engine's own statement (Searcher.search), on its own index.
            let mut st = swift
                .prepare(
                    "SELECT rowid, bm25(fts, 3.0, 1.0), snippet(fts, 1, '«', '»', '…', 12), original FROM fts
                     WHERE fts MATCH ?1 ORDER BY bm25(fts, 3.0, 1.0) LIMIT 1000",
                )
                .unwrap();
            let want: Vec<(i64, f64, Option<String>, Option<String>)> = st
                .query_map([&expression], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let got = snap.keyword_search(&expression, 1000).unwrap();
            assert_eq!(
                want.iter().map(|w| w.0).collect::<Vec<_>>(),
                got.iter().map(|g| g.rowid).collect::<Vec<_>>(),
                "query {n} \"{text}\" (prefix {prefix_last}): the order of rows differs"
            );
            for (w, g) in want.iter().zip(&got) {
                assert_eq!(
                    w.1.to_bits(),
                    g.score.to_bits(),
                    "query {n} \"{text}\": bm25 of row {}",
                    w.0
                );
                assert_eq!(
                    w.2, g.snippet,
                    "query {n} \"{text}\": snippet of row {}",
                    w.0
                );
                assert_eq!(
                    w.3, g.original,
                    "query {n} \"{text}\": original of row {}",
                    w.0
                );
            }
            if !got.is_empty() {
                with_hits += 1;
            }
            total_hits += got.len();
        }
    }
    eprintln!(
        "{}: {} files, {} stretches, {} keyword rows; {} of 60 query forms had hits ({} hits), every one in the same order with the same bm25",
        Path::new(swift_db).display(),
        imported.files,
        imported.stretches,
        ours.len(),
        with_hits,
        total_hits
    );
    assert!(
        with_hits >= 20,
        "too few queries found anything to be a test"
    );
}

#[test]
#[ignore = "needs an index built by the Swift engine: STORE_SWIFT_INDEX=<code.sqlite>[:<code.sqlite>]"]
fn keyword_search_matches_the_swift_engine_over_the_same_rows() {
    let list = std::env::var("STORE_SWIFT_INDEX")
        .expect("set STORE_SWIFT_INDEX to the code.sqlite the Swift engine built");
    for path in list.split(':') {
        run(path);
    }
}

/// The vector scan over copies of the Swift engine's own vectors ranks like the Swift engine's scan, and its statistics
/// match. Needs `STORE_SWIFT_INDEX` (the first path is used) and `STORE_SWIFT_SCAN`, the `vecscan` program built from the
/// scratch package in `.dev/difftest` (it loads the index the way `Searcher.reload` does and scores the way
/// `Searcher.score` does, with the same `Vectors.floats` and `Vectors.scores`).
#[test]
#[ignore = "needs a Swift index (STORE_SWIFT_INDEX) and the vecscan program (STORE_SWIFT_SCAN)"]
fn the_vector_scan_ranks_like_the_swift_engine() {
    use std::io::Write;
    let (Ok(list), Ok(scan)) = (
        std::env::var("STORE_SWIFT_INDEX"),
        std::env::var("STORE_SWIFT_SCAN"),
    ) else {
        panic!("set STORE_SWIFT_INDEX and STORE_SWIFT_SCAN");
    };
    let index = list.split(':').next().unwrap();
    let swift = Connection::open_with_flags(index, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();

    // Every stretch with a vector, in the id order Swift loads them in; one content and one file each.
    let dir = tempdir().unwrap();
    let (mut w, _) = Writer::open(dir.path(), config()).unwrap();
    let mut st = swift
        .prepare(
            "SELECT s.id, s.vec, coalesce((SELECT coalesce(original, body) FROM fts WHERE rowid = s.id), '')
             FROM segments s WHERE s.vec IS NOT NULL ORDER BY s.id",
        )
        .unwrap();
    let mut rows = st.query([]).unwrap();
    let mut vectors: Vec<Vec<f32>> = Vec::new();
    let (mut batch, mut paths) = (Batch::default(), Vec::new());
    let flush = |w: &mut Writer, batch: &mut Batch, paths: &mut Vec<String>| {
        let seen: Vec<FileSeen> = paths.iter().map(|p| seen(p, 1)).collect();
        w.see_files(&seen).unwrap();
        w.commit(batch).unwrap();
        *batch = Batch::default();
        paths.clear();
    };
    while let Some(r) = rows.next().unwrap() {
        let id: i64 = r.get(0).unwrap();
        let blob: Vec<u8> = r.get(1).unwrap();
        assert_eq!(blob.len(), store::ROW_BYTES, "segment {id}'s vector");
        let v: Vec<f32> = blob
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| half::f16::from_le_bytes(*b).to_f32())
            .collect();
        let path = format!("/swift/{id}.txt");
        let mut hash = [0u8; 32];
        hash[..8].copy_from_slice(&id.to_le_bytes());
        let key = ContentKey {
            hash,
            variant: "swift".into(),
        };
        batch.contents.push(NewContent {
            key: key.clone(),
            title: None,
            stretches: vec![NewStretch {
                owed: false,
                first_line: 0,
                last_line: 0,
                text: r.get(2).unwrap(),
                vector: Some(v.clone()),
            }],
        });
        batch.files.push(FileOutcome {
            path: path.clone(),
            outcome: Outcome::Content(key),
        });
        paths.push(path);
        vectors.push(v);
        if batch.contents.len() == 2000 {
            flush(&mut w, &mut batch, &mut paths);
        }
    }
    if !batch.contents.is_empty() {
        flush(&mut w, &mut batch, &mut paths);
    }
    drop(w);
    let n = vectors.len();
    assert!(n > 0, "the index has no vectors");

    // Twenty queries: ten stored vectors, ten of the kind a model makes (a mix of two, with a little noise), all
    // normalized like the Swift engine's.
    let mut rng = Rng(7);
    let mut queries: Vec<Vec<f32>> = Vec::new();
    for i in 0..20 {
        let a = &vectors[(i * 7919) % n];
        let mut q = a.clone();
        if i >= 10 {
            let b = &vectors[(i * 104_729 + 13) % n];
            for (j, x) in q.iter_mut().enumerate() {
                *x = 0.6 * *x
                    + 0.4 * b[j]
                    + 0.02 * ((rng.below(1_000_000) as f32 / 1_000_000.0) - 0.5);
            }
        }
        let norm = q.iter().map(|x| x * x).sum::<f32>().sqrt();
        q.iter_mut().for_each(|x| *x /= norm);
        queries.push(q);
    }
    let qfile = dir.path().join("queries.f32");
    let mut f = std::fs::File::create(&qfile).unwrap();
    for q in &queries {
        for x in q {
            f.write_all(&x.to_le_bytes()).unwrap();
        }
    }
    drop(f);
    const K: usize = 10;
    let out = std::process::Command::new(&scan)
        .args([index, qfile.to_str().unwrap(), &K.to_string()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "vecscan: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();

    let mut reader = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = reader.snapshot().unwrap();
    let (mut max_diff, mut max_stat, mut same_order, mut total) = (0f32, 0f64, 0, 0);
    let mut swift_hits: Vec<Vec<(usize, f32)>> = vec![Vec::new(); queries.len()];
    let mut swift_stats = vec![(0u64, 0f64, 0f64); queries.len()];
    for line in text.lines() {
        let p: Vec<&str> = line.split(' ').collect();
        let q: usize = p[1].parse().unwrap();
        match p[0] {
            "hit" => {
                swift_hits[q].push((p[3].parse().unwrap(), f32::from_bits(p[4].parse().unwrap())))
            }
            "stats" => {
                swift_stats[q] = (
                    p[2].parse().unwrap(),
                    f64::from_bits(p[3].parse().unwrap()),
                    f64::from_bits(p[4].parse().unwrap()),
                )
            }
            _ => panic!("unexpected line {line}"),
        }
    }
    for threads in [1, 4] {
        for (i, q) in queries.iter().enumerate() {
            let q: &[f32; store::DIM] = q.as_slice().try_into().unwrap();
            let near = snap.vectors().try_nearest(q, K, threads, None).unwrap();
            let ours: Vec<usize> = near.hits.iter().map(|h| h.row).collect();
            let theirs: Vec<usize> = swift_hits[i].iter().map(|h| h.0).collect();
            total += 1;
            if ours == theirs {
                same_order += 1;
            } else {
                eprintln!("query {i}: rust {ours:?} swift {theirs:?}");
            }
            for (a, b) in near.hits.iter().zip(&swift_hits[i]) {
                max_diff = max_diff.max((a.score - b.1).abs());
            }
            let (count, sum, sum_sq) = swift_stats[i];
            assert_eq!(near.stats.count, count, "query {i}: rows counted");
            max_stat = max_stat
                .max(((near.stats.sum - sum) / sum.abs().max(1e-12)).abs())
                .max(((near.stats.sum_sq - sum_sq) / sum_sq.abs().max(1e-12)).abs());
        }
    }
    eprintln!(
        "{index}: {n} vectors, 20 queries x 2 thread counts: {same_order} of {total} top-{K} lists in the same order as Swift's; \
         largest score difference {max_diff:e}; largest relative difference in sum or sum of squares {max_stat:e}"
    );
    assert_eq!(same_order, total, "the order of the top {K}");
    assert!(max_diff < 1e-5, "scores differ by {max_diff}");
    // The scores are 32-bit numbers, so their sums can't agree to more than about 1e-7: measured 9.1e-8 on 40 vectors and
    // 5.3e-8 on 1,184 (2026-12-11). It asked for 1e-9 at first; the owner agreed to 1e-6 the same day. The order above
    // must still be exactly the same.
    assert!(max_stat < 1e-6, "statistics differ by {max_stat}");
}
