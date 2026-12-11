//! What the structure level does to a search: labels on hits, and the symbols channel behind its flag.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::search_service::{Options as SearchOptions, SearchService};
use app::service::{Options, Service};
use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// A class with a method whose name is one word to the code search (`CancelOrderAsync`), and many others around it, so
/// that the file is several stretches and the method sits in a later one.
fn big_class() -> String {
    let mut text = String::from("namespace Shop;\n\npublic class Handler\n{\n");
    for n in 0..60 {
        text.push_str(&format!(
            "    public int Compute{n}(int a, int b)\n    {{\n        var sum = a + b + {n};\n        return sum * {n};\n    }}\n\n"
        ));
    }
    text.push_str(
        "    public void CancelOrderAsync(int id)\n    {\n        var gone = id;\n    }\n}\n",
    );
    text
}

const SMALL: &str = "namespace Shop;\npublic class Cart\n{\n    public int Total(int a)\n    {\n        return a;\n    }\n}\n";

fn build(structure: bool) -> Bench {
    let bench = Bench::new();
    bench.write("handler.cs", &big_class());
    bench.write("cart.cs", SMALL);
    serve(&bench, structure);
    bench
}

/// The index brought up to date by a service that runs once, with the level on or off.
fn serve(bench: &Bench, structure: bool) {
    let mut config = bench.config();
    config.code[0].enhance.structure = structure;
    let options = Options {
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
    };
    let sink: Arc<dyn Sink> = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(4);
    let mut service = Service::open(
        options,
        FakeSource::new(),
        FakeHost::new(),
        sink,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.serve().unwrap();
}

fn searcher(bench: &Bench) -> SearchService<FakeSource> {
    let options = SearchOptions {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    SearchService::new(options, FakeSource::new(), Arc::new(Recorder::default())).unwrap()
}

fn ask(s: &mut SearchService<FakeSource>, q: &str, extra: Value) -> Value {
    let mut request = json!({"op": "search", "q": q, "code": true, "meaning": false, "limit": 20});
    for (k, v) in extra.as_object().unwrap() {
        request[k] = v.clone();
    }
    s.handle(&request).unwrap().unwrap()
}

/// A reply without what is added by labels (`info.symbol`) and without the timings.
fn unlabelled(mut reply: Value) -> Value {
    reply.as_object_mut().unwrap().remove("ms");
    for hit in reply["hits"].as_array_mut().unwrap() {
        hit["info"].as_object_mut().unwrap().remove("symbol");
    }
    reply
}

/// The same, as text, for replies that are made twice by one process: equal to the last byte.
fn plain(reply: Value) -> String {
    unlabelled(reply).to_string()
}

fn symbol_files(bench: &Bench) {
    for name in ["symbols.sqlite", "symbols.sqlite-wal", "symbols.sqlite-shm"] {
        let _ = std::fs::remove_file(bench.code_index().join(name));
    }
}

#[test]
fn a_hit_in_a_method_is_labelled_with_it_and_only_where_the_level_is_on() {
    let bench = build(true);
    let mut s = searcher(&bench);
    let reply = ask(&mut s, "Total", json!({}));
    let hit = &reply["hits"][0];
    assert_eq!(hit["info"]["symbol"]["kind"], "method", "{reply}");
    assert!(
        hit["info"]["symbol"]["name"]
            .as_str()
            .unwrap()
            .ends_with("Cart.Total"),
        "{reply}"
    );
    drop(s);
    let bench = build(false);
    let mut s = searcher(&bench);
    assert!(
        ask(&mut s, "Total", json!({}))["hits"][0]["info"]
            .get("symbol")
            .is_none()
    );
}

#[test]
fn labels_never_change_the_reply_except_by_adding_info_symbol() {
    let bench = build(true);
    let queries = ["Total", "Compute7", "order", "return sum", "Cart"];
    let mut with: Vec<Value> = Vec::new();
    {
        let mut s = searcher(&bench);
        for q in queries {
            let reply = ask(&mut s, q, json!({}));
            with.push(reply);
        }
    }
    let labelled = |reply: &Value| {
        reply["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["info"].get("symbol").is_some())
    };
    assert!(
        with.iter().any(labelled),
        "the fixture must have labels for this to mean anything"
    );
    symbol_files(&bench);
    let mut s = searcher(&bench);
    for (q, before) in queries.iter().zip(&with) {
        let reply = ask(&mut s, q, json!({}));
        assert!(
            reply["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["info"].get("symbol").is_none())
        );
        // Compared as values, with the labels and the timings taken out of the one that had them.
        assert_eq!(unlabelled(reply), unlabelled(before.clone()), "{q}");
    }
}

#[test]
fn with_the_flag_off_a_reply_is_the_same_whether_or_not_symbols_are_there() {
    let bench = build(true);
    let queries = ["order async", "Total", "cancel", "sum"];
    let mut asked: Vec<String> = Vec::new();
    {
        let mut s = searcher(&bench);
        for q in queries {
            let default = plain(ask(&mut s, q, json!({})));
            let explicit = plain(ask(&mut s, q, json!({"symbols": false})));
            assert_eq!(default, explicit, "{q}");
            asked.push(default);
        }
    }
    symbol_files(&bench);
    let mut s = searcher(&bench);
    for (q, before) in queries.iter().zip(asked) {
        assert_eq!(plain(ask(&mut s, q, json!({}))), before, "{q}");
        // And the flag with no file to search does nothing.
        assert_eq!(
            plain(ask(&mut s, q, json!({"symbols": true}))),
            before,
            "{q}"
        );
    }
}

#[test]
fn the_channel_finds_a_name_the_words_do_not_and_points_at_the_stretch_that_holds_it() {
    let bench = build(true);
    let mut s = searcher(&bench);
    // `order` and `async` are parts of one word to the code search; the symbols' index splits it.
    let off = ask(&mut s, "order async", json!({}));
    assert!(off["hits"].as_array().unwrap().is_empty(), "{off}");
    let on = ask(&mut s, "order async", json!({"symbols": true}));
    let hits = on["hits"].as_array().unwrap();
    assert!(!hits.is_empty(), "{on}");
    let hit = &hits[0];
    assert!(
        hit["path"].as_str().unwrap().ends_with("handler.cs"),
        "{on}"
    );
    assert_eq!(hit["info"]["symbol"]["kind"], "method");
    let (loc, loc_end) = (
        hit["loc"].as_f64().unwrap(),
        hit["loc_end"].as_f64().unwrap(),
    );
    let line = hit["focus"].as_f64().unwrap();
    assert!(loc > 1.0, "a stretch late in the file, not the first: {on}");
    assert!(loc <= line && line <= loc_end, "{on}");
    let text = std::fs::read_to_string(bench.code().join("handler.cs")).unwrap();
    assert!(
        text.lines()
            .nth(line as usize - 1)
            .unwrap()
            .contains("CancelOrderAsync")
    );
}

#[test]
fn the_channel_leaves_the_order_of_what_the_code_search_found_when_the_symbols_add_nothing() {
    let bench = build(true);
    let mut s = searcher(&bench);
    let off = ask(&mut s, "return sum", json!({}));
    let on = ask(&mut s, "return sum", json!({"symbols": true}));
    let paths = |reply: &Value| -> Vec<String> {
        reply["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["path"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(paths(&off), paths(&on));
}

#[test]
fn a_live_searcher_follows_a_structure_file_that_was_deleted_and_made_again() {
    let bench = build(true);
    let mut s = searcher(&bench);
    let first = ask(&mut s, "Total", json!({}));
    assert_eq!(
        first["hits"][0]["info"]["symbol"]["kind"], "method",
        "{first}"
    );
    // The file is deleted: the labels go, and nothing fails.
    symbol_files(&bench);
    let gone = ask(&mut s, "Total", json!({}));
    assert!(gone["hits"][0]["info"].get("symbol").is_none(), "{gone}");
    // The code changes and the level is made again: a new file, with the outline of the new bytes only.
    bench.write("cart.cs", &SMALL.replace("Total", "Amount"));
    serve(&bench, true);
    let again = ask(&mut s, "Amount", json!({}));
    assert!(
        again["hits"][0]["info"]["symbol"]["name"]
            .as_str()
            .is_some_and(|n| n.ends_with("Cart.Amount")),
        "{again}"
    );
}

#[test]
fn a_live_searcher_does_not_keep_answering_from_a_file_that_was_replaced_under_it() {
    let bench = build(true);
    let mut s = searcher(&bench);
    ask(&mut s, "Total", json!({}));
    // Replaced without a search in between: the old file is unlinked while the searcher holds it open.
    bench.write("cart.cs", &SMALL.replace("Total", "Amount"));
    symbol_files(&bench);
    serve(&bench, true);
    let reply = ask(&mut s, "Amount", json!({}));
    assert!(
        reply["hits"][0]["info"]["symbol"]["name"]
            .as_str()
            .is_some_and(|n| n.ends_with("Cart.Amount")),
        "{reply}"
    );
}

#[test]
fn a_search_that_meets_a_damaged_structure_file_loses_the_labels_and_leaves_no_note_about_it() {
    let bench = build(true);
    let path = bench.code_index().join("symbols.sqlite");
    let mut bytes = std::fs::read(&path).unwrap();
    for b in &mut bytes[4096..] {
        *b = 0xAB;
    }
    std::fs::write(&path, bytes).unwrap();
    let mut s = searcher(&bench);
    let reply = ask(&mut s, "Total", json!({}));
    assert!(!reply["hits"].as_array().unwrap().is_empty(), "{reply}");
    assert!(reply["hits"][0]["info"].get("symbol").is_none(), "{reply}");
    assert!(
        !bench.code_index().join("symbols.damaged").exists(),
        "only the writer, which owns the file, decides that it is damaged"
    );
}
