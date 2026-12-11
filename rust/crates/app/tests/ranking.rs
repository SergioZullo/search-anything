//! Document ranking against what the original (Swift) engine answered on the same 30 files, recorded in
//! `fixtures/docs-swift.json`. Needs the model files, so it is ignored unless asked for:
//! `DIGUP_MODELS=<folder> cargo test -p search-anything-engine --test ranking -- --ignored`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_search-anything-engine")
}

#[test]
#[ignore = "needs the model files (DIGUP_MODELS)"]
fn twenty_questions_over_thirty_documents_answer_as_the_original_did() {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let scratch = tempfile::tempdir().unwrap();
    let index = scratch.path().join("index");
    let indexed = Command::new(bin())
        .args(["index", "--index"])
        .arg(&index)
        .arg(here.join("docs"))
        .output()
        .unwrap();
    assert!(indexed.status.success(), "{indexed:?}");
    let recorded: Value =
        serde_json::from_slice(&std::fs::read(here.join("docs-swift.json")).unwrap()).unwrap();
    let mut worst = 0.0f64;
    for case in recorded["queries"].as_array().unwrap() {
        let query = case["query"].as_str().unwrap();
        let found = Command::new(bin())
            .args(["search", "--json", "-n", "10", "--index"])
            .arg(&index)
            .arg(query)
            .output()
            .unwrap();
        assert!(found.status.success(), "{query}: {found:?}");
        let hits: Value = serde_json::from_slice(&found.stdout).unwrap();
        let ours: Vec<String> = hits
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                std::path::Path::new(h["path"].as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        let theirs: Vec<&str> = case["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["file"].as_str().unwrap())
            .collect();
        assert_eq!(ours, theirs, "{query}");
        let locs: Vec<Option<f64>> = hits
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["loc"].as_f64())
            .collect();
        let their_locs: Vec<Option<f64>> = case["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["loc"].as_f64())
            .collect();
        assert_eq!(locs, their_locs, "{query}: chunk numbers");
        for (a, b) in hits
            .as_array()
            .unwrap()
            .iter()
            .zip(case["hits"].as_array().unwrap())
        {
            worst = worst.max((a["score"].as_f64().unwrap() - b["score"].as_f64().unwrap()).abs());
        }
    }
    // Measured 0.0013 on 2026-12-11; the model's half-precision numbers differ a little by batch.
    assert!(worst < 0.005, "scores differ by {worst}");
}
