//! Parity of the stretch cutter with the Swift engine, on an index it built (DECISIONS #8, "B").
//!
//! ```text
//! cargo run --release -p engine --example parity -- <code.sqlite>
//! ```
//!
//! Opens the index read-only. For every file with state `done` it reads the file from disk, cuts it as `cut::read`
//! does, and compares with the file's `lines` or `cells` segments (`loc`, `loc_end`, `excerpt`) and their keyword rows
//! (`fts_content`: name, normalized body, original), plus the `lines`, `cells` and `repo` the file's `info` holds. A file
//! whose size or modification time is not what the index recorded is skipped and counted. Nothing from the files is
//! printed: only counts, and for the first mismatches the file's number, the stretch's first line and what differed.

use engine::{cut, text};
use rusqlite::{Connection, OpenFlags};
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

struct Row {
    kind: String,
    loc: Option<f64>,
    loc_end: Option<f64>,
    excerpt: Option<String>,
    name: Option<String>,
    body: Option<String>,
    original: Option<String>,
}

fn run(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let home = std::env::var("HOME")?;
    let options = cut::Options::default();
    let mut files = db.prepare(
        "SELECT id, path, size, mtime, info FROM files WHERE state = 'done' ORDER BY id",
    )?;
    let mut rows_of = db.prepare(
        "SELECT s.kind, s.loc, s.loc_end, s.excerpt, f.c0, f.c1, f.c2 FROM segments s \
         LEFT JOIN fts_content f ON f.id = s.id WHERE s.file = ?1 AND s.kind != 'name' ORDER BY s.id",
    )?;
    let (mut seen, mut compared_files, mut stretches, mut mismatches) =
        (0usize, 0usize, 0usize, 0usize);
    let (mut skipped_changed, mut skipped_missing) = (0usize, 0usize);
    let mut cutting = Duration::ZERO;
    let mut details: Vec<String> = Vec::new();
    let note = |mismatches: &mut usize, details: &mut Vec<String>, what: String| {
        *mismatches += 1;
        if details.len() < 12 {
            details.push(what);
        }
    };
    let mut cursor = files.query([])?;
    while let Some(file) = cursor.next()? {
        let (id, file_path): (i64, String) = (file.get(0)?, file.get(1)?);
        let (size, mtime): (i64, f64) = (file.get(2)?, file.get(3)?);
        let info: Option<String> = file.get(4)?;
        seen += 1;
        let Ok(meta) = std::fs::metadata(&file_path) else {
            skipped_missing += 1;
            continue;
        };
        let disk_mtime = meta.mtime() as f64 + meta.mtime_nsec() as f64 / 1e9;
        if meta.len() as i64 != size || disk_mtime != mtime {
            skipped_changed += 1;
            continue;
        }
        let data = std::fs::read(&file_path)?;
        let started = Instant::now();
        let result = cut::read(&file_path, &data, &options, &home);
        cutting += started.elapsed();
        compared_files += 1;
        let ours = match result {
            Ok(file) => file,
            Err(e) => {
                note(
                    &mut mismatches,
                    &mut details,
                    format!(
                        "file #{seen}: Swift read it, Rust leaves it out ({} chars of reason)",
                        e.to_string().len()
                    ),
                );
                continue;
            }
        };
        let mut theirs: Vec<Row> = Vec::new();
        let mut rows = rows_of.query([id])?;
        while let Some(r) = rows.next()? {
            theirs.push(Row {
                kind: r.get(0)?,
                loc: r.get(1)?,
                loc_end: r.get(2)?,
                excerpt: r.get(3)?,
                name: r.get(4)?,
                body: r.get(5)?,
                original: r.get(6)?,
            });
        }
        if theirs.len() != ours.pieces.len() {
            note(
                &mut mismatches,
                &mut details,
                format!(
                    "file #{seen}: {} stretches in the index, {} cut",
                    theirs.len(),
                    ours.pieces.len()
                ),
            );
        }
        let want_kind = if ours.cells.is_some() {
            "cells"
        } else {
            "lines"
        };
        for (piece, row) in ours.pieces.iter().zip(&theirs) {
            stretches += 1;
            let mut wrong: Vec<&str> = Vec::new();
            if row.kind != want_kind {
                wrong.push("kind");
            }
            if row.loc != Some(piece.first as f64) {
                wrong.push("loc");
            }
            if row.loc_end != Some(piece.last as f64) {
                wrong.push("loc_end");
            }
            if row.excerpt.as_deref() != Some(cut::summary(&piece.text).as_str()) {
                wrong.push("excerpt");
            }
            if row.name.as_deref() != Some("") {
                wrong.push("name");
            }
            let normalized = text::normalized(&piece.text);
            if row.body.as_deref() != Some(normalized.as_str()) {
                wrong.push("body");
            }
            let original = if normalized == piece.text {
                None
            } else {
                Some(piece.text.as_str())
            };
            if row.original.as_deref() != original {
                wrong.push("original");
            }
            if !wrong.is_empty() {
                note(
                    &mut mismatches,
                    &mut details,
                    format!(
                        "file #{seen}: stretch at line {}: {}",
                        piece.first,
                        wrong.join(", ")
                    ),
                );
            }
        }
        // What the file's info says about it.
        let parsed: Option<serde_json::Value> =
            info.as_deref().and_then(|j| serde_json::from_str(j).ok());
        let field = |k: &str| {
            parsed
                .as_ref()
                .and_then(|v| v.get(k))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        };
        stretches += 1;
        if field("lines") != Some(ours.lines.to_string()) {
            note(
                &mut mismatches,
                &mut details,
                format!(
                    "file #{seen}: lines count {:?} in the index, {} counted",
                    field("lines"),
                    ours.lines
                ),
            );
        }
        if field("cells") != ours.cells.map(|c| c.to_string()) {
            note(
                &mut mismatches,
                &mut details,
                format!("file #{seen}: cells count differs"),
            );
        }
        if field("repo") != ours.repo {
            note(
                &mut mismatches,
                &mut details,
                format!("file #{seen}: repo differs"),
            );
        }
    }
    println!("files done in the index: {seen}");
    println!("files compared: {compared_files}");
    println!("skipped, changed since indexing: {skipped_changed}");
    println!("skipped, missing: {skipped_missing}");
    println!("stretches compared (with one info check per file): {stretches}");
    println!("mismatches: {mismatches}");
    for d in &details {
        println!("  {d}");
    }
    println!(
        "time to read and cut the compared files, one thread: {:.3} s",
        cutting.as_secs_f64()
    );
    if mismatches > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: parity <code.sqlite>");
        std::process::exit(2);
    };
    if let Err(e) = run(&path) {
        eprintln!("parity: {e}");
        std::process::exit(2);
    }
}
