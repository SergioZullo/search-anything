//! Search over an index made with the fake encoder: its vectors are of the text, so a query vector made of a stretch's
//! prompt stands out for that stretch alone.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::search::{Query, Searcher};
use common::*;

fn body(name: &str, line: &str) -> String {
    format!("def {name}(a, b):\n    # {line}\n    return a + b\n")
}

fn build() -> (Bench, String) {
    let bench = Bench::new();
    bench.write(
        "alpha.py",
        &body(
            "retry_with_backoff",
            "wait longer after every failure and try again",
        ),
    );
    bench.write(
        "beta.py",
        &body("parse_config", "read the settings file from disk"),
    );
    bench.write(
        "copy_of_beta.py",
        &body("parse_config", "read the settings file from disk"),
    );
    bench.write(
        "gamma.py",
        &body("draw_circle", "paint a round shape on the canvas"),
    );
    // Enough others for one to stand out: z can't pass the square root of the count less one.
    for n in 0..40 {
        bench.write(
            &format!("filler{n:02}.py"),
            &body(
                &format!("filler_{n}"),
                &format!("something else number {n}"),
            ),
        );
    }
    let source = FakeSource::new();
    let log = source.log.clone();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    // What the encoder was given for the config parser: a query vector made of it is that stretch exactly.
    let sent = log
        .texts
        .lock()
        .unwrap()
        .iter()
        .find(|t| t.contains("parse_config"))
        .cloned()
        .unwrap();
    (bench, sent)
}

fn vector_of_text(text: &str) -> Box<[f32; 768]> {
    let mut out = Box::new([0f32; 768]);
    out.copy_from_slice(&vector_of(text));
    out
}

#[test]
fn a_query_that_is_a_stretch_finds_its_file_by_meaning_and_lists_the_copies() {
    let (bench, sent) = build();
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let mut q = Query::new("read the settings file", true);
    q.vector = Some(vector_of_text(&sent));
    let found = searcher.search(&q).unwrap();
    assert!(!found.hits.is_empty(), "{found:?}");
    let top = &found.hits[0];
    assert!(
        top.path.ends_with("beta.py") || top.path.ends_with("copy_of_beta.py"),
        "{top:?}"
    );
    assert_eq!(top.paths.len(), 2, "{top:?}");
    assert_eq!(top.segment, "lines");
    assert!(top.z.unwrap() > 2.0);
    assert_eq!(
        found
            .hits
            .iter()
            .filter(|h| h.path.contains("beta"))
            .count(),
        1
    );
}

#[test]
fn words_find_a_file_without_a_vector_and_an_identifier_points_at_its_definition() {
    let (bench, _) = build();
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let q = Query::new("retry_with_backoff", true);
    let found = searcher.search(&q).unwrap();
    assert_eq!(found.hits.len(), 1, "{found:?}");
    let hit = &found.hits[0];
    assert!(hit.path.ends_with("alpha.py"));
    assert_eq!(hit.focus, Some(1.0));
    assert_eq!(hit.keyword_rank, Some(1));
    assert!(hit.excerpt.as_deref().unwrap().contains('«'));
}

#[test]
fn nothing_found_is_nothing() {
    let (bench, _) = build();
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let found = searcher.search(&Query::new("zebra giraffe", true)).unwrap();
    assert!(found.hits.is_empty());
    // A search for files finds no code.
    let found = searcher
        .search(&Query::new("retry_with_backoff", false))
        .unwrap();
    assert!(found.hits.is_empty());
}

#[test]
fn the_limit_cuts_and_the_order_is_stable() {
    let (bench, _) = build();
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let mut q = Query::new("def a b return", true);
    q.limit = 2;
    let first = searcher.search(&q).unwrap();
    let again = searcher.search(&q).unwrap();
    assert_eq!(first.hits.len(), 2);
    assert_eq!(
        first
            .hits
            .iter()
            .map(|h| h.path.clone())
            .collect::<Vec<_>>(),
        again
            .hits
            .iter()
            .map(|h| h.path.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_code_hit_says_how_many_lines_the_file_has_and_the_repo_it_is_in() {
    let (bench, sent) = build();
    std::fs::create_dir(bench.code().join(".git")).unwrap();
    let mut searcher = Searcher::open(&bench.code_index()).unwrap();
    let mut q = Query::new("read the settings file", true);
    q.vector = Some(vector_of_text(&sent));
    let found = searcher.search(&q).unwrap();
    let hit = &found.hits[0];
    assert_eq!(hit.info.get("lines").map(String::as_str), Some("3"));
    assert_eq!(
        hit.info.get("repo").map(String::as_str),
        bench.code().to_str()
    );
}

#[test]
fn a_document_hit_says_how_many_chunks_the_file_has() {
    let bench = Bench::new();
    let docs = bench.root.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let paragraph = |n: usize| {
        format!("Paragraph {n} talks about gardening, tomatoes and the weather in spring. ")
            .repeat(30)
    };
    let text: String = (0..6).map(|n| format!("{}\n\n", paragraph(n))).collect();
    std::fs::write(docs.join("long.md"), &text).unwrap();
    let mut config = bench.config();
    config.code.clear();
    config.main.push(docs);
    let (writer, _) = store::Writer::open(
        &app::identity::Side::Main.dir(&bench.index),
        app::identity::store_config(""),
    )
    .unwrap();
    let main = app::identity::Side::Main.dir(&bench.index);
    let view = app::index_view::IndexView::open(&main).unwrap();
    let plan = crawl::Plan::new(&config);
    let source = FakeSource::new();
    let (mut indexer, _) = bench.indexer(source, FakeHost::new());
    indexer.writer = writer;
    indexer.view = view;
    indexer.plan = plan;
    bench.sync(&mut indexer);
    indexer.run().unwrap();
    drop(indexer);
    let mut searcher = Searcher::open(&main).unwrap();
    let found = searcher
        .search(&Query::new("gardening tomatoes", false))
        .unwrap();
    let chunks: usize = found.hits[0].info["chunks"].parse().unwrap();
    assert!(chunks > 1, "{:?}", found.hits[0].info);
}
