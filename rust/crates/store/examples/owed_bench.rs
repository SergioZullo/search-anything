//! Measures what the meaning stage asks of the store when a great many stretches owe their vectors: the count of
//! contents still waiting (taken after every payment), `owes` (asked of a fresh file's content), `has_owed`, the list of
//! the next contents, and one payment. Run each part as its own process:
//!
//! ```text
//! cargo build --release -p store --example owed_bench
//! target/release/examples/owed_bench make    <folder> [contents] [stretches each]   # 30000 x 10 by default
//! target/release/examples/owed_bench measure <folder>
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::time::Instant;
use store::{
    Batch, Config, ContentKey, DIM, FileOutcome, FileSeen, NewContent, NewStretch, NewVectors,
    Outcome, Writer,
};

/// The store's queries, copied here to print their plans (the timings call the store itself). Keep them in step with
/// `db::OWING_CONTENTS`, `db::OWING_ROWS`, `Writer::owes` and `Writer::has_owed`.
const COUNT_SQL: &str = "SELECT COUNT(*) FROM (SELECT DISTINCT o.content AS content FROM owed o CROSS JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal AND s.vec_row IS NULL WHERE NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = o.content))";
const OWES_SQL: &str = "SELECT EXISTS(SELECT 1 FROM owed o CROSS JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal AND s.vec_row IS NULL WHERE NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = o.content) AND o.content = 1000)";
const HAS_OWED_SQL: &str = "SELECT EXISTS(SELECT 1 FROM owed o CROSS JOIN stretches s ON s.content = o.content AND s.ordinal = o.ordinal AND s.vec_row IS NULL WHERE NOT EXISTS (SELECT 1 FROM orphans r WHERE r.content = o.content))";

fn config() -> Config {
    Config {
        fingerprint: "bench-model/vectors1/cutter1".into(),
        home: Some("/Users/bench".into()),
    }
}

fn key(n: u64) -> ContentKey {
    let mut hash = [0u8; 32];
    for (i, c) in hash.chunks_mut(8).enumerate() {
        c.copy_from_slice(
            &(n.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .rotate_left(i as u32 * 13)
                ^ i as u64)
                .to_le_bytes(),
        );
    }
    ContentKey {
        hash,
        variant: "code".into(),
    }
}

fn make(dir: &Path, contents: u64, each: usize) {
    let (mut w, _) = Writer::open(dir, config()).unwrap();
    let started = Instant::now();
    let per_commit = 4000 / each.max(1);
    let mut n = 0u64;
    while n < contents {
        let mut batch = Batch::default();
        let mut seen = Vec::new();
        for _ in 0..per_commit {
            if n >= contents {
                break;
            }
            let path = format!("/Users/bench/src/d{}/f{n}.rs", n % 500);
            seen.push(FileSeen {
                path: path.clone(),
                root: "/Users/bench/src".into(),
                size: 4000,
                mtime_ns: n as i64,
                device: 1,
                inode: n,
                kind: "code".into(),
            });
            let k = key(n);
            batch.contents.push(NewContent {
                key: k.clone(),
                title: Some(path.clone()),
                stretches: (0..each)
                    .map(|i| NewStretch {
                        owed: true,
                        first_line: (i * 30 + 1) as u32,
                        last_line: (i * 30 + 30) as u32,
                        text: format!("fn routine_{n}_{i}(value) {{ compute_{i}(value_{n}) }}"),
                        vector: None,
                    })
                    .collect(),
            });
            batch.files.push(FileOutcome {
                path,
                outcome: Outcome::Content(k),
            });
            n += 1;
        }
        w.see_files(&seen).unwrap();
        w.commit(&batch).unwrap();
    }
    println!(
        "made {n} contents with {each} owed stretches each in {:.1} s; owed contents {}",
        started.elapsed().as_secs_f64(),
        w.owed_count().unwrap()
    );
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn plan(w: &Writer, label: &str, sql: &str) {
    println!("plan for {label}:");
    let mut stmt = w
        .connection()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for r in rows {
        println!("    {r}");
    }
}

fn measure(dir: &Path) {
    let (mut w, _) = Writer::open(dir, config()).unwrap();
    let ids: Vec<i64> = w
        .connection()
        .prepare("SELECT id FROM contents ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let first = ids[0];
    let last = ids[ids.len() - 1];
    let middle = ids[ids.len() / 2];
    println!("contents {}", ids.len());
    plan(&w, "owed_count", COUNT_SQL);
    plan(&w, "owes", OWES_SQL);
    plan(&w, "has_owed", HAS_OWED_SQL);

    let t = Instant::now();
    let n = w.owed_count().unwrap();
    println!("owed_count: {:.2} ms ({n} contents)", ms(t));
    let t = Instant::now();
    let h = w.has_owed().unwrap();
    println!("has_owed: {:.2} ms ({h})", ms(t));
    for (label, id) in [("first", first), ("middle", middle), ("last", last)] {
        let t = Instant::now();
        let o = w.owes(id).unwrap();
        println!("owes({label}): {:.2} ms ({o})", ms(t));
    }
    let t = Instant::now();
    let list = w.owed_contents(64, 1024).unwrap();
    println!(
        "owed_contents(64, 1024): {:.2} ms ({} contents)",
        ms(t),
        list.len()
    );

    // One payment of about a thousand stretches, and the count that follows it, as the meaning stage does.
    for round in 0..3 {
        let list = w.owed_contents(100, 1024).unwrap();
        let pay: Vec<NewVectors> = list
            .iter()
            .map(|o| NewVectors {
                content: o.content,
                vectors: o
                    .stretches
                    .iter()
                    .map(|s| {
                        let mut v = vec![0f32; DIM];
                        v[(s.id as usize) % DIM] = 1.0;
                        (s.id, v)
                    })
                    .collect(),
            })
            .collect();
        let stretches: usize = pay.iter().map(|p| p.vectors.len()).sum();
        let t = Instant::now();
        w.commit_vectors(&pay).unwrap();
        let commit = ms(t);
        let t = Instant::now();
        let waiting = w.owed_count().unwrap();
        println!(
            "payment {round}: commit_vectors of {stretches} stretches {commit:.1} ms, then the waiting count {:.2} ms (waiting {waiting})",
            ms(t)
        );
    }
    late(&mut w, &ids);
}

/// Late in a first index: nearly everything is paid, so `owed` is small and `stretches` is large.
fn late(w: &mut Writer, ids: &[i64]) {
    let keep = ids[400];
    w.connection()
        .execute_batch(&format!(
            "UPDATE stretches SET vec_row = id WHERE content > {keep} AND vec_row IS NULL; DELETE FROM owed WHERE content > {keep};"
        ))
        .unwrap();
    println!(
        "late: {} contents owe, {} stretches in all",
        w.owed_count().unwrap(),
        w.counts().unwrap().stretches
    );
    plan(w, "has_owed (late)", HAS_OWED_SQL);
    let t = Instant::now();
    let h = w.has_owed().unwrap();
    println!("has_owed (late): {:.2} ms ({h})", ms(t));
    let t = Instant::now();
    let o = w.owes(ids[ids.len() - 1]).unwrap();
    println!("owes(a paid content) (late): {:.2} ms ({o})", ms(t));
    let t = Instant::now();
    let n = w.owed_count().unwrap();
    println!("owed_count (late): {:.2} ms ({n})", ms(t));
    let t = Instant::now();
    let l = w.owed_contents(64, 1024).unwrap();
    println!(
        "owed_contents(64, 1024) (late): {:.2} ms ({})",
        ms(t),
        l.len()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(&args[2]);
    match args[1].as_str() {
        "make" => make(
            &dir,
            args.get(3).map_or(30_000, |s| s.parse().unwrap()),
            args.get(4).map_or(10, |s| s.parse().unwrap()),
        ),
        "measure" => measure(&dir),
        _ => eprintln!("make | measure"),
    }
}
