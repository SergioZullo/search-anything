//! Basic mode (DECISIONS 17): the engine started with no encoder (the models folder has none, which is how the shell runs it
//! with the search model switched off). It writes the words of every file it owns and leaves the vectors owed, says so with
//! `waiting` for the model and ends normally; the files of the types it doesn't own are counted as left out; and the searcher
//! answers by words, saying its encoder is unavailable. None of it is an error.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

const ENGINE: &str = env!("CARGO_BIN_EXE_search-anything-engine");

fn events(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// A folder with one text file, one note and one picture (a type the Swift engine owns), and an index folder.
fn folders() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let docs = dir.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("budget.txt"),
        "The quarterly budget review mentions invoices and payroll.\n",
    )
    .unwrap();
    std::fs::write(
        docs.join("notes.md"),
        "# Notes\nGardening tomatoes in the spring.\n",
    )
    .unwrap();
    std::fs::write(docs.join("holiday.png"), b"\x89PNG not really a picture").unwrap();
    let index = dir.path().join("index");
    (dir, docs, index)
}

/// One run of `index-service` on `docs`, until it says it has exited. Its input is held open meanwhile: a closed one is a stop.
fn index_without_a_model(
    docs: &std::path::Path,
    index: &std::path::Path,
    models: &std::path::Path,
) -> (Option<i32>, Vec<Value>) {
    use std::io::BufRead;
    let mut child = Command::new(ENGINE)
        .args(["index-service", "--linger", "0", "--backfill"])
        .arg("--index")
        .arg(index)
        .arg(docs)
        .env("DIGUP_MODELS", models)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let held_open = child.stdin.take().unwrap();
    let mut seen = Vec::new();
    for line in std::io::BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(event) = serde_json::from_str::<Value>(&line.unwrap()) else {
            continue;
        };
        let done = event["event"] == "exit";
        seen.push(event);
        if done {
            break;
        }
    }
    drop(held_open);
    (child.wait().unwrap().code(), seen)
}

#[test]
fn with_no_encoder_the_words_of_every_owned_file_are_written_and_the_run_ends_waiting_for_the_model_without_an_error()
 {
    let (dir, docs, index) = folders();
    let (code, events) = index_without_a_model(&docs, &index, &dir.path().join("no-models"));
    assert_eq!(code, Some(0), "{events:?}");
    let done: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "file" && e["state"] == "done")
        .collect();
    assert_eq!(done.len(), 2, "both text files are done: {events:?}");
    assert!(
        events.iter().all(|e| e["event"] != "error"),
        "no error event: {events:?}"
    );
    let waiting = events
        .iter()
        .find(|e| e["event"] == "waiting")
        .expect("a waiting event");
    assert_eq!(waiting["for"], "model");
    assert_eq!(waiting["searchable"], 2, "both are found by their words");
    assert_eq!(waiting["vectors"], 0);
    assert_eq!(
        waiting["pending"], 0,
        "nothing is pending: the vectors that are owed are not 'waiting to be indexed'"
    );
    let ended = events
        .iter()
        .find(|e| e["event"] == "exit")
        .expect("an exit event");
    assert_eq!(
        (ended["reason"].as_str(), ended["status"].as_i64()),
        (Some("model"), Some(0))
    );
}

#[test]
fn the_picture_is_counted_as_left_out_not_failed_and_not_read() {
    let (dir, docs, index) = folders();
    let (_, events) = index_without_a_model(&docs, &index, &dir.path().join("no-models"));
    let sync = events
        .iter()
        .find(|e| e["event"] == "sync")
        .expect("a sync event");
    assert_eq!(sync["files"], 2, "the two text files: {sync}");
    let left = sync["left_out"].as_object().expect("left_out");
    let total: u64 = left
        .values()
        .flat_map(|reasons| reasons.as_object().unwrap().values())
        .filter_map(Value::as_u64)
        .sum();
    assert_eq!(total, 1, "the picture, once: {left:?}");
    assert!(
        events.iter().all(|e| e["path"]
            .as_str()
            .is_none_or(|path| !path.ends_with(".png"))),
        "never read: {events:?}"
    );
}

#[test]
fn the_searcher_answers_by_words_and_says_it_has_no_encoder() {
    let (dir, docs, index) = folders();
    let models = dir.path().join("no-models");
    index_without_a_model(&docs, &index, &models);
    let mut child = Command::new(ENGINE)
        .arg("search-service")
        .arg("--index")
        .arg(&index)
        .env("DIGUP_MODELS", &models)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"id":1,"op":"folders","roots":[{}]}}"#,
            serde_json::json!(docs.display().to_string())
        )
        .unwrap();
        writeln!(stdin, r#"{{"id":2,"op":"search","q":"budget invoices"}}"#).unwrap();
        writeln!(stdin, r#"{{"id":3,"op":"status"}}"#).unwrap();
        writeln!(stdin, r#"{{"id":4,"op":"quit"}}"#).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let replies = events(&String::from_utf8_lossy(&out.stdout));
    let reply = |id: u64| {
        replies
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("no reply {id}: {replies:?}"))
    };
    let hits = reply(2)["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{replies:?}");
    assert!(hits[0]["path"].as_str().unwrap().ends_with("budget.txt"));
    assert_eq!(reply(2)["meaning"], false, "words only");
    assert_eq!(reply(3)["encoder"], "unavailable");
    assert!(
        replies
            .iter()
            .any(|e| e["event"] == "encoder" && e["state"] == "unavailable")
    );
}

#[test]
fn a_second_run_with_no_model_reads_nothing_again_and_says_the_same() {
    // The words stay in the index; a later run only has the vectors left to make, and with no model it says the same thing
    // again and changes nothing.
    let (dir, docs, index) = folders();
    let models = dir.path().join("no-models");
    index_without_a_model(&docs, &index, &models);
    let (code, again) = index_without_a_model(&docs, &index, &models);
    assert_eq!(code, Some(0));
    assert!(
        again
            .iter()
            .all(|e| !(e["event"] == "file" && e["state"] == "done")),
        "no file is read again: {again:?}"
    );
    assert!(
        again
            .iter()
            .any(|e| e["event"] == "waiting" && e["for"] == "model")
    );
}
