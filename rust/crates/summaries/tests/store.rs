//! The summaries file: what is stored comes back, what is of another model, prompt or outline version is never seen,
//! a content that fails three times is given up, a damaged file is set aside, and a collection is made in steps.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use std::path::Path;
use summaries::{
    Config, ContentKey, Error, Finish, MAX_TEXT_CHARS, MAX_TRIES, NewSummary, Put, Reader, Writer,
};

const DIM: usize = 4;

fn config() -> Config {
    Config {
        outline_version: 1,
        model: "a".repeat(64),
        prompt: 1,
        dim: DIM,
    }
}

fn key(n: u8) -> ContentKey {
    ContentKey {
        hash: [n; 32],
        variant: "csharp".into(),
    }
}

fn summary(ordinal: u32, first: u32, last: u32, text: &str) -> NewSummary {
    NewSummary {
        ordinal,
        first_line: first,
        last_line: last,
        text: text.into(),
        title: "Shop/Orders.cs".into(),
    }
}

fn vector(x: f32) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [x, 0.0, 0.0, 0.0] {
        out.extend_from_slice(&half_bits(v).to_le_bytes());
    }
    out
}

/// 1.0 and 0.0 are all these tests need.
fn half_bits(v: f32) -> u16 {
    if v == 0.0 { 0 } else { 0x3C00 }
}

fn open(dir: &Path) -> Writer {
    Writer::open(dir, config()).unwrap().0
}

fn whole(w: &mut Writer, n: u8, methods: &[NewSummary]) {
    w.put(
        &key(n),
        methods,
        Finish::Done {
            methods: methods.len() as u32,
            short: 2,
        },
    )
    .unwrap();
}

#[test]
fn what_is_stored_comes_back_with_its_lines_and_waits_for_a_vector() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    whole(&mut w, 1, &[summary(3, 10, 20, "Cancels an order.")]);
    let waiting = w.unembedded(10).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].text, "Cancels an order.");
    w.set_vectors(&[(waiting[0].id, vector(1.0).as_slice())])
        .unwrap();
    assert!(w.unembedded(10).unwrap().is_empty());
    let r = Reader::open(dir.path(), config()).unwrap();
    let found = r.overlapping(&key(1), 15, 16).unwrap();
    assert_eq!(found, vec![vector(1.0)]);
}

#[test]
fn only_summaries_whose_lines_overlap_are_found_and_only_with_a_vector() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    whole(
        &mut w,
        1,
        &[
            summary(1, 1, 5, "a"),
            summary(2, 6, 9, "b"),
            summary(3, 20, 30, "c"),
        ],
    );
    let ids: Vec<i64> = w.unembedded(10).unwrap().iter().map(|s| s.id).collect();
    // Only the first two get vectors.
    let v = vector(1.0);
    w.set_vectors(&[(ids[0], v.as_slice()), (ids[1], v.as_slice())])
        .unwrap();
    let r = Reader::open(dir.path(), config()).unwrap();
    assert_eq!(r.overlapping(&key(1), 5, 6).unwrap().len(), 2, "ends count");
    assert_eq!(r.overlapping(&key(1), 10, 19).unwrap().len(), 0);
    assert_eq!(
        r.overlapping(&key(1), 25, 26).unwrap().len(),
        0,
        "no vector yet"
    );
    assert_eq!(
        r.overlapping(&key(2), 1, 100).unwrap().len(),
        0,
        "another content"
    );
}

#[test]
fn a_vector_of_the_wrong_size_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    whole(&mut w, 1, &[summary(1, 1, 5, "a"), summary(2, 6, 9, "b")]);
    let ids: Vec<i64> = w.unembedded(10).unwrap().iter().map(|s| s.id).collect();
    let good = vector(1.0);
    let short = [0u8; 6];
    let r = w.set_vectors(&[(ids[0], good.as_slice()), (ids[1], &short[..])]);
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    assert_eq!(w.unembedded(10).unwrap().len(), 2, "all or nothing");
}

#[test]
fn the_text_is_cut_at_the_cap_on_a_character() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    let long = "é".repeat(MAX_TEXT_CHARS + 50);
    whole(&mut w, 1, &[summary(1, 1, 5, &long)]);
    let text = &w.unembedded(10).unwrap()[0].text;
    assert_eq!(text.chars().count(), MAX_TEXT_CHARS);
}

#[test]
fn a_content_is_needed_until_it_is_done_and_a_half_done_one_keeps_what_it_has() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    let keys = [key(1), key(2)];
    assert_eq!(w.needs(&keys).unwrap(), vec![0, 1]);
    w.put(&key(1), &[summary(1, 1, 5, "a")], Finish::More)
        .unwrap();
    assert_eq!(w.needs(&keys).unwrap(), vec![0, 1], "not done yet");
    assert_eq!(w.have(&key(1)).unwrap(), vec![1]);
    w.put(
        &key(1),
        &[summary(2, 6, 9, "b")],
        Finish::Done {
            methods: 2,
            short: 0,
        },
    )
    .unwrap();
    assert_eq!(w.needs(&keys).unwrap(), vec![1]);
    // A content with nothing to summarise is done too.
    w.put(
        &key(2),
        &[],
        Finish::Done {
            methods: 0,
            short: 4,
        },
    )
    .unwrap();
    assert!(w.needs(&keys).unwrap().is_empty());
}

#[test]
fn a_content_that_fails_three_times_is_given_up_and_the_summaries_it_made_stay() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    w.put(&key(1), &[summary(1, 1, 5, "a")], Finish::More)
        .unwrap();
    for tries in 1..MAX_TRIES {
        assert_eq!(w.failed(&key(1)).unwrap(), Put::Retry { tries });
        assert_eq!(w.needs(&[key(1)]).unwrap(), vec![0]);
    }
    assert_eq!(w.failed(&key(1)).unwrap(), Put::GaveUp);
    assert!(w.needs(&[key(1)]).unwrap().is_empty());
    assert_eq!(w.unembedded(10).unwrap().len(), 1);
}

#[test]
fn rows_of_another_model_prompt_or_outline_version_are_not_seen_and_are_collected() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut w = open(dir.path());
        whole(&mut w, 1, &[summary(1, 1, 5, "old")]);
    }
    for other in [
        Config {
            model: "b".repeat(64),
            ..config()
        },
        Config {
            prompt: 2,
            ..config()
        },
        Config {
            outline_version: 2,
            ..config()
        },
    ] {
        let (mut w, _) = Writer::open(dir.path(), other.clone()).unwrap();
        assert_eq!(
            w.needs(&[key(1)]).unwrap(),
            vec![0],
            "{other:?}: made again"
        );
        assert!(w.unembedded(10).unwrap().is_empty());
        assert_eq!(w.stats().unwrap().summaries, 0);
        // Everything of the first config is not this config's, so a collection that keeps the key still removes it.
        let report = w.collect([key(1)]).unwrap();
        assert_eq!(report.summaries, 1, "{other:?}");
        drop(w);
        let (w2, _) = Writer::open(dir.path(), config()).unwrap();
        assert_eq!(w2.stats().unwrap().summaries, 0, "{other:?}");
        // Put it back for the next round.
        let mut w2 = w2;
        whole(&mut w2, 1, &[summary(1, 1, 5, "old")]);
    }
}

#[test]
fn a_collection_keeps_what_is_listed_and_takes_the_rest_in_steps() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    for n in 0..30u8 {
        whole(&mut w, n, &[summary(1, 1, 5, "a"), summary(2, 6, 9, "b")]);
    }
    w.collect_begin().unwrap();
    w.collect_keep((0..10u8).map(key)).unwrap();
    let mut steps = 0;
    let report = loop {
        steps += 1;
        match w.collect_step().unwrap() {
            summaries::CollectStep::More => {}
            summaries::CollectStep::Done(report) => break report,
        }
    };
    assert!(steps >= 2, "{steps}");
    assert_eq!(report.summaries, 40);
    assert_eq!(w.stats().unwrap().summaries, 20);
    assert!(!dir.path().join("summaries.keep").exists());
}

#[test]
fn a_keep_list_over_the_limit_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    for n in 0..10u8 {
        whole(&mut w, n, &[summary(1, 1, 5, "a")]);
    }
    w.collect_begin_with_limit(5).unwrap();
    let r = w.collect_keep((0..10u8).map(key));
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
    assert_eq!(w.stats().unwrap().summaries, 10);
}

#[test]
fn a_damaged_file_is_set_aside_and_a_new_one_made() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut w = open(dir.path());
        whole(&mut w, 1, &[summary(1, 1, 5, "a")]);
    }
    std::fs::write(
        dir.path().join(summaries::DB_FILE),
        b"this is not a database at all, not even close",
    )
    .unwrap();
    let (w, report) = Writer::open(dir.path(), config()).unwrap();
    assert!(report.set_aside.is_some());
    assert_eq!(w.stats().unwrap().summaries, 0);
}

#[test]
fn a_second_writer_is_told_to_wait_and_a_reader_of_nothing_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let _w = open(dir.path());
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::WriterBusy)
    ));
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        Reader::open(empty.path(), config()),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn a_file_of_a_newer_schema_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    {
        let _ = open(dir.path());
    }
    let conn = rusqlite::Connection::open(dir.path().join(summaries::DB_FILE)).unwrap();
    conn.pragma_update(None, "user_version", 999).unwrap();
    drop(conn);
    assert!(matches!(
        Writer::open(dir.path(), config()),
        Err(Error::NewerVersion { .. })
    ));
}

#[test]
fn a_collection_stopped_after_its_first_step_never_leaves_a_content_done_without_its_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    whole(&mut w, 1, &[summary(1, 1, 5, "a")]);
    w.collect_begin().unwrap();
    w.collect_keep(std::iter::empty::<ContentKey>()).unwrap();
    // One step, then a stop (a sync, a quit): the next collection is for another time.
    assert!(matches!(
        w.collect_step().unwrap(),
        summaries::CollectStep::More
    ));
    w.collect_abandon();
    // The same bytes come back (a branch switched back): the content is not said to be done while its summaries are gone.
    let rows = w.stats().unwrap();
    let wanted = w.needs(&[key(1)]).unwrap();
    assert!(
        !(wanted.is_empty() && rows.summaries == 0),
        "done with nothing under it: {rows:?} {wanted:?}"
    );
}

#[test]
fn rows_after_the_ones_that_cannot_be_embedded_can_be_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = open(dir.path());
    for n in 0..5u8 {
        whole(&mut w, n, &[summary(1, 1, 5, "a")]);
    }
    let all = w.unembedded(10).unwrap();
    assert_eq!(all.len(), 5);
    let after = w.unembedded_after(all[2].id, 10).unwrap();
    assert_eq!(
        after.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![all[3].id, all[4].id]
    );
}
