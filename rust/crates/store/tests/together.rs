//! Words that stand together: the NEAR query over a real (temporary) index, and when none is made.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use common::*;
use store::{Batch, NewContent, NewStretch, Reader, near_expression};
use tempfile::tempdir;

/// A content of stretches with the given texts; a text in `descriptions` is a model's description (first line 0).
fn doc(n: u64, texts: &[&str], descriptions: &[usize]) -> NewContent {
    NewContent {
        key: key(n),
        title: None,
        stretches: texts
            .iter()
            .enumerate()
            .map(|(i, t)| NewStretch {
                owed: false,
                first_line: if descriptions.contains(&i) {
                    0
                } else {
                    (i + 1) as u32
                },
                last_line: (i + 1) as u32,
                vector: Some(vector_for(t)),
                text: (*t).to_owned(),
            })
            .collect(),
    }
}

fn patterns(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| format!("\"{w}\"")).collect()
}

/// The files (by name) that earn the bonus for `expression`, over an index of the given documents.
fn together(docs: &[(&str, &[&str], &[usize])], expression: &str) -> Vec<String> {
    let dir = tempdir().unwrap();
    let mut w = open_writer(dir.path());
    let names: Vec<String> = docs
        .iter()
        .map(|(n, _, _)| format!("/Users/test/src/{n}.txt"))
        .collect();
    let seen_files: Vec<_> = names.iter().map(|p| seen(p, 1)).collect();
    w.see_files(&seen_files).unwrap();
    let batch = Batch {
        contents: docs
            .iter()
            .enumerate()
            .map(|(i, (_, texts, d))| doc(i as u64 + 1, texts, d))
            .collect(),
        files: names
            .iter()
            .enumerate()
            .map(|(i, p)| outcome(p, i as u64 + 1))
            .collect(),
    };
    w.commit(&batch).unwrap();
    drop(w);
    let mut r = Reader::open(dir.path(), FINGERPRINT).unwrap();
    let snap = r.snapshot().unwrap();
    let ids: Vec<i64> = names
        .iter()
        .map(|p| snap.file_by_path(p).unwrap().unwrap().id)
        .collect();
    let mut found: Vec<String> = snap
        .files_matching_together(expression, &ids)
        .unwrap()
        .into_iter()
        .map(|(f, _)| {
            let at = ids.iter().position(|i| *i == f).unwrap();
            docs[at].0.to_owned()
        })
        .collect();
    found.sort();
    found
}

#[test]
fn a_phrase_in_one_stretch_earns_the_bonus_and_the_same_words_scattered_do_not() {
    let expression = near_expression(&patterns(&["kiln", "glaze", "schedule"]), 10)
        .unwrap()
        .unwrap();
    let got = together(
        &[
            ("note", &["the kiln glaze schedule is on the door"], &[]),
            (
                "scattered",
                &[
                    "the kiln needs shelves and wash and care every single week of the year",
                    "a glaze goes on thin with three even coats and a damp sponge for the foot",
                    "the schedule is pinned by the sink",
                ],
                &[],
            ),
        ],
        &expression,
    );
    assert_eq!(got, ["note"]);
}

#[test]
fn words_with_one_stem_or_one_a_prefix_of_another_give_no_expression() {
    let same_stem = patterns(&["studio", "studios"]);
    assert_eq!(near_expression(&same_stem, 10).unwrap(), None);
    let twice = patterns(&["pottery", "pottery"]);
    assert_eq!(near_expression(&twice, 10).unwrap(), None);
    let prefix = vec!["\"pottery\"".to_owned(), "\"pot\"*".to_owned()];
    assert_eq!(near_expression(&prefix, 10).unwrap(), None);
    let prefix_first = vec!["\"pot\"*".to_owned(), "\"pottery\"".to_owned()];
    assert_eq!(near_expression(&prefix_first, 10).unwrap(), None);
    // Different words, and a prefix that does not cover the other, are fine.
    assert!(
        near_expression(&patterns(&["kiln", "glaze"]), 10)
            .unwrap()
            .is_some()
    );
    assert!(
        near_expression(&["\"kil\"*".to_owned(), "\"glaze\"".to_owned()], 10)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_stem_duplicate_would_have_matched_one_occurrence_and_so_no_expression_is_made() {
    // The reason for the rule: NEAR over two patterns of one stem matches a stretch that says the word once.
    let naive = "NEAR(\"studio\" \"studios\", 10)";
    let got = together(&[("once", &["the studio is open on friday"], &[])], naive);
    assert_eq!(got, ["once"]);
}

#[test]
fn a_description_never_earns_the_bonus() {
    let expression = near_expression(&patterns(&["kiln", "glaze"]), 10)
        .unwrap()
        .unwrap();
    let got = together(
        &[
            (
                "described",
                &[
                    "a model says: kiln glaze notes",
                    "plain words about wedging",
                ],
                &[0],
            ),
            ("own", &["kiln glaze notes"], &[]),
        ],
        &expression,
    );
    assert_eq!(got, ["own"]);
}

#[test]
fn a_word_that_is_not_a_plain_quoted_word_or_has_no_token_gives_no_expression() {
    for bad in ["\"\"", "kiln", "\"a\"b\"", "\"---\"", "\"NEAR(a b)\"x"] {
        let p = vec![bad.to_owned(), "\"glaze\"".to_owned()];
        assert_eq!(near_expression(&p, 10).unwrap(), None, "{bad}");
    }
    assert_eq!(near_expression(&patterns(&["kiln"]), 10).unwrap(), None);
}

#[test]
fn hostile_and_foreign_words_give_an_expression_or_none_never_an_error() {
    let words: &[&[&str]] = &[
        &["NEAR", "AND"],
        &["ইলিশ", "মাছ"],
        &["وصفة", "الكبسة"],
        &["東京", "旅行"],
        &["a*b", "c:d"],
    ];
    for pair in words {
        let p = patterns(pair);
        if let Some(expression) = near_expression(&p, 10).unwrap() {
            // An expression that was made must run.
            together(&[("x", &["nothing here"], &[])], &expression);
        }
    }
}
