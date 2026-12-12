//! Measures the store on synthetic data. Run each part as its own process, so the footprint of the writer and of the
//! reader are measured apart (`/usr/bin/time -l` reports "peak memory footprint"; mapped pages that were only read are
//! not in it):
//!
//! ```text
//! cargo build --release -p store --example bench
//! /usr/bin/time -l target/release/examples/bench write  <folder> 300000 [stretches per commit]
//! /usr/bin/time -l target/release/examples/bench read   <folder>
//! /usr/bin/time -l target/release/examples/bench compact <folder>
//! target/release/examples/bench sync <folder>        # what one vector-file sync costs, by batch size
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::time::Instant;
use store::{
    Batch, Config, ContentKey, DIM, FileOutcome, FileSeen, NewContent, NewStretch, Outcome, Reader,
    Writer,
};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

fn config() -> Config {
    Config {
        fingerprint: "bench-model/vectors1/cutter1".into(),
        home: Some("/Users/bench".into()),
    }
}

fn vector(rng: &mut Rng) -> Vec<f32> {
    let mut v: Vec<f32> = (0..DIM).map(|_| rng.unit()).collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut().for_each(|x| *x /= norm);
    v
}

/// About 1,200 characters of words drawn from a vocabulary of 20,000 with a few very common ones, as code is.
fn text(rng: &mut Rng) -> String {
    let mut s = String::with_capacity(1300);
    while s.len() < 1200 {
        let u = (rng.next() >> 11) as f64 / (1u64 << 53) as f64;
        let word = (20_000.0 * u * u * u) as u64;
        s.push('w');
        s.push_str(&word.to_string());
        s.push(if rng.next().is_multiple_of(9) {
            '\n'
        } else {
            ' '
        });
    }
    s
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

fn write(dir: &Path, total: usize, per_commit: usize) {
    let (mut w, _) = Writer::open(dir, config()).unwrap();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let started = Instant::now();
    let (mut stretches, mut n, mut commits) = (0usize, 0u64, 0usize);
    let mut commit_time = 0.0;
    while stretches < total {
        let mut batch = Batch::default();
        let mut paths = Vec::new();
        let mut in_batch = 0;
        while in_batch < per_commit && stretches + in_batch < total {
            let count = (1 + (rng.next() % 23) as usize)
                .min(total - stretches - in_batch)
                .min(per_commit - in_batch)
                .max(1);
            let path = format!("/Users/bench/src/d{}/f{n}.rs", n % 500);
            paths.push(FileSeen {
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
                stretches: (0..count)
                    .map(|i| NewStretch {
                        owed: false,
                        first_line: (i * 30 + 1) as u32,
                        last_line: (i * 30 + 30) as u32,
                        text: text(&mut rng),
                        vector: Some(vector(&mut rng)),
                    })
                    .collect(),
            });
            batch.files.push(FileOutcome {
                path,
                outcome: Outcome::Content(k),
            });
            in_batch += count;
            n += 1;
        }
        w.see_files(&paths).unwrap();
        let t = Instant::now();
        w.commit(&batch).unwrap();
        commit_time += t.elapsed().as_secs_f64();
        stretches += in_batch;
        commits += 1;
    }
    let seconds = started.elapsed().as_secs_f64();
    let c = w.counts().unwrap();
    drop(w);
    println!(
        "wrote {stretches} stretches in {} files, {commits} commits of up to {per_commit}: {seconds:.1} s in all, {commit_time:.1} s inside commit (the rest is making the data); {:.0} stretches/s through commit",
        c.contents,
        stretches as f64 / commit_time
    );
    sizes(dir);
}

fn sizes(dir: &Path) {
    let mut total = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let len = e.metadata().unwrap().len();
        if e.file_type().unwrap().is_file() {
            println!("  {:>12} bytes  {}", len, e.file_name().to_string_lossy());
            total += len;
        }
    }
    println!("  {total:>12} bytes  in all ({:.0} MB)", total as f64 / 1e6);
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn read(dir: &Path) {
    let mut reader = Reader::open(dir, "bench-model/vectors1/cutter1").unwrap();
    let t = Instant::now();
    let snap = reader.snapshot().unwrap();
    println!(
        "snapshot: {:.1} ms ({} rows)",
        t.elapsed().as_secs_f64() * 1e3,
        snap.vectors().rows()
    );
    let mut rng = Rng(77);
    let mut q = [0f32; DIM];
    q.copy_from_slice(&vector(&mut rng));
    for threads in [1usize, 4, 4, 1] {
        let mut times = Vec::new();
        let mut first = None;
        for _ in 0..15 {
            let t = Instant::now();
            let found = snap.vectors().nearest(&q, 200, threads, None).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1e3;
            first.get_or_insert(ms);
            times.push(ms);
            assert_eq!(found.hits.len(), 200);
        }
        println!(
            "nearest k=200, {threads} thread(s): first {:.1} ms, median of 15 {:.1} ms, best {:.1} ms",
            first.unwrap(),
            median(times.clone()),
            times.iter().copied().fold(f64::MAX, f64::min)
        );
    }
    // Row to stretch for the hits, as a search does.
    let found = snap.vectors().nearest(&q, 200, 4, None).unwrap();
    let t = Instant::now();
    for h in &found.hits {
        snap.stretch_of_row(h.row).unwrap().unwrap();
    }
    println!(
        "row to stretch for 200 hits: {:.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );
    for query in [
        "\"w1\"",
        "\"w5\" OR \"w17\"",
        "\"w4000\" OR \"w9\" OR \"w300\"",
        "\"w19999\"",
        "w12*",
    ] {
        let mut times = Vec::new();
        let mut hits = 0;
        for _ in 0..9 {
            let t = Instant::now();
            hits = snap.keyword_search(query, 1000).unwrap().len();
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        println!(
            "keyword {query:<32} {hits:>5} hits: median {:.1} ms (first {:.1} ms)",
            median(times.clone()),
            times[0]
        );
    }
    let t = Instant::now();
    let c = snap.counts().unwrap();
    println!(
        "counts for a status line: {:.1} ms ({} stretches, {} files)",
        t.elapsed().as_secs_f64() * 1e3,
        c.stretches,
        c.files.iter().map(|f| f.2).sum::<u64>()
    );
}

fn compact(dir: &Path) {
    let (mut w, _) = Writer::open(dir, config()).unwrap();
    // Take out every third file.
    let gone: Vec<String> = (0..20_000u64)
        .filter(|n| n % 3 == 0)
        .map(|n| format!("/Users/bench/src/d{}/f{n}.rs", n % 500))
        .collect();
    let t = Instant::now();
    let n = w.mark_gone(&gone).unwrap();
    println!("removed {n} files: {:.1} s", t.elapsed().as_secs_f64());
    let t = Instant::now();
    let mut contents = 0;
    loop {
        let p = w.purge_unreferenced(100).unwrap();
        if p.contents == 0 {
            break;
        }
        contents += p.contents;
    }
    println!(
        "purged {contents} contents in steps of 100: {:.1} s; dead share {:.2}",
        t.elapsed().as_secs_f64(),
        w.dead_share().unwrap()
    );
    let t = Instant::now();
    let r = w.compact().unwrap();
    println!(
        "compacted {} -> {} rows: {:.1} s",
        r.rows_before,
        r.rows_after,
        t.elapsed().as_secs_f64()
    );
    drop(w);
    sizes(dir);
}

fn sync(dir: &Path) {
    let (mut w, _) = Writer::open(dir, config()).unwrap();
    let mut rng = Rng(5);
    let mut n = 1_000_000u64;
    for batch_size in [16usize, 64, 256, 1024, 4096] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let k = key(n);
            let path = format!("/Users/bench/sync/f{n}.rs");
            n += 1;
            w.see_files(&[FileSeen {
                path: path.clone(),
                root: "/Users/bench/sync".into(),
                size: 1,
                mtime_ns: 1,
                device: 1,
                inode: n,
                kind: "code".into(),
            }])
            .unwrap();
            let batch = Batch {
                contents: vec![NewContent {
                    key: k.clone(),
                    title: None,
                    stretches: (0..batch_size)
                        .map(|_| NewStretch {
                            owed: false,
                            first_line: 1,
                            last_line: 30,
                            text: text(&mut rng),
                            vector: Some(vector(&mut rng)),
                        })
                        .collect(),
                }],
                files: vec![FileOutcome {
                    path,
                    outcome: Outcome::Content(k),
                }],
            };
            let t = Instant::now();
            w.commit(&batch).unwrap();
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        println!(
            "commit of {batch_size:>5} stretches: median {:.1} ms ({:.2} ms per stretch)",
            median(times.clone()),
            median(times) / batch_size as f64
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(args.get(2).expect("folder"));
    match args.get(1).map(String::as_str) {
        Some("write") => write(
            dir,
            args.get(3).and_then(|s| s.parse().ok()).unwrap_or(300_000),
            args.get(4).and_then(|s| s.parse().ok()).unwrap_or(512),
        ),
        Some("read") => read(dir),
        Some("compact") => compact(dir),
        Some("sync") => sync(dir),
        _ => eprintln!("usage: bench write|read|compact|sync <folder> [stretches] [per commit]"),
    }
}
