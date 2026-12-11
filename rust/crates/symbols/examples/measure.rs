//! Measures the store on real code, reading only. Prints numbers, never a name, a path or a line of code.
//!
//! ```text
//! cargo build --release -p symbols --example measure
//! /usr/sbin/taskpolicy -c utility /usr/bin/time -l target/release/examples/measure all <scratch folder> [source folder]
//! /usr/sbin/taskpolicy -c utility target/release/examples/measure worst [source folder]
//! ```
//!
//! * `all`: crawls the source folder (default `~/Source`) as the app would, then on one thread, for every C#, TypeScript,
//!   JavaScript, Python and Rust file the crawl keeps: reads it, hashes it, asks `needs`, outlines it and `put`s it in
//!   batches. Then reports the time, the size of `symbols.sqlite`, and what searches, `symbol_at`, `collect` and opening
//!   again cost. Run under `/usr/bin/time -l` for the footprint of the whole.
//! * `worst`: finds the largest files (by size, then by outline time among the largest hundred) and outlines each one
//!   alone in a process of its own under `/usr/bin/time -l`, the bytes passed through a pipe so they are written
//!   nowhere. It prints the peak of each, and the peak of a process that outlines a tiny text, as a baseline.
//! * `gen <folder> <megabytes>` makes a file of made-up outlines of about that size (no real code), and `open <folder>`
//!   times opening it for writing and for reading, as a clean stop leaves it.
//! * `outline-stdin <language>` is that child.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use outline::{Incomplete, Language, Limits, outline};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use symbols::{Config, ContentKey, Put, Writer};

const OUTLINE_VERSION: u32 = 1;
const BATCH_FILES: usize = 64;

fn kept_files(source: &Path) -> (Vec<(PathBuf, u64, Language)>, Duration) {
    let started = Instant::now();
    let mut config = crawl::Config::default();
    config.code.push(crawl::CodeFolder::new(source));
    config.limits.threads = 1;
    let plan = crawl::Plan::new(&config);
    let crawl = plan.crawl(&AtomicBool::new(false));
    let mut files = Vec::new();
    for f in crawl.files().iter() {
        let Some(name) = f.path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(language) = Language::of(name) {
            files.push((f.path.to_owned(), f.size, language));
        }
    }
    (files, started.elapsed())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

fn dir_size(dir: &Path, prefix: &str) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

fn all(scratch: &Path, source: &Path) {
    let (files, crawl_time) = kept_files(source);
    let total_bytes: u64 = files.iter().map(|f| f.1).sum();
    println!(
        "files kept in the five languages: {}  ({} bytes)  crawl {:.1} s",
        files.len(),
        total_bytes,
        crawl_time.as_secs_f64()
    );
    let _ = std::fs::remove_dir_all(scratch);
    let (mut w, _) = Writer::open(
        scratch,
        Config {
            outline_version: OUTLINE_VERSION,
        },
    )
    .unwrap();
    let limits = Limits::default();
    let (mut t_read, mut t_needs, mut t_outline, mut t_put) = (
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
    );
    let (mut unreadable, mut not_utf8, mut already, mut outlined, mut symbols_total) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut stored, mut retry, mut gave_up, mut cancelled) = (0u64, 0u64, 0u64, 0u64);
    let mut by_why = [0u64; 8];
    let mut times_us: Vec<u64> = Vec::new();
    let mut slowest = (Duration::ZERO, 0u64);
    let mut batch_peak_symbols = 0usize;
    let mut all_keys: Vec<ContentKey> = Vec::new();
    let started = Instant::now();
    for chunk in files.chunks(BATCH_FILES) {
        let t = Instant::now();
        let mut read: Vec<(ContentKey, String, Language)> = Vec::new();
        for (path, _, language) in chunk {
            let bytes = match std::fs::read(path) {
                Ok(b) => b,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            let Ok(text) = String::from_utf8(bytes) else {
                not_utf8 += 1;
                continue;
            };
            let key = ContentKey {
                hash: *blake3::hash(text.as_bytes()).as_bytes(),
                variant: language.name().to_owned(),
            };
            read.push((key, text, *language));
        }
        t_read += t.elapsed();
        // The same bytes twice in a chunk are one content.
        read.sort_by(|a, b| a.0.hash.cmp(&b.0.hash).then(a.0.variant.cmp(&b.0.variant)));
        read.dedup_by(|a, b| a.0 == b.0);
        let keys: Vec<ContentKey> = read.iter().map(|r| r.0.clone()).collect();
        let t = Instant::now();
        let wanted = w.needs(&keys).unwrap();
        t_needs += t.elapsed();
        already += (keys.len() - wanted.len()) as u64;
        all_keys.extend(keys);
        let mut made: Vec<(ContentKey, outline::Outline)> = Vec::new();
        for &i in &wanted {
            let (key, text, language) = &read[i];
            let t = Instant::now();
            let o = outline(*language, text, &limits, None);
            let took = t.elapsed();
            t_outline += took;
            times_us.push(took.as_micros() as u64);
            if took > slowest.0 {
                slowest = (took, text.len() as u64);
            }
            outlined += 1;
            symbols_total += o.symbols.len() as u64;
            let why = o.why.map_or(0, |w| 1 + w as usize % 7);
            by_why[why.min(7)] += 1;
            made.push((key.clone(), o));
        }
        batch_peak_symbols = batch_peak_symbols.max(made.iter().map(|m| m.1.symbols.len()).sum());
        let items: Vec<(&ContentKey, &outline::Outline)> =
            made.iter().map(|(k, o)| (k, o)).collect();
        let t = Instant::now();
        for result in w.put(&items).unwrap() {
            match result {
                Put::Stored => stored += 1,
                Put::Retry { .. } => retry += 1,
                Put::GaveUp { .. } => gave_up += 1,
                Put::Cancelled => cancelled += 1,
            }
        }
        t_put += t.elapsed();
    }
    let total = started.elapsed();
    println!(
        "total {:.1} s: read+hash {:.1} s, needs {:.1} s, outline {:.1} s, put {:.1} s",
        total.as_secs_f64(),
        t_read.as_secs_f64(),
        t_needs.as_secs_f64(),
        t_outline.as_secs_f64(),
        t_put.as_secs_f64()
    );
    println!(
        "unreadable {unreadable}, not utf-8 {not_utf8}, same bytes as one already stored {already}, outlined {outlined}, symbols {symbols_total}"
    );
    println!(
        "put: stored {stored}, retry {retry}, gave up {gave_up}, cancelled {cancelled}; largest batch {batch_peak_symbols} symbols"
    );
    times_us.sort_unstable();
    println!(
        "outline time per file: median {} us, p99 {} us, max {:.1} ms (a file of {} bytes)",
        percentile(&times_us, 0.5),
        percentile(&times_us, 0.99),
        ms(slowest.0),
        slowest.1
    );
    let _ = Incomplete::TextTooLong;
    let stats = w.stats().unwrap();
    println!("stats: {stats:?}");
    drop(w);
    println!(
        "symbols.sqlite {} bytes, -wal {} bytes (after a close)",
        dir_size(scratch, "symbols.sqlite") - dir_size(scratch, "symbols.sqlite-"),
        dir_size(scratch, "symbols.sqlite-wal")
    );

    // Opening again: the writer checks the whole file once.
    let t = Instant::now();
    let (mut w, report) = Writer::open(
        scratch,
        Config {
            outline_version: OUTLINE_VERSION,
        },
    )
    .unwrap();
    println!(
        "Writer::open of that file (quick_check included): {:.0} ms (set aside: {})",
        ms(t.elapsed()),
        report.set_aside.is_some()
    );
    // needs over everything.
    let t = Instant::now();
    let mut missing = 0;
    for chunk in all_keys.chunks(symbols::MAX_NEEDS_KEYS) {
        missing += w.needs(chunk).unwrap().len();
    }
    println!(
        "needs over {} keys: {:.0} ms, {missing} wanted",
        all_keys.len(),
        ms(t.elapsed())
    );
    // Searches of ordinary words and names.
    let queries: &[&[&str]] = &[
        &["get"],
        &["async", "task"],
        &["parse"],
        &["handle", "request"],
        &["config"],
        &["OrderService"],
        &["cancel", "order"],
        &["__init__"],
        &["render", "component"],
        &["serialize", "json", "options"],
    ];
    let mut times: Vec<f64> = Vec::new();
    let mut hits = 0;
    for q in queries {
        let t = Instant::now();
        hits += w.search(q, 20).unwrap().hits.len();
        times.push(ms(t.elapsed()));
    }
    times.sort_by(f64::total_cmp);
    println!(
        "search of {} queries ({hits} hits in all): median {:.1} ms, slowest {:.1} ms",
        queries.len(),
        times[times.len() / 2],
        times[times.len() - 1]
    );
    let t = Instant::now();
    let mut found = 0;
    for key in all_keys.iter().step_by(all_keys.len().max(200) / 200) {
        for line in [1, 50, 300] {
            found += usize::from(w.symbol_at(key, line).unwrap().is_some());
        }
    }
    println!(
        "symbol_at: 600 calls {:.1} ms, {found} found",
        ms(t.elapsed())
    );
    let t = Instant::now();
    let report = w.collect(all_keys.iter()).unwrap();
    println!(
        "collect keeping everything: {:.0} ms, removed {} outlines",
        ms(t.elapsed()),
        report.outlines
    );
    let before = w.stats().unwrap().file_bytes;
    let t = Instant::now();
    let report = w.collect(all_keys.iter().step_by(2)).unwrap();
    println!(
        "collect keeping every second one: {:.0} ms, removed {} outlines, file {} -> {} bytes",
        ms(t.elapsed()),
        report.outlines,
        before,
        w.stats().unwrap().file_bytes
    );
}

/// Made-up outlines: names and docs from a small vocabulary, so the keyword index grows as it does with code.
fn make_file(folder: &Path, megabytes: u64) {
    let _ = std::fs::remove_dir_all(folder);
    let (mut w, _) = Writer::open(
        folder,
        Config {
            outline_version: OUTLINE_VERSION,
        },
    )
    .unwrap();
    let vocabulary: Vec<String> = (0..4000).map(|i| format!("word{}{}", i % 97, i)).collect();
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let mut n = 0u64;
    while w.stats().unwrap().file_bytes < megabytes * 1_000_000 {
        let mut made: Vec<(ContentKey, outline::Outline)> = Vec::new();
        for _ in 0..64 {
            n += 1;
            let mut o = outline::Outline {
                complete: true,
                lines: 400,
                ..Default::default()
            };
            for i in 0..8u32 {
                let pick = |r: u64| vocabulary[(r % 4000) as usize].clone();
                let name = format!("{}{}", pick(next()), pick(next()));
                o.symbols.push(outline::Symbol {
                    kind: outline::Kind::Method,
                    qualified_name: format!("Ns.Type.{name}"),
                    name,
                    parent: None,
                    signature: format!("void M({} a, {} b)", pick(next()), pick(next())),
                    bases: vec![],
                    attributes: vec![pick(next())],
                    modifiers: vec!["public".into()],
                    doc: (0..12).map(|_| pick(next())).collect::<Vec<_>>().join(" "),
                    first_line: 10 * i + 1,
                    last_line: 10 * i + 9,
                    body_first_line: None,
                });
            }
            let mut hash = [0u8; 32];
            hash[..8].copy_from_slice(&n.to_le_bytes());
            made.push((
                ContentKey {
                    hash,
                    variant: "C#".into(),
                },
                o,
            ));
        }
        let items: Vec<(&ContentKey, &outline::Outline)> =
            made.iter().map(|(k, o)| (k, o)).collect();
        w.put(&items).unwrap();
    }
    println!(
        "made {} outlines, {} bytes",
        n,
        w.stats().unwrap().file_bytes
    );
}

fn open_times(folder: &Path) {
    for round in 0..3 {
        let t = Instant::now();
        let (w, report) = Writer::open(
            folder,
            Config {
                outline_version: OUTLINE_VERSION,
            },
        )
        .unwrap();
        println!(
            "Writer::open #{round}: {:.0} ms (set aside: {})",
            ms(t.elapsed()),
            report.set_aside.is_some()
        );
        drop(w);
        let t = Instant::now();
        let r = symbols::Reader::open(
            folder,
            Config {
                outline_version: OUTLINE_VERSION,
            },
        )
        .unwrap();
        println!("Reader::open #{round}: {:.1} ms", ms(t.elapsed()));
        drop(r);
    }
}

fn child(language: &str) {
    let language = match language {
        "C#" => Language::CSharp,
        "TypeScript" => Language::TypeScript,
        "TSX" => Language::Tsx,
        "JavaScript" => Language::JavaScript,
        "JSX" => Language::Jsx,
        "Python" => Language::Python,
        _ => Language::Rust,
    };
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let t = Instant::now();
    let o = outline(language, &text, &Limits::default(), None);
    println!("{} {} {:.1}", text.len(), o.symbols.len(), ms(t.elapsed()));
}

/// Runs the child under `/usr/bin/time -l` and returns (the child's own line, peak memory footprint, max resident set).
fn run_child(language: &str, input: &[u8]) -> (String, String, String) {
    let exe = std::env::current_exe().unwrap();
    let mut c = Command::new("/usr/bin/time")
        .arg("-l")
        .arg(exe)
        .args(["outline-stdin", language])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(input).unwrap();
    let out = c.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let pick = |label: &str| -> String {
        err.lines()
            .find(|l| l.contains(label))
            .map(|l| l.split_whitespace().next().unwrap_or("?").to_owned())
            .unwrap_or_else(|| "?".into())
    };
    (
        String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        pick("peak memory footprint"),
        pick("maximum resident set size"),
    )
}

fn worst(source: &Path) {
    let (mut files, _) = kept_files(source);
    files.sort_by_key(|f| std::cmp::Reverse(f.1));
    files.truncate(100);
    let limits = Limits::default();
    let mut slowest: Option<(Duration, usize)> = None;
    for (i, (path, _, language)) in files.iter().enumerate() {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let t = Instant::now();
        let _ = outline(*language, &text, &limits, None);
        let took = t.elapsed();
        if slowest.is_none_or(|s| took > s.0) {
            slowest = Some((took, i));
        }
    }
    let (base_line, base_footprint, base_rss) = run_child("Rust", b"fn a() {}\n");
    println!(
        "baseline (a process outlining one line): footprint {base_footprint} bytes, resident {base_rss} bytes  [{base_line}]"
    );
    let largest = files
        .iter()
        .position(|f| std::fs::read(&f.0).is_ok_and(|b| std::str::from_utf8(&b).is_ok()))
        .unwrap();
    for (label, i) in [
        ("largest by size", largest),
        ("slowest of the 100 largest", slowest.unwrap().1),
    ] {
        let (path, _, language) = &files[i];
        let bytes = std::fs::read(path).unwrap();
        let (line, footprint, rss) = run_child(language.name(), &bytes);
        println!(
            "{label}: [bytes symbols ms] {line}; footprint {footprint} bytes, resident {rss} bytes"
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let home = std::env::var("HOME").unwrap();
    let default_source = PathBuf::from(home).join("Source");
    match args.get(1).map(String::as_str) {
        Some("all") => all(
            Path::new(&args[2]),
            args.get(3).map_or(default_source.as_path(), Path::new),
        ),
        Some("worst") => worst(args.get(2).map_or(default_source.as_path(), Path::new)),
        Some("gen") => make_file(Path::new(&args[2]), args[3].parse().unwrap()),
        Some("open") => open_times(Path::new(&args[2])),
        Some("outline-stdin") => child(&args[2]),
        _ => eprintln!("measure all <scratch folder> [source] | worst [source]"),
    }
}
