//! The search service's replies over indexes that are missing, unreadable or fine.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::Recorder;
use app::search_service::{Options, SearchService};
use common::*;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn service(bench: &Bench) -> SearchService<FakeSource> {
    let options = Options {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    SearchService::new(options, FakeSource::new(), Arc::new(Recorder::default())).unwrap()
}

#[test]
fn a_search_with_no_index_says_none_and_keeps_empty_hits() {
    let bench = Bench::new();
    let mut s = service(&bench);
    let reply = s
        .handle(&json!({"op": "search", "q": "retry", "code": true}))
        .unwrap()
        .unwrap();
    assert_eq!(reply["hits"], json!([]));
    assert_eq!(reply["index_state"], "none");
}

#[test]
fn status_says_which_side_has_no_index() {
    let bench = Bench::new();
    let mut s = service(&bench);
    let reply = s.handle(&json!({"op": "status"})).unwrap().unwrap();
    assert_eq!(reply["index_state"]["main"], "none");
    assert!(
        reply["index"].as_str().unwrap().contains("index"),
        "the folder, as text"
    );
    assert_eq!(reply["index_state"]["code"], "none");
}

#[test]
fn an_index_file_that_cannot_be_opened_is_unreadable_not_empty() {
    let bench = Bench::new();
    let dir = bench.code_index();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("engine.sqlite"), b"this is not a database at all").unwrap();
    let mut s = service(&bench);
    let reply = s
        .handle(&json!({"op": "search", "q": "retry", "code": true}))
        .unwrap()
        .unwrap();
    assert_eq!(reply["hits"], json!([]));
    assert_eq!(reply["index_state"], "unreadable");
}

#[test]
fn an_index_that_is_there_says_ready() {
    let bench = Bench::new();
    bench.write("a.py", "def a():\n    return 1\n");
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    drop(indexer);
    let mut s = service(&bench);
    let reply = s
        .handle(&json!({"op": "search", "q": "a", "code": true, "meaning": false}))
        .unwrap()
        .unwrap();
    assert_eq!(reply["index_state"], "ready");
}

#[test]
fn a_hit_with_many_copies_gives_a_hundred_paths_and_says_how_many_more() {
    let bench = Bench::new();
    for n in 0..150 {
        bench.write(
            &format!("copy{n:03}.py"),
            "def retry_with_backoff(a):\n    return a\n",
        );
    }
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    drop(indexer);
    let mut s = service(&bench);
    let reply = s
        .handle(&json!({"op": "search", "q": "retry_with_backoff", "code": true, "meaning": false}))
        .unwrap()
        .unwrap();
    let hit = &reply["hits"][0];
    assert_eq!(hit["paths"].as_array().unwrap().len(), 100);
    assert_eq!(hit["more_paths"], 50);
}

#[test]
fn a_request_line_over_a_megabyte_is_answered_with_an_error_and_the_next_request_is_answered() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .arg("search-service")
        .arg("--index")
        .arg(dir.path().join("index"))
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    out.read_line(&mut ready).unwrap();
    let big = format!(
        "{{\"op\":\"search\",\"q\":\"{}\",\"id\":1}}\n",
        "x".repeat(2 << 20)
    );
    stdin.write_all(big.as_bytes()).unwrap();
    stdin.write_all(b"{\"op\":\"status\",\"id\":2}\n").unwrap();
    stdin.flush().unwrap();
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first["ok"], false, "{first}");
    let mut second = String::new();
    out.read_line(&mut second).unwrap();
    let second: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["id"], 2, "{second}");
    drop(stdin);
    child.wait().unwrap();
}

#[test]
fn a_limit_that_is_negative_or_not_a_number_is_an_error_and_zero_is_one() {
    let bench = Bench::new();
    bench.write("a.py", "def a():\n    return 1\n");
    bench.write("b.py", "def a():\n    return 2\n");
    let (mut indexer, _) = bench.indexer(FakeSource::new(), FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    drop(indexer);
    let mut s = service(&bench);
    for bad in [json!(-1), json!("ten"), json!(2.5), json!(null), json!([1])] {
        let result = s.handle(&json!({"op": "search", "q": "a", "code": true, "limit": bad}));
        assert!(result.is_err(), "{bad}");
    }
    let reply = s
        .handle(&json!({"op": "search", "q": "def", "code": true, "meaning": false, "limit": 0}))
        .unwrap()
        .unwrap();
    assert_eq!(reply["hits"].as_array().unwrap().len(), 1);
}

#[test]
fn every_line_gets_an_answer_even_one_that_is_not_json_and_ids_come_back() {
    let bench = Bench::new();
    let sink = Arc::new(Recorder::default());
    let options = Options {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    let mut s = SearchService::new(options, FakeSource::new(), sink.clone()).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    tx.send("this is not json".to_owned()).unwrap();
    tx.send(r#"{"id": 5, "op": 7}"#.to_owned()).unwrap();
    tx.send(r#"[1, 2]"#.to_owned()).unwrap();
    tx.send(r#"{"op":"quit","id":9}"#.to_owned()).unwrap();
    assert_eq!(s.serve(&rx), 0);
    let replies: Vec<_> = sink
        .all()
        .into_iter()
        .filter(|e| e.get("event").is_none())
        .collect();
    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_eq!(replies[0]["ok"], false);
    assert_eq!(replies[1]["id"], 5);
    assert_eq!(replies[1]["ok"], false);
    assert_eq!(replies[3]["id"], 9);
}

#[test]
fn a_query_is_cut_at_4096_characters_on_a_character_boundary_and_the_reply_says_so() {
    let bench = Bench::new();
    let mut s = service(&bench);
    let long = "é".repeat(5000);
    let reply = s
        .handle(&json!({"op": "search", "q": long, "code": true, "meaning": false}))
        .unwrap()
        .unwrap();
    assert_eq!(reply["cut"], true);
    let short = s
        .handle(&json!({"op": "search", "q": "é".repeat(4096), "code": true, "meaning": false}))
        .unwrap()
        .unwrap();
    assert!(short.get("cut").is_none() || short["cut"] == false);
}

#[test]
fn the_ready_event_and_status_still_hold_the_index_folder_as_text() {
    let bench = Bench::new();
    let sink = Arc::new(Recorder::default());
    let options = Options {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    let mut s = SearchService::new(options, FakeSource::new(), sink.clone()).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    tx.send(r#"{"op":"status","id":1}"#.to_owned()).unwrap();
    tx.send(r#"{"op":"quit","id":2}"#.to_owned()).unwrap();
    s.serve(&rx);
    let all = sink.all();
    let folder = bench.index.display().to_string();
    assert_eq!(all[0]["event"], "ready");
    assert_eq!(all[0]["index"], folder.as_str());
    assert_eq!(all[1]["index"], folder.as_str());
}

/// The error for a request over 1 MB carries the request's id when it can be read from the first 4 KB.
#[test]
fn the_error_for_a_request_over_a_megabyte_carries_its_id_when_it_can_be_read() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_search-anything-engine"))
        .arg("search-service")
        .arg("--index")
        .arg(dir.path().join("index"))
        .env("DIGUP_MODELS", dir.path().join("no-models"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    out.read_line(&mut ready).unwrap();
    let big = "x".repeat(2 << 20);
    let requests = [
        // Right after the brace, a number.
        (
            format!("{{\"id\":11,\"op\":\"search\",\"q\":\"{big}\"}}"),
            serde_json::json!(11),
        ),
        // After other keys, a string, with spaces, and a key that only looks like the id inside a value.
        (
            format!(
                "{{\"code\": false, \"note\": \"\\\"id\\\": 5\", \"id\" : \"abc\",\"q\":\"{big}\"}}"
            ),
            serde_json::json!("abc"),
        ),
        // After the first 4 KB: not found, null.
        (
            format!("{{\"q\":\"{big}\",\"id\":12}}"),
            serde_json::Value::Null,
        ),
        // Not even an object.
        (big.clone(), serde_json::Value::Null),
    ];
    for (line, _) in &requests {
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
    }
    stdin.flush().unwrap();
    for (_, wanted) in &requests {
        let mut reply = String::new();
        out.read_line(&mut reply).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(&reply["id"], wanted, "{reply}");
    }
    drop(stdin);
    child.wait().unwrap();
}

/// Requests waiting for a service that is busy are limited in bytes as well as in lines (the supervisor's 4 MB for its
/// own queue): one past the limit gets the error reply, with its id, in its place in the order.
#[test]
fn requests_past_the_byte_limit_get_the_error_reply_with_their_id_and_the_others_are_answered() {
    let bench = Bench::new();
    let sink = Arc::new(Recorder::default());
    let options = Options {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    let mut s = SearchService::new(options, FakeSource::new(), sink.clone()).unwrap();
    // Nobody reads while these lines are queued: three of 400 KB against a limit of 1 MB.
    let padding = "x".repeat(400_000);
    let mut input = String::new();
    for id in 1..=3 {
        input.push_str(&format!(
            "{{\"id\":{id},\"op\":\"folders\",\"pad\":\"{padding}\"}}\n"
        ));
    }
    input.push_str("{\"id\":4,\"op\":\"quit\"}\n");
    let requests = app::search_service::queue_requests(std::io::Cursor::new(input), 1 << 20);
    // Let the reader thread get through the whole input before the first request is looked at.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(s.serve(&requests), 0);
    let replies: Vec<_> = sink
        .all()
        .into_iter()
        .filter(|e| e.get("event").is_none())
        .collect();
    let by_id = |id: i64| replies.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(by_id(1)["ok"], true);
    assert_eq!(by_id(2)["ok"], true);
    assert_eq!(
        by_id(3)["ok"],
        false,
        "the third did not fit in 1 MB: {replies:?}"
    );
    assert!(by_id(3)["error"].as_str().unwrap().contains("waiting"));
    assert_eq!(
        by_id(4)["ok"],
        true,
        "a small one still fits and is answered"
    );
}

/// A reader whose lines come when the test sends them.
struct Feed {
    lines: std::sync::mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    at: usize,
}

impl std::io::Read for Feed {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = {
            let have = std::io::BufRead::fill_buf(self)?;
            let n = have.len().min(out.len());
            out[..n].copy_from_slice(&have[..n]);
            n
        };
        std::io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl std::io::BufRead for Feed {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.at >= self.chunk.len() {
            self.chunk = self.lines.recv().unwrap_or_default();
            self.at = 0;
        }
        Ok(&self.chunk[self.at..])
    }
    fn consume(&mut self, n: usize) {
        self.at += n;
    }
}

/// The bytes of a request are given back when it is taken off the queue: a service that keeps up never reaches the limit
/// however much goes through it.
#[test]
fn bytes_are_given_back_when_a_request_is_taken_so_a_service_that_keeps_up_is_never_refused() {
    use app::search_service::RequestSource;
    let (tx, rx) = std::sync::mpsc::channel();
    let requests = app::search_service::queue_requests(
        Feed {
            lines: rx,
            chunk: Vec::new(),
            at: 0,
        },
        1 << 20,
    );
    let padding = "x".repeat(400_000);
    // Twelve of 400 KB are 4.8 MB through a queue that holds 1 MB, one at a time.
    for id in 1..=12 {
        tx.send(format!("{{\"id\":{id},\"op\":\"folders\",\"pad\":\"{padding}\"}}\n").into_bytes())
            .unwrap();
        let line = requests.next(Duration::from_secs(10)).unwrap();
        assert!(line.contains("\"op\":\"folders\""), "request {id} was kept");
    }
}
