//! The protocol as the shell reads it: what the original (Swift) `index-service` and `search-service` said on 30
//! documents and a small code folder, recorded in `fixtures/swift-protocol.json`, against what this program says.
//! Every field the original has must be here with the same kind of value (whole number, fraction, text, flag, list,
//! object), except the ones listed in `KNOWN_DIFFERENCES`, each with its reason.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::service::{Options, Service};
use common::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// `event:field` or `reply:field`, and why this program does not have it as the original does. The shell does not read
/// any of these today, except where the reason says so.
const KNOWN_DIFFERENCES: &[(&str, &str)] = &[
    (
        "scanning:root",
        "the original names the folder being walked; the shell only reads `code` and `event`",
    ),
    (
        "hit:info.chars",
        "the original counts the characters of a document; the shell does not read it",
    ),
    (
        "hit:score",
        "a keyword-only hit has a whole-number score in the original, a fraction here (both are JSON numbers)",
    ),
    (
        "encoder:source",
        "the original names the model files in its `encoder` event; the shell does not read it",
    ),
];

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "flag",
        Value::Number(n) if n.is_f64() => "fraction",
        Value::Number(_) => "whole",
        Value::String(_) => "text",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// `field -> kinds seen`, objects opened, except `left_out` and `kinds` whose keys are data.
fn shape(value: &Value, at: &str, out: &mut BTreeMap<String, BTreeSet<&'static str>>) {
    out.entry(at.to_string()).or_default().insert(kind(value));
    if let Value::Object(map) = value {
        for (k, v) in map {
            if matches!(
                at.rsplit('.').next(),
                Some("left_out" | "kinds" | "skipped_reasons" | "states")
            ) {
                continue;
            }
            let path = if at.is_empty() {
                k.clone()
            } else {
                format!("{at}.{k}")
            };
            shape(v, &path, out);
        }
    }
}

fn allowed(name: &str, field: &str) -> bool {
    KNOWN_DIFFERENCES
        .iter()
        .any(|(k, _)| *k == format!("{name}:{field}"))
}

/// What is wrong with `ours` against `theirs`, field by field.
fn differences(
    name: &str,
    theirs: &BTreeMap<String, BTreeSet<&'static str>>,
    ours: &BTreeMap<String, BTreeSet<&'static str>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (field, kinds) in theirs {
        if field.is_empty() || allowed(name, field) {
            continue;
        }
        match ours.get(field) {
            None => out.push(format!("{name}: {field} is missing")),
            Some(mine) => {
                // null is a value that may stand in for any; a whole number may stand in for a fraction in JSON.
                let compatible = kinds.iter().all(|k| {
                    *k == "null"
                        || mine.contains(k)
                        || mine.contains("null")
                        || (*k == "fraction" && mine.contains("whole"))
                });
                if !compatible {
                    out.push(format!(
                        "{name}: {field} is {mine:?}, the original has {kinds:?}"
                    ));
                }
            }
        }
    }
    out
}

fn recorded() -> Value {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift-protocol.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn the_index_service_says_every_field_of_every_event_the_original_says() {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/docs");
    let bench = Bench::new();
    for n in 0..6 {
        bench.write(
            &format!("a{n}.py"),
            &format!("def function_{n}(a, b):\n    # computes something useful, number {n}\n    return a + b + {n}\n"),
        );
    }
    let mut config = bench.config();
    config.main.push(docs);
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut service = Service::open(
        Options {
            index: bench.index.clone(),
            config,
            limits: governor::Limits {
                memory_mb: 400,
                share: governor::GraphicsShare::Full,
                ..governor::Limits::default()
            },
            backfill: true,
            prune: false,
            restarted: false,
            linger: Duration::ZERO,
            new_limit: 50,
            wait_with_model: Duration::from_secs(30),
            home: String::new(),
        },
        FakeSource::new(),
        FakeHost::new(),
        sink_dyn,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.serve().unwrap();
    drop(service);
    let mut ours: BTreeMap<String, BTreeMap<String, BTreeSet<&'static str>>> = BTreeMap::new();
    for event in sink.all() {
        let name = event["event"].as_str().unwrap_or("?").to_string();
        shape(&event, "", ours.entry(name).or_default());
    }
    let mut theirs: BTreeMap<String, BTreeMap<String, BTreeSet<&'static str>>> = BTreeMap::new();
    for event in recorded()["index_service"].as_array().unwrap() {
        let name = event["event"].as_str().unwrap_or("?").to_string();
        shape(event, "", theirs.entry(name).or_default());
    }
    let mut wrong = Vec::new();
    for (name, fields) in &theirs {
        match ours.get(name) {
            None => wrong.push(format!("{name}: the event is never said")),
            Some(mine) => wrong.extend(differences(name, fields, mine)),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Needs the model files: the real program answers over its pipes, as the shell asks.
#[test]
#[ignore = "needs the model files (DIGUP_MODELS)"]
fn the_search_service_answers_with_every_field_the_original_answers_with() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let scratch = tempfile::tempdir().unwrap();
    let index = scratch.path().join("index");
    let code = scratch.path().join("code");
    std::fs::create_dir_all(code.join(".git")).unwrap();
    std::fs::write(
        code.join("retry.py"),
        "import time\n\ndef retry_with_backoff(attempts, delay):\n    # try again with a growing wait after each failure\n    for n in range(attempts):\n        time.sleep(delay * 2 ** n)\n",
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_search-anything-engine");
    let indexed = Command::new(bin)
        .args(["index", "--index"])
        .arg(&index)
        .arg("--code-root")
        .arg(&code)
        .arg(here.join("docs"))
        .output()
        .unwrap();
    assert!(indexed.status.success(), "{indexed:?}");
    let mut child = Command::new(bin)
        .args(["search-service", "--index"])
        .arg(&index)
        .arg("--code-root")
        .arg(&code)
        .arg(here.join("docs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |request: Value| -> Value {
        writeln!(stdin, "{request}").unwrap();
        loop {
            let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            if reply["id"] == request["id"] {
                return reply;
            }
        }
    };
    let mut ours: BTreeMap<String, BTreeMap<String, BTreeSet<&'static str>>> = BTreeMap::new();
    let mut add = |name: &str, reply: &Value| {
        shape(reply, "", ours.entry(name.to_string()).or_default());
    };
    let status = ask(serde_json::json!({"op": "status", "id": 1}));
    add("status", &status);
    let meaning = ask(
        serde_json::json!({"op": "search", "q": "how do I keep my starter for bread alive", "limit": 5, "id": 2}),
    );
    let words = ask(
        serde_json::json!({"op": "search", "q": "sourdough", "meaning": false, "limit": 5, "id": 3}),
    );
    let in_code = ask(
        serde_json::json!({"op": "search", "q": "retry failed payments with backoff", "code": true, "limit": 5, "id": 4}),
    );
    for reply in [&meaning, &words, &in_code] {
        assert!(!reply["hits"].as_array().unwrap().is_empty(), "{reply}");
        let mut whole = BTreeMap::new();
        shape(reply, "", &mut whole);
        ours.entry("search".to_string()).or_default().extend(whole);
        for hit in reply["hits"].as_array().unwrap() {
            let mut one = BTreeMap::new();
            shape(hit, "", &mut one);
            for (field, kinds) in one {
                ours.entry("hit".to_string())
                    .or_default()
                    .entry(field)
                    .or_default()
                    .extend(kinds);
            }
        }
    }
    let _ = ask(serde_json::json!({"op": "quit", "id": 9}));
    let _ = child.wait();
    let mut theirs: BTreeMap<String, BTreeMap<String, BTreeSet<&'static str>>> = BTreeMap::new();
    for item in recorded()["search_service"].as_array().unwrap() {
        let Some(request) = item.get("request") else {
            continue;
        };
        let reply = &item["reply"];
        match request["op"].as_str().unwrap() {
            "status" => shape(reply, "", theirs.entry("status".into()).or_default()),
            "search" if reply["hits"].as_array().is_some_and(|h| !h.is_empty()) => {
                let mut whole = BTreeMap::new();
                shape(reply, "", &mut whole);
                theirs.entry("search".into()).or_default().extend(whole);
                for hit in reply["hits"].as_array().unwrap() {
                    let mut one = BTreeMap::new();
                    shape(hit, "", &mut one);
                    for (field, kinds) in one {
                        theirs
                            .entry("hit".into())
                            .or_default()
                            .entry(field)
                            .or_default()
                            .extend(kinds);
                    }
                }
            }
            _ => {}
        }
    }
    let mut wrong = Vec::new();
    for (name, fields) in &theirs {
        let empty = BTreeMap::new();
        wrong.extend(differences(name, fields, ours.get(name).unwrap_or(&empty)));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
