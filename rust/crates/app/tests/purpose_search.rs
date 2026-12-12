//! What the purpose level does to a search: the re-rank behind its flag, and the count of methods behind Settings.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::Shared;
use app::purpose;
use app::search_service::{Options as SearchOptions, SearchService};
use app::service::{Options, Service};
use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use summaries::{Finish, NewSummary};

fn class(name: &str, word: &str) -> String {
    format!(
        "namespace Shop;\n\npublic class {name}\n{{\n    public int Total{word}(int a, int b)\n    {{\n        var sum = a + b;\n        return sum * 2;\n    }}\n\n    public int Tiny() => 1;\n}}\n"
    )
}

const FILES: [(&str, &str); 3] = [("a.cs", "Alpha"), ("b.cs", "Beta"), ("c.cs", "Gamma")];

fn build() -> Bench {
    build_many(&FILES.map(|(f, n)| (f.to_string(), n.to_string())))
}

fn build_many(files: &[(String, String)]) -> Bench {
    let bench = Bench::new();
    for (file, name) in files {
        bench.write(file, &class(name, name));
    }
    let mut config = bench.config();
    config.code[0].enhance.structure = true;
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
    bench
}

fn searcher(bench: &Bench) -> SearchService<FakeSource> {
    let options = SearchOptions {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    SearchService::new(options, FakeSource::new(), Arc::new(Recorder::default())).unwrap()
}

fn ask(s: &mut SearchService<FakeSource>, q: &str, purpose: bool) -> Value {
    let request = json!({"op": "search", "q": q, "code": true, "meaning": true, "limit": 20, "purpose": purpose});
    let mut reply = s.handle(&request).unwrap().unwrap();
    reply.as_object_mut().unwrap().remove("ms");
    reply
}

fn paths(reply: &Value) -> Vec<String> {
    reply["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap().to_owned())
        .collect()
}

fn f16_bytes(v: &[f32]) -> Vec<u8> {
    v.iter()
        .flat_map(|x| half::f16::from_f32(*x).to_le_bytes())
        .collect()
}

/// Writes a description for the method of `file` whose vector is `vector` (with `embedded` false it has none).
fn describe(bench: &Bench, file: &str, vector: &[f32], embedded: bool) {
    let text = std::fs::read(bench.code().join(file)).unwrap();
    let key = app::structure::key(*blake3::hash(&text).as_bytes(), outline::Language::CSharp);
    let (mut w, _) =
        summaries::Writer::open(&bench.code_index(), purpose::summaries_config()).unwrap();
    // Lines wide enough to overlap whatever stretch the hit is.
    w.put(
        &key,
        &[NewSummary {
            ordinal: 0,
            first_line: 1,
            last_line: 1000,
            text: "it totals".into(),
            title: "a.cs".into(),
        }],
        Finish::Done {
            methods: 1,
            short: 0,
        },
    )
    .unwrap();
    if embedded {
        let id = w.unembedded(10).unwrap().last().unwrap().id;
        w.set_vectors(&[(id, f16_bytes(vector).as_slice())])
            .unwrap();
    }
}

fn query_vector(q: &str) -> Vec<f32> {
    vector_of(&engine::query::prompts::code_query(q))
}

#[test]
fn without_the_flag_or_without_the_file_a_reply_is_what_it_always_was() {
    let bench = build();
    let mut s = searcher(&bench);
    let plain = ask(&mut s, "total", false);
    assert_eq!(paths(&plain).len(), 3, "{plain}");
    // The flag with no file: the same bytes.
    assert_eq!(ask(&mut s, "total", true).to_string(), plain.to_string());
    // A file that exists, the flag off: the same bytes again.
    let last = paths(&plain)
        .last()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    describe(&bench, &last, &query_vector("total"), true);
    let mut s2 = searcher(&bench);
    assert_eq!(ask(&mut s2, "total", false).to_string(), plain.to_string());
}

#[test]
fn a_description_close_to_the_query_lifts_its_hit_and_adds_no_hit() {
    let bench = build();
    let mut s = searcher(&bench);
    let plain = ask(&mut s, "total", false);
    let order = paths(&plain);
    let last = order.last().unwrap().rsplit('/').next().unwrap().to_owned();
    describe(&bench, &last, &query_vector("total"), true);
    let mut s2 = searcher(&bench);
    let lifted = ask(&mut s2, "total", true);
    let new = paths(&lifted);
    assert_eq!(
        new[0],
        *order.last().unwrap(),
        "the one with the matching sentence goes first: {lifted}"
    );
    let (mut a, mut b) = (order.clone(), new.clone());
    a.sort();
    b.sort();
    assert_eq!(a, b, "the same hits, in another order");
    // The score went up by the weight times a cosine of 1.
    let before = plain["hits"].as_array().unwrap().last().unwrap()["score"]
        .as_f64()
        .unwrap();
    let after = lifted["hits"][0]["score"].as_f64().unwrap();
    assert!(
        (after - before - app::search::PURPOSE_WEIGHT).abs() < 1e-3,
        "{before} {after}"
    );
}

#[test]
fn a_description_without_a_vector_changes_nothing() {
    let bench = build();
    let mut s = searcher(&bench);
    let plain = ask(&mut s, "total", false);
    let last = paths(&plain)
        .last()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    describe(&bench, &last, &query_vector("total"), false);
    let mut s2 = searcher(&bench);
    assert_eq!(ask(&mut s2, "total", true).to_string(), plain.to_string());
}

#[test]
fn the_count_is_the_methods_of_three_lines_or_more_under_the_folder() {
    let bench = build();
    let mut s = searcher(&bench);
    let reply = s
        .handle(&json!({"op": "purpose_count", "folder": bench.code().to_str().unwrap()}))
        .unwrap()
        .unwrap();
    // One long method in each of the three files; the one-line Tiny is not counted.
    assert_eq!(reply["methods"], 3, "{reply}");
    assert_eq!(reply["files"], 3);
    assert_eq!(reply["structure"], true);
    assert_eq!(reply["not_outlined"], 0);
    let elsewhere = s
        .handle(&json!({"op": "purpose_count", "folder": "/no/such/folder"}))
        .unwrap()
        .unwrap();
    assert_eq!(elsewhere["methods"], 0);
}

#[test]
fn a_hit_past_the_best_fifty_never_moves_and_one_inside_them_does() {
    let files: Vec<(String, String)> = (0..60)
        .map(|n| (format!("f{n:02}.cs"), format!("Item{n:02}")))
        .collect();
    let bench = build_many(&files);
    let mut s = searcher(&bench);
    let request = |s: &mut SearchService<FakeSource>, purpose: bool| {
        let r = json!({"op": "search", "q": "total", "code": true, "meaning": true, "limit": 100, "purpose": purpose});
        s.handle(&r).unwrap().unwrap()
    };
    let plain = request(&mut s, false);
    let order = paths(&plain);
    assert_eq!(
        order.len(),
        60,
        "{}",
        plain["hits"].as_array().unwrap().len()
    );
    let name = |p: &String| p.rsplit('/').next().unwrap().to_owned();
    // A description that matches the query exactly for the 51st hit, and one for the 3rd.
    describe(&bench, &name(&order[50]), &query_vector("total"), true);
    describe(&bench, &name(&order[2]), &query_vector("total"), true);
    let mut s2 = searcher(&bench);
    let lifted = paths(&request(&mut s2, true));
    assert_eq!(
        lifted[0], order[2],
        "the one inside the best fifty is lifted"
    );
    assert_eq!(lifted.len(), 60);
    // Past the fiftieth: the same places as before, the 51st included.
    assert_eq!(
        lifted[50..],
        order[50..],
        "the hits past the best fifty keep their places"
    );
}

#[test]
fn a_summaries_file_that_cannot_be_read_is_said_once_costs_only_the_re_rank_and_is_read_again_when_it_is_remade()
 {
    let bench = build();
    let sink = Arc::new(Recorder::default());
    let options = SearchOptions {
        index: bench.index.clone(),
        encoder_idle: Duration::from_secs(60),
        idle: Duration::from_secs(120),
    };
    let mut s = SearchService::new(options, FakeSource::new(), sink.clone()).unwrap();
    let plain = ask(&mut s, "total", false);
    std::fs::write(
        bench.code_index().join("summaries.sqlite"),
        b"not a database at all, just text",
    )
    .unwrap();
    for _ in 0..3 {
        assert_eq!(
            ask(&mut s, "total", true).to_string(),
            plain.to_string(),
            "the reply is a search without the level"
        );
    }
    let said = sink
        .named("error")
        .iter()
        .filter(|e| e["kind"] == "purpose")
        .count();
    assert_eq!(said, 1, "said once: {:?}", sink.all());
    // The file is made again (a damaged one set aside, a new one written): the next search uses it.
    std::fs::remove_file(bench.code_index().join("summaries.sqlite")).unwrap();
    let last = paths(&plain)
        .last()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    describe(&bench, &last, &query_vector("total"), true);
    assert_eq!(
        paths(&ask(&mut s, "total", true))[0],
        *paths(&plain).last().unwrap()
    );
}
