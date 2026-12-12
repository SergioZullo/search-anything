//! What the store promises, one test each. The tests of killing and of two processes are in `kill.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::*;
use outline::{Incomplete, Kind};
use std::path::Path;
use symbols::{ContentKey, Error, Put, Reader, Status, Writer};
use tempfile::tempdir;

fn writer(dir: &Path) -> Writer {
    Writer::open(dir, config()).unwrap().0
}

fn put_one(w: &mut Writer, k: &ContentKey, o: &outline::Outline) -> Put {
    w.put(&[(k, o)]).unwrap().remove(0)
}

fn names(found: &symbols::Found) -> Vec<String> {
    found
        .hits
        .iter()
        .map(|h| h.qualified_name.clone())
        .collect()
}

// --- the round trip -------------------------------------------------------------------------------------------------

#[test]
fn an_outline_comes_back_byte_for_byte() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    for (name, _, o) in samples() {
        let k = sample_key(&name);
        assert_eq!(put_one(&mut w, &k, &o), Put::Stored, "{name}");
        let back = w.get(&k).unwrap().expect(&name);
        assert_eq!(back, o, "{name}");
        assert_eq!(
            serde_json::to_string(&back).unwrap(),
            serde_json::to_string(&o).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn an_outline_is_the_same_after_the_file_is_opened_again_by_a_reader() {
    let dir = tempdir().unwrap();
    let all = samples();
    {
        let mut w = writer(dir.path());
        for (name, _, o) in &all {
            put_one(&mut w, &sample_key(name), o);
        }
    }
    let r = Reader::open(dir.path(), config()).unwrap();
    for (name, _, o) in &all {
        assert_eq!(&r.get(&sample_key(name)).unwrap().unwrap(), o, "{name}");
    }
}

#[test]
fn awkward_values_survive() {
    // empty text, an empty string in a list, a missing and a present body line, text with the characters that separate
    // things elsewhere, big numbers, and every reason an outline can be stored with.
    let mut o = make_outline(1);
    o.symbols[0].signature = String::new();
    o.symbols[0].doc = "a\u{0}b\u{1f}c\n\r\n日本語 \u{1F600}\"'%_".into();
    o.symbols[0].bases = vec![String::new(), "x".into(), String::new()];
    o.symbols[0].attributes = vec![];
    o.symbols[0].modifiers = vec![String::new()];
    o.symbols[0].body_first_line = Some(u32::MAX);
    o.symbols[0].first_line = 0;
    o.lines = u32::MAX;
    o.errors = u32::MAX;
    o.error_bytes = u32::MAX;
    o.imports = vec![];
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    put_one(&mut w, &key(1), &o);
    assert_eq!(w.get(&key(1)).unwrap().unwrap(), o);
    for (i, why) in [
        Incomplete::TextTooLong,
        Incomplete::TooManySymbols,
        Incomplete::TooDeep,
        Incomplete::NoParser,
    ]
    .into_iter()
    .enumerate()
    {
        let mut o = make_outline(10 + i as u64);
        o.complete = false;
        o.why = Some(why);
        let k = key(10 + i as u64);
        assert_eq!(put_one(&mut w, &k, &o), Put::Stored, "{why:?}");
        assert_eq!(w.get(&k).unwrap().unwrap(), o, "{why:?}");
    }
    let empty = outline::Outline {
        complete: true,
        ..Default::default()
    };
    put_one(&mut w, &key(2), &empty);
    assert_eq!(w.get(&key(2)).unwrap().unwrap(), empty);
}

#[test]
fn put_again_replaces() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    put_one(&mut w, &key(3), &make_outline(5));
    put_one(&mut w, &key(3), &make_outline(4));
    assert_eq!(w.get(&key(3)).unwrap().unwrap(), make_outline(4));
    assert_eq!(w.stats().unwrap().outlines, 1);
    assert_eq!(
        w.stats().unwrap().symbols,
        make_outline(4).symbols.len() as u64
    );
    verify_numbers_are_in_keywords(&w, 4, 3);
}

fn verify_numbers_are_in_keywords(w: &Writer, n: u64, _k: u64) {
    let found = w.search(&[&format!("marker{n}service")], 50).unwrap();
    assert!(!found.hits.is_empty());
    let old = w.search(&["marker5service"], 50).unwrap();
    assert!(old.hits.is_empty(), "the replaced outline's words are gone");
}

#[test]
fn a_reader_of_nothing_says_so_and_makes_nothing() {
    let dir = tempdir().unwrap();
    assert!(matches!(
        Reader::open(dir.path(), config()),
        Err(Error::NotFound(_))
    ));
    assert!(!dir.path().join("symbols.sqlite").exists());
}

// --- needs, versions, tries -----------------------------------------------------------------------------------------

#[test]
fn needs_lists_what_has_no_outline() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    put_one(&mut w, &key(1), &make_outline(1));
    let keys = [key(0), key(1), key(2)];
    assert_eq!(w.needs(&keys).unwrap(), vec![0, 2]);
    assert_eq!(w.status(&key(1)).unwrap(), Status::Outlined);
    assert_eq!(w.status(&key(0)).unwrap(), Status::Unknown);
}

#[test]
fn a_new_outline_version_makes_needs_say_yes_again() {
    let dir = tempdir().unwrap();
    {
        let mut w = writer(dir.path());
        put_one(&mut w, &key(1), &make_outline(1));
        assert!(w.needs(&[key(1)]).unwrap().is_empty());
    }
    let (mut w, _) = Writer::open(
        dir.path(),
        symbols::Config {
            outline_version: VERSION + 1,
        },
    )
    .unwrap();
    assert_eq!(
        w.needs(&[key(1)]).unwrap(),
        vec![0],
        "the old row is not an answer"
    );
    assert!(w.get(&key(1)).unwrap().is_none());
    assert!(w.search(&["marker1service"], 10).unwrap().hits.is_empty());
    put_one(&mut w, &key(1), &make_outline(1));
    assert!(w.needs(&[key(1)]).unwrap().is_empty());
    // The first outline stays until the other one is put (the same key), and collect takes the rest.
    assert_eq!(w.stats().unwrap().stale_outlines, 0);
}

#[test]
fn stale_versions_wait_for_collect() {
    let dir = tempdir().unwrap();
    {
        let mut w = writer(dir.path());
        put_one(&mut w, &key(1), &make_outline(1));
        put_one(&mut w, &key(2), &make_outline(2));
    }
    let (mut w, _) = Writer::open(
        dir.path(),
        symbols::Config {
            outline_version: VERSION + 1,
        },
    )
    .unwrap();
    assert_eq!(w.stats().unwrap().stale_outlines, 2);
    let report = w.collect([key(1), key(2)]).unwrap();
    assert_eq!(report.outlines, 2);
    assert_eq!(w.stats().unwrap().stale_outlines, 0);
    assert_eq!(w.stats().unwrap().symbols, 0);
}

#[test]
fn outlines_that_depend_on_the_clock_are_never_stored() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    for why in [Incomplete::ParseTimeout, Incomplete::WalkTimeout] {
        let k = key(match why {
            Incomplete::ParseTimeout => 1,
            _ => 2,
        });
        let mut o = make_outline(9);
        o.why = Some(why);
        o.complete = false;
        assert_eq!(put_one(&mut w, &k, &o), Put::Retry { tries: 1 }, "{why:?}");
        assert!(w.get(&k).unwrap().is_none(), "{why:?}");
        assert_eq!(
            w.needs(std::slice::from_ref(&k)).unwrap(),
            vec![0],
            "still wanted"
        );
    }
    assert_eq!(w.stats().unwrap().outlines, 0);
    assert_eq!(w.stats().unwrap().symbols, 0);
}

#[test]
fn a_content_that_times_out_three_times_is_given_up_on_with_its_reason() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let k = key(1);
    let slow = |why| incomplete(why);
    assert_eq!(
        put_one(&mut w, &k, &slow(Incomplete::ParseTimeout)),
        Put::Retry { tries: 1 }
    );
    assert_eq!(w.status(&k).unwrap(), Status::Trying { tries: 1 });
    assert_eq!(
        w.failed(&k, Incomplete::WalkTimeout).unwrap(),
        Put::Retry { tries: 2 }
    );
    assert_eq!(
        put_one(&mut w, &k, &slow(Incomplete::ParseTimeout)),
        Put::GaveUp {
            reason: Incomplete::ParseTimeout
        }
    );
    assert_eq!(
        w.status(&k).unwrap(),
        Status::NotOutlined {
            reason: Incomplete::ParseTimeout
        }
    );
    assert!(
        w.needs(std::slice::from_ref(&k)).unwrap().is_empty(),
        "no caller loops on it"
    );
    assert!(w.get(&k).unwrap().is_none());
    assert_eq!(w.stats().unwrap().not_outlined, 1);
    // It is still given up on after the file is opened again...
    drop(w);
    let w = writer(dir.path());
    assert!(w.needs(std::slice::from_ref(&k)).unwrap().is_empty());
    // ...but not at another outline version.
    drop(w);
    let (w, _) = Writer::open(
        dir.path(),
        symbols::Config {
            outline_version: VERSION + 1,
        },
    )
    .unwrap();
    assert_eq!(w.needs(&[k]).unwrap(), vec![0]);
}

#[test]
fn a_cancelled_outline_is_neither_stored_nor_counted() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let k = key(1);
    for _ in 0..5 {
        assert_eq!(
            put_one(&mut w, &k, &incomplete(Incomplete::Cancelled)),
            Put::Cancelled
        );
    }
    assert_eq!(w.status(&k).unwrap(), Status::Unknown);
    assert_eq!(w.needs(&[k]).unwrap(), vec![0]);
}

#[test]
fn a_stored_outline_ends_its_tries() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let k = key(1);
    w.failed(&k, Incomplete::ParseTimeout).unwrap();
    put_one(&mut w, &k, &make_outline(1));
    assert_eq!(w.status(&k).unwrap(), Status::Outlined);
    assert_eq!(w.stats().unwrap().trying, 0);
}

// --- a batch --------------------------------------------------------------------------------------------------------

#[test]
fn a_batch_is_one_commit_and_each_item_says_what_became_of_it() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (a, b, c) = (
        make_outline(1),
        incomplete(Incomplete::ParseTimeout),
        make_outline(3),
    );
    let (ka, kb, kc) = (key(1), key(2), key(3));
    let out = w.put(&[(&ka, &a), (&kb, &b), (&kc, &c)]).unwrap();
    assert_eq!(out, vec![Put::Stored, Put::Retry { tries: 1 }, Put::Stored]);
    assert_eq!(w.stats().unwrap().outlines, 2);
}

#[test]
fn a_batch_over_the_limit_is_refused_whole() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let o = make_outline(1);
    let keys: Vec<ContentKey> = (0..symbols::MAX_BATCH_OUTLINES as u64 + 1)
        .map(key)
        .collect();
    let items: Vec<_> = keys.iter().map(|k| (k, &o)).collect();
    assert!(matches!(w.put(&items), Err(Error::Invalid(_))));
    assert_eq!(w.stats().unwrap().outlines, 0);
}

#[test]
fn an_outline_that_is_too_big_or_makes_no_sense_is_refused_whole() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let good = make_outline(1);
    let mut huge = make_outline(2);
    huge.symbols[0].doc = "x".repeat(symbols::MAX_SYMBOL_BYTES + 1);
    let mut orphan = make_outline(3);
    orphan.symbols[1].parent = Some(5);
    let mut many = make_outline(4);
    many.symbols = vec![many.symbols[0].clone(); outline::MAX_SYMBOLS + 1];
    for bad in [&huge, &orphan, &many] {
        let (kg, kb) = (key(1), key(9));
        let r = w.put(&[(&kg, &good), (&kb, bad)]);
        assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    }
    assert_eq!(
        w.stats().unwrap().outlines,
        0,
        "the good one went with the bad"
    );
}

#[test]
fn needs_is_bounded() {
    let dir = tempdir().unwrap();
    let w = writer(dir.path());
    let keys: Vec<ContentKey> = (0..symbols::MAX_NEEDS_KEYS as u64 + 1).map(key).collect();
    assert!(matches!(w.needs(&keys), Err(Error::Invalid(_))));
    assert_eq!(
        w.needs(&keys[..symbols::MAX_NEEDS_KEYS]).unwrap().len(),
        symbols::MAX_NEEDS_KEYS
    );
}

// --- symbol_at ------------------------------------------------------------------------------------------------------

fn orders() -> (ContentKey, outline::Outline) {
    let all = samples();
    let (name, _, o) = all.into_iter().find(|(n, _, _)| n == "orders.cs").unwrap();
    (sample_key(&name), o)
}

#[test]
fn symbol_at_gives_the_innermost_symbol() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    let at = |line| w.symbol_at(&k, line).unwrap();
    // Inside the local function CanCancel (89-92), inside CancelAsync (85-98), inside OrderService (40-121).
    let s = at(90).unwrap();
    assert_eq!(
        s.qualified_name,
        "Acme.Orders.OrderService.CancelAsync.CanCancel"
    );
    assert_eq!(
        (s.kind, s.first_line, s.last_line),
        (Kind::LocalFunction, 89, 92)
    );
    assert_eq!(s.ordinal, 22);
    // In CancelAsync but outside the local function.
    let s = at(86).unwrap();
    assert_eq!(s.qualified_name, "Acme.Orders.OrderService.CancelAsync");
    assert_eq!(s.kind, Kind::Method);
    // On the line a one-line symbol sits on.
    assert_eq!(at(17).unwrap().qualified_name, "Acme.Orders.IPriced.Price");
}

#[test]
fn count_spans_counts_the_symbols_of_a_kind_that_are_long_enough() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    let expect = |min: u32| {
        o.symbols
            .iter()
            .filter(|s| s.kind == Kind::Method && s.last_line - s.first_line + 1 >= min)
            .count() as u64
    };
    assert!(
        expect(1) > expect(3),
        "the sample has methods under three lines"
    );
    assert_eq!(w.count_spans(&k, Kind::Method, 3).unwrap(), expect(3));
    assert_eq!(w.count_spans(&k, Kind::Method, 1).unwrap(), expect(1));
    assert_eq!(
        w.count_spans(&key(999_999), Kind::Method, 1).unwrap(),
        0,
        "no outline"
    );
}

#[test]
fn symbol_at_between_symbols_gives_what_holds_the_line() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    // Line 36 is blank, between OrderChanged and OrderService: only the namespace holds it.
    assert_eq!(
        w.symbol_at(&k, 36).unwrap().unwrap().qualified_name,
        "Acme.Orders"
    );
    // A blank line inside the region Pricing (55-80), between its members, and one after it.
    assert_eq!(
        w.symbol_at(&k, 56).unwrap().unwrap().qualified_name,
        "Acme.Orders.OrderService.Pricing"
    );
    assert_eq!(
        w.symbol_at(&k, 81).unwrap().unwrap().qualified_name,
        "Acme.Orders.OrderService"
    );
    assert_eq!(
        w.symbol_at(&k, 101).unwrap().unwrap().qualified_name,
        "Acme.Orders.OrderService"
    );
}

#[test]
fn symbol_at_outside_the_symbols_is_none() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    assert!(w.symbol_at(&k, 1).unwrap().is_none(), "the using lines");
    assert!(w.symbol_at(&k, 0).unwrap().is_none());
    assert!(w.symbol_at(&k, 100_000).unwrap().is_none());
    assert!(
        w.symbol_at(&key(77), 50).unwrap().is_none(),
        "a content not stored"
    );
}

#[test]
fn symbol_at_prefers_the_narrower_symbol_and_then_the_later_one() {
    // A region overlaps the members it holds without being their parent (outline's `Region`): the member is the answer.
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    // The region Events (48-53) holds the event Changed (51-51).
    assert_eq!(w.symbol_at(&k, 51).unwrap().unwrap().kind, Kind::Event);
    assert_eq!(w.symbol_at(&k, 49).unwrap().unwrap().kind, Kind::Region);
    // Two symbols of the same extent: the later one, which is the one inside.
    let mut same = make_outline(1);
    same.symbols = vec![same.symbols[0].clone(), same.symbols[0].clone()];
    same.symbols[1].parent = Some(0);
    same.symbols[1].qualified_name.push_str(".Inner");
    same.symbols[1].name = "Inner".into();
    let k2 = key(5);
    put_one(&mut w, &k2, &same);
    assert_eq!(w.symbol_at(&k2, 3).unwrap().unwrap().ordinal, 1);
}

#[test]
fn symbol_at_uses_the_index_not_a_scan_of_the_table() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let (k, o) = orders();
    put_one(&mut w, &k, &o);
    drop(w);
    let conn = rusqlite::Connection::open(dir.path().join("symbols.sqlite")).unwrap();
    let plan: Vec<String> = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT ordinal FROM symbols WHERE outline = 1 AND first_line <= 50 AND last_line >= 50",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(plan.iter().any(|p| p.contains("symbols_lines")), "{plan:?}");
}

// --- search ---------------------------------------------------------------------------------------------------------

fn sample_store(dir: &Path) -> Writer {
    let mut w = writer(dir);
    for (name, _, o) in samples() {
        put_one(&mut w, &sample_key(&name), &o);
    }
    w
}

#[test]
fn symbols_named_for_the_word_rank_above_symbols_whose_doc_has_it() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    let found = w.search(&["cancel"], 10).unwrap();
    let list = names(&found);
    // Names that stem to "cancel": the enum member Cancelled, Python's `cancel` (twice: the class has two of them in
    // the samples), C#'s CancelAsync and CanCancel. All of them are ahead of the classes whose doc says "cancels".
    let last_name = list
        .iter()
        .rposition(|n| n.to_lowercase().contains("cancel"))
        .unwrap();
    let first_doc_only = list
        .iter()
        .position(|n| n.ends_with("OrderService"))
        .unwrap();
    assert!(last_name < first_doc_only, "{list:?}");
    assert!(
        list[..3].iter().any(|n| n == "OrderService.cancel"),
        "{list:?}"
    );
}

#[test]
fn a_camel_case_name_is_found_whole_and_by_its_parts() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    for query in ["CancelAsync", "cancelasync", "cancel async"] {
        let words: Vec<&str> = query.split(' ').collect();
        let found = w.search(&words, 3).unwrap();
        assert_eq!(
            found.hits[0].qualified_name,
            "Acme.Orders.OrderService.CancelAsync",
            "{query}: {:?}",
            names(&found)
        );
    }
}

#[test]
fn a_name_match_outranks_a_doc_match_and_a_doc_match_is_found() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    // `Price` is the name of methods; "price" is also in the docs of the interface method and in OrderService's.
    let found = w.search(&["pricing"], 20).unwrap();
    let list = names(&found);
    let at = |q: &str| list.iter().position(|n| n == q);
    let region = at("Acme.Orders.OrderService.Pricing").expect("the region named Pricing");
    let service = at("Acme.Orders.OrderService").expect("OrderService, whose doc says pricing");
    assert!(region < service, "{list:?}");
    // A word only a doc has finds the symbol the doc is on.
    let found = w.search(&["waiting", "payment"], 5).unwrap();
    assert_eq!(
        found.hits[0].qualified_name,
        "Acme.Orders.OrderState.Pending"
    );
}

#[test]
fn more_matched_words_rank_higher() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    let found = w.search(&["cancels", "order", "shipped"], 5).unwrap();
    assert_eq!(
        found.hits[0].qualified_name,
        "Acme.Orders.OrderService.CancelAsync",
        "{:?}",
        names(&found)
    );
}

#[test]
fn a_hit_says_where_the_symbol_is() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    let found = w.search(&["cancelasync"], 1).unwrap();
    let hit = &found.hits[0];
    assert_eq!(hit.key, sample_key("orders.cs"));
    assert_eq!(
        (hit.ordinal, hit.kind, hit.first_line, hit.last_line),
        (21, Kind::Method, 85, 98)
    );
    assert!(hit.score > 0.0);
}

#[test]
fn scores_go_down_the_list() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    let found = w.search(&["order", "service"], 30).unwrap();
    assert!(found.hits.len() > 5);
    assert!(found.hits.windows(2).all(|p| p[0].score >= p[1].score));
}

#[test]
fn the_limit_is_kept_and_bounded() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    assert_eq!(w.search(&["order"], 3).unwrap().hits.len(), 3);
    assert!(matches!(w.search(&["order"], 0), Err(Error::Invalid(_))));
    assert!(matches!(
        w.search(&["order"], symbols::MAX_SEARCH_LIMIT + 1),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn what_a_person_types_is_never_syntax() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    for words in [
        vec!["AND"],
        vec!["OR", "NOT"],
        vec!["cancel*"],
        vec!["name:cancel"],
        vec!["-cancel"],
        vec!["\"cancel"],
        vec!["NEAR(cancel order)"],
        vec!["("],
        vec!["^cancel"],
        vec!["a\u{0}b"],
        vec![""],
        vec![],
    ] {
        let r = w.search(&words, 5);
        assert!(r.is_ok(), "{words:?}: {r:?}");
    }
    // "-cancel" is the word cancel, not "not cancel".
    assert!(!w.search(&["-cancel"], 5).unwrap().hits.is_empty());
    assert!(w.search(&[], 5).unwrap().hits.is_empty());
}

#[test]
fn too_many_words_are_cut_and_it_says_so() {
    let dir = tempdir().unwrap();
    let w = sample_store(dir.path());
    let words: Vec<String> = (0..symbols::MAX_QUERY_WORDS + 4)
        .map(|i| format!("w{i}"))
        .collect();
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    assert!(w.search(&refs, 5).unwrap().cut);
    assert!(!w.search(&["order"], 5).unwrap().cut);
}

#[test]
fn the_tokenizer_is_the_stores() {
    assert_eq!(symbols::TOKENIZER, store::TOKENIZER);
}

// --- collect --------------------------------------------------------------------------------------------------------

#[test]
fn collect_keeps_only_the_listed_contents() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    for n in 0..20 {
        put_one(&mut w, &key(n), &make_outline(n));
    }
    w.failed(&key(100), Incomplete::ParseTimeout).unwrap();
    w.failed(&key(101), Incomplete::ParseTimeout).unwrap();
    let kept: Vec<ContentKey> = (0..20).filter(|n| n % 3 == 0).map(key).collect();
    let report = w.collect(kept.iter().cloned().chain([key(101)])).unwrap();
    assert_eq!(report.outlines, 13);
    assert_eq!(
        report.failures, 1,
        "the tries of a content no longer referenced go too"
    );
    for n in 0..20 {
        assert_eq!(w.get(&key(n)).unwrap().is_some(), n % 3 == 0, "{n}");
        // Its words too.
        let found = w.search(&[&format!("marker{n}service")], 5).unwrap();
        assert_eq!(!found.hits.is_empty(), n % 3 == 0, "{n}");
    }
    assert_eq!(w.status(&key(101)).unwrap(), Status::Trying { tries: 1 });
    assert_eq!(w.status(&key(100)).unwrap(), Status::Unknown);
    let kept_symbols: usize = (0..20)
        .filter(|n| n % 3 == 0)
        .map(|n| make_outline(n).symbols.len())
        .sum();
    assert_eq!(w.stats().unwrap().symbols as usize, kept_symbols);
    drop(w);
    assert_eq!(verify_file(dir.path()), 7);
}

#[test]
fn collect_with_an_empty_list_empties_the_file_and_gives_the_space_back() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    for n in 0..200 {
        put_one(&mut w, &key(n), &make_outline(n));
    }
    let before = w.stats().unwrap();
    w.collect(std::iter::empty::<ContentKey>()).unwrap();
    let after = w.stats().unwrap();
    assert_eq!((after.outlines, after.symbols), (0, 0));
    assert!(
        after.file_bytes < before.file_bytes / 2,
        "{} then {}",
        before.file_bytes,
        after.file_bytes
    );
}

#[test]
fn collect_takes_many_chunks_and_a_long_list() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let total = symbols::COLLECT_CHUNK as u64 * 2 + 30;
    for n in 0..total {
        put_one(&mut w, &key(n), &make_outline(n));
    }
    let keep: Vec<ContentKey> = (0..symbols::KEEP_BATCH as u64 + 10)
        .map(|n| key(n + total - 5))
        .collect();
    let report = w.collect(keep).unwrap();
    assert_eq!(report.outlines, total - 5);
    assert_eq!(w.stats().unwrap().outlines, 5);
}

// --- damage ---------------------------------------------------------------------------------------------------------

fn engine_stand_in(dir: &Path) -> Vec<u8> {
    let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(dir.join("engine.sqlite"), &bytes).unwrap();
    bytes
}

fn set_aside_folders(dir: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("symbols-set-aside-")
        })
        .collect()
}

#[test]
fn a_file_that_is_not_a_database_is_set_aside_and_made_again() {
    let dir = tempdir().unwrap();
    let engine = engine_stand_in(dir.path());
    std::fs::write(
        dir.path().join("symbols.sqlite"),
        b"this is not a database at all, not even close",
    )
    .unwrap();
    let (mut w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.created);
    let moved = report.set_aside.expect("it was set aside");
    assert_eq!(
        std::fs::read(moved.join("symbols.sqlite")).unwrap(),
        b"this is not a database at all, not even close"
    );
    put_one(&mut w, &key(1), &make_outline(1));
    assert_eq!(w.get(&key(1)).unwrap().unwrap(), make_outline(1));
    assert_eq!(
        std::fs::read(dir.path().join("engine.sqlite")).unwrap(),
        engine
    );
}

#[test]
fn a_file_with_a_page_damaged_in_the_middle_is_set_aside_and_made_again() {
    let dir = tempdir().unwrap();
    let engine = engine_stand_in(dir.path());
    {
        let mut w = writer(dir.path());
        for n in 0..300 {
            put_one(&mut w, &key(n), &make_outline(n));
        }
    }
    // Everything is in the main file after a close; spoil a stretch in the middle of it.
    let path = dir.path().join("symbols.sqlite");
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 40_000);
    let mid = bytes.len() / 2;
    for b in &mut bytes[mid..mid + 8192] {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();
    // The last stop was not a clean one: a log with something in it was left behind.
    std::fs::write(dir.path().join("symbols.sqlite-wal"), vec![7u8; 64]).unwrap();
    let (mut w, report) = Writer::open(dir.path(), config()).unwrap();
    let moved = report
        .set_aside
        .expect("damage in the middle is found when it is opened after an unclean stop");
    assert!(moved.join("symbols.sqlite").exists());
    assert_eq!(w.stats().unwrap().outlines, 0);
    assert_eq!(w.needs(&[key(1)]).unwrap(), vec![0]);
    put_one(&mut w, &key(1), &make_outline(1));
    assert_eq!(
        std::fs::read(dir.path().join("engine.sqlite")).unwrap(),
        engine
    );
}

#[test]
fn a_reader_of_a_damaged_file_says_so_and_moves_nothing() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("symbols.sqlite"), vec![0x41u8; 9000]).unwrap();
    let r = Reader::open(dir.path(), config());
    assert!(matches!(r, Err(ref e) if e.is_corrupt()), "{:?}", r.err());
    assert!(dir.path().join("symbols.sqlite").exists());
    assert!(set_aside_folders(dir.path()).is_empty());
}

#[test]
fn a_file_of_a_newer_version_is_left_alone() {
    let dir = tempdir().unwrap();
    drop(writer(dir.path()));
    let path = dir.path().join("symbols.sqlite");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", symbols::SCHEMA_VERSION + 1)
            .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::NewerVersion { .. })
    ));
    assert!(matches!(
        Reader::open(dir.path(), config()),
        Err(Error::NewerVersion { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(set_aside_folders(dir.path()).is_empty());
}

#[test]
fn a_file_the_caller_knows_is_damaged_is_set_aside_with_its_log_files_and_made_again() {
    let dir = tempdir().unwrap();
    {
        let mut w = writer(dir.path());
        let (k, o) = (key(1), make_outline(1));
        put_one(&mut w, &k, &o);
    }
    let (w, report) = Writer::open_replacing(dir.path(), config()).unwrap();
    let moved = report.set_aside.expect("it was set aside");
    assert!(report.created);
    assert!(moved.join("symbols.sqlite").is_file());
    assert_eq!(w.stats().unwrap().outlines, 0, "a new file");
}

#[test]
fn a_file_of_an_older_version_is_set_aside() {
    let dir = tempdir().unwrap();
    drop(writer(dir.path()));
    {
        let conn = rusqlite::Connection::open(dir.path().join("symbols.sqlite")).unwrap();
        conn.pragma_update(None, "user_version", symbols::SCHEMA_VERSION - 1)
            .unwrap();
    }
    let (_, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.set_aside.is_some());
}

#[test]
fn only_the_newest_set_aside_folders_are_kept() {
    let dir = tempdir().unwrap();
    for i in 0..(symbols::MAX_SET_ASIDE + 3) {
        std::fs::write(dir.path().join("symbols.sqlite"), vec![i as u8; 5000]).unwrap();
        let (w, report) = Writer::open(dir.path(), config()).unwrap();
        assert!(report.set_aside.is_some());
        drop(w);
        // Time is in the name in whole seconds; a folder made in the same second gets a number.
        std::fs::remove_file(dir.path().join("symbols.sqlite")).ok();
    }
    assert_eq!(set_aside_folders(dir.path()).len(), symbols::MAX_SET_ASIDE);
}

#[test]
fn the_stores_lock_file_is_not_this_ones() {
    let dir = tempdir().unwrap();
    let theirs = std::fs::File::create(dir.path().join("writer.lock")).unwrap();
    theirs.lock().unwrap();
    let w = Writer::open(dir.path(), config());
    assert!(w.is_ok(), "{:?}", w.err());
}

#[test]
fn engine_sqlite_is_never_opened() {
    let dir = tempdir().unwrap();
    let engine = engine_stand_in(dir.path());
    let mut w = writer(dir.path());
    for n in 0..30 {
        put_one(&mut w, &key(n), &make_outline(n));
    }
    w.collect([key(1)]).unwrap();
    drop(w);
    assert_eq!(
        std::fs::read(dir.path().join("engine.sqlite")).unwrap(),
        engine
    );
    assert!(!dir.path().join("engine.sqlite-wal").exists());
}

#[test]
fn a_second_writer_in_one_process_is_refused_and_readers_are_not() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::WriterBusy)
    ));
    put_one(&mut w, &key(1), &make_outline(1));
    let r = Reader::open(dir.path(), config()).unwrap();
    assert!(
        r.get(&key(1)).unwrap().is_some(),
        "a reader sees what is committed"
    );
    put_one(&mut w, &key(2), &make_outline(2));
    assert!(
        r.get(&key(2)).unwrap().is_some(),
        "and what is committed after it opened"
    );
}

// --- what the audit found -------------------------------------------------------------------------------------------

fn within(seconds: u64, what: &'static str, work: impl FnOnce() + Send + 'static) {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    assert!(
        wait.recv_timeout(std::time::Duration::from_secs(seconds))
            .is_ok(),
        "{what} did not finish in {seconds} s"
    );
}

fn auto_vacuum_of(dir: &Path) -> i64 {
    let conn = rusqlite::Connection::open(dir.join("symbols.sqlite")).unwrap();
    conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn collect_finishes_on_a_file_that_was_there_empty() {
    let dir = tempdir().unwrap();
    std::fs::File::create(dir.path().join("symbols.sqlite")).unwrap();
    let path = dir.path().to_owned();
    within(30, "collect on a file that existed empty", move || {
        let mut w = writer(&path);
        for n in 0..200 {
            put_one(&mut w, &key(n), &make_outline(n));
        }
        w.collect(std::iter::empty::<ContentKey>()).unwrap();
        assert_eq!(w.stats().unwrap().outlines, 0);
    });
    assert_eq!(auto_vacuum_of(dir.path()), 2);
}

#[test]
fn a_file_that_gives_pages_back_in_no_way_is_set_aside() {
    let dir = tempdir().unwrap();
    drop(writer(dir.path()));
    {
        let conn = rusqlite::Connection::open(dir.path().join("symbols.sqlite")).unwrap();
        conn.execute_batch("PRAGMA auto_vacuum = 0; VACUUM;")
            .unwrap();
        assert_eq!(
            conn.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let (_w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.set_aside.is_some(), "{report:?}");
    assert_eq!(auto_vacuum_of(dir.path()), 2);
}

fn one_symbol(n: u64) -> outline::Outline {
    let mut o = make_outline(n);
    o.symbols.truncate(1);
    o
}

/// Time of `collect` that keeps `kept` outlines at the front of the file and drops as many after them.
fn collect_time(kept: u64) -> std::time::Duration {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    let outlines: Vec<_> = (0..2 * kept).map(one_symbol).collect();
    let keys: Vec<ContentKey> = (0..2 * kept).map(key).collect();
    for chunk in 0..(2 * kept).div_ceil(200) {
        let range = (chunk * 200) as usize..((chunk + 1) * 200).min(2 * kept) as usize;
        let items: Vec<_> = keys[range.clone()].iter().zip(&outlines[range]).collect();
        w.put(&items).unwrap();
    }
    let started = std::time::Instant::now();
    let report = w.collect(keys[..kept as usize].iter()).unwrap();
    let took = started.elapsed();
    assert_eq!(report.outlines, kept);
    took
}

#[test]
fn collect_takes_time_in_step_with_the_number_of_outlines() {
    // Four times the outlines should take about four times as long; a scan that starts again from the front for
    // every chunk takes sixteen. Bound at seven: loose enough for a busy computer, tight enough for the square.
    let small = collect_time(10_000);
    let large = collect_time(40_000);
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(0.001);
    assert!(
        ratio < 7.0,
        "4x the outlines took {ratio:.1}x as long ({small:?}, {large:?})"
    );
}

#[test]
fn a_clean_stop_is_not_checked_page_by_page_at_the_next_open() {
    let dir = tempdir().unwrap();
    {
        let mut w = writer(dir.path());
        for n in 0..300 {
            put_one(&mut w, &key(n), &make_outline(n));
        }
    }
    assert!(
        !dir.path().join("symbols.sqlite-wal").exists(),
        "a clean close leaves no log"
    );
    let path = dir.path().join("symbols.sqlite");
    let mut bytes = std::fs::read(&path).unwrap();
    let mid = bytes.len() / 2;
    for b in &mut bytes[mid..mid + 8192] {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();
    // The cost of checking every page is kept for the opens that follow a kill; damage met later shows as an error
    // from the call that meets it, and the next unclean open sets the file aside.
    let (_w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.set_aside.is_none(), "{report:?}");
}

fn outline_ids(dir: &Path) -> Vec<i64> {
    let conn = rusqlite::Connection::open(dir.join("symbols.sqlite")).unwrap();
    conn.prepare("SELECT id FROM outlines ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn an_outline_number_is_never_given_again() {
    let dir = tempdir().unwrap();
    let mut w = writer(dir.path());
    put_one(&mut w, &key(1), &make_outline(1));
    let first = outline_ids(dir.path());
    w.collect(std::iter::empty::<ContentKey>()).unwrap();
    put_one(&mut w, &key(2), &make_outline(2));
    let second = outline_ids(dir.path());
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_ne!(
        first, second,
        "a number that was taken out is not used for the next outline"
    );
}

#[test]
fn a_binary_of_an_older_version_leaves_the_newer_rows_alone() {
    let dir = tempdir().unwrap();
    let newer = symbols::Config {
        outline_version: VERSION + 1,
    };
    {
        let (mut w, _) = Writer::open(dir.path(), newer).unwrap();
        put_one(&mut w, &key(1), &make_outline(1));
        put_one(&mut w, &key(2), &make_outline(2));
        w.failed(&key(3), Incomplete::ParseTimeout).unwrap();
    }
    let mut old = writer(dir.path());
    put_one(&mut old, &key(1), &make_outline(5));
    old.collect([key(1)]).unwrap();
    drop(old);
    let (w, _) = Writer::open(dir.path(), newer).unwrap();
    assert_eq!(
        w.get(&key(1)).unwrap().unwrap(),
        make_outline(1),
        "put by the older one"
    );
    assert_eq!(
        w.get(&key(2)).unwrap().unwrap(),
        make_outline(2),
        "collect of the older one"
    );
    assert_eq!(
        w.status(&key(3)).unwrap(),
        Status::Trying { tries: 1 },
        "collect of the older one"
    );
}

fn set_aside_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = set_aside_folders(dir)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn set_aside_folders_are_numbered_past_the_highest_and_do_not_follow_the_clock() {
    let dir = tempdir().unwrap();
    // Folders left by a clock that was far ahead of the one now, and one made a long time ago.
    for name in [
        "symbols-set-aside-999999999999-000-damaged",
        "symbols-set-aside-000000000005-000-damaged",
    ] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    std::fs::write(dir.path().join("symbols.sqlite"), vec![1u8; 5000]).unwrap();
    let (_w, report) = Writer::open(dir.path(), config()).unwrap();
    let moved = report.set_aside.unwrap();
    assert!(
        moved
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("symbols-set-aside-1000000000000-"),
        "{moved:?}"
    );
    // The two newest stay: the new one and the one that was highest.
    assert_eq!(set_aside_names(dir.path()).len(), symbols::MAX_SET_ASIDE);
    assert!(
        dir.path()
            .join("symbols-set-aside-999999999999-000-damaged")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn an_old_folder_that_cannot_be_deleted_is_reported_not_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    // The oldest folder holds a folder nobody may open, so it can't be deleted.
    let oldest = dir.path().join("symbols-set-aside-000000000001-damaged");
    let locked = oldest.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("x"), b"x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::create_dir(dir.path().join("symbols-set-aside-000000000002-damaged")).unwrap();
    std::fs::write(dir.path().join("symbols.sqlite"), vec![1u8; 5000]).unwrap();
    let result = Writer::open(dir.path(), config());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (mut w, report) = result.expect("the move was done, so the open goes on");
    assert!(report.set_aside.is_some());
    assert_eq!(report.old_folders_not_deleted, 1, "{report:?}");
    put_one(&mut w, &key(1), &make_outline(1));
}
