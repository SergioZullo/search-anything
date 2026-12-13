//! The describe-documents level end to end, with a fake model that writes a description and the fake encoder: what the
//! service does with a documents folder that has it on, in what order, what it leaves alone, and how a search finds a
//! document by what the description says.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::describe::{self, DescribeSource, Describer, Written};
use app::emit::{Recorder, Sink};
use app::identity::Side;
use app::indexer::Shared;
use app::purpose::Unavailable;
use app::search::{Query, Searcher};
use app::service::{Options, Service};
use common::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Enough prose (over 200 characters, with words) for a description, different for every topic.
fn prose(topic: &str) -> String {
    format!("The {topic} was written down at dusk and the people who read it came back to it in the morning. ").repeat(6)
}

/// What the fake model was asked and what it did.
#[derive(Default)]
struct GenLog {
    users: Mutex<Vec<String>>,
    systems: Mutex<Vec<String>>,
    head_tokens: Mutex<Vec<usize>>,
    opened: AtomicUsize,
    live: Arc<AtomicUsize>,
    calls: AtomicUsize,
    probes: AtomicUsize,
    /// Times the model was opened while an encoder was alive.
    overlapped: AtomicUsize,
    encoders: Mutex<Option<Arc<Log>>>,
}

struct FakeDescribeSource {
    log: Arc<GenLog>,
    unavailable: Option<Unavailable>,
    /// A user text containing this makes the model fail.
    fail_on: Option<String>,
    /// A model that cannot answer anything, not even the known-good request.
    probe_fails: bool,
    /// After this many calls the person stops the program (the description being written is cut short).
    stop_after: Option<(usize, Arc<Shared>)>,
    /// After this many calls a file changes: a sync is wanted, and the pass must give way.
    sync_after: Option<(
        usize,
        Arc<Shared>,
        std::sync::mpsc::SyncSender<app::service::Command>,
    )>,
    /// `(part of the title, what it is said to be about)`; a title that matches none is "About <title>."
    answers: Vec<(String, String)>,
    /// A model that writes nothing.
    silent: bool,
}

struct FakeDescriber {
    log: Arc<GenLog>,
    fail_on: Option<String>,
    probe_fails: bool,
    stop_after: Option<(usize, Arc<Shared>)>,
    sync_after: Option<(
        usize,
        Arc<Shared>,
        std::sync::mpsc::SyncSender<app::service::Command>,
    )>,
    answers: Vec<(String, String)>,
    silent: bool,
}

impl FakeDescribeSource {
    fn new() -> (FakeDescribeSource, Arc<GenLog>) {
        let log = Arc::new(GenLog::default());
        (
            FakeDescribeSource {
                log: log.clone(),
                unavailable: None,
                fail_on: None,
                probe_fails: false,
                stop_after: None,
                sync_after: None,
                answers: Vec::new(),
                silent: false,
            },
            log,
        )
    }
}

impl DescribeSource for FakeDescribeSource {
    fn unavailable(&mut self) -> Option<Unavailable> {
        self.unavailable.clone()
    }
    fn open(&mut self) -> app::error::Result<Box<dyn Describer>> {
        self.log.opened.fetch_add(1, Ordering::SeqCst);
        self.log.live.fetch_add(1, Ordering::SeqCst);
        let encoders = self.log.encoders.lock().unwrap().clone();
        if encoders.is_some_and(|e| e.live.load(Ordering::SeqCst) > 0) {
            self.log.overlapped.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Box::new(FakeDescriber {
            log: self.log.clone(),
            fail_on: self.fail_on.clone(),
            probe_fails: self.probe_fails,
            stop_after: self.stop_after.clone(),
            sync_after: self.sync_after.clone(),
            answers: self.answers.clone(),
            silent: self.silent,
        }))
    }
}

impl Drop for FakeDescriber {
    fn drop(&mut self) {
        self.log.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Describer for FakeDescriber {
    fn head(&self, text: &str, max_tokens: usize) -> app::error::Result<String> {
        self.log.head_tokens.lock().unwrap().push(max_tokens);
        // Four characters a token.
        Ok(text.chars().take(max_tokens * 4).collect())
    }

    fn probe(&mut self) -> app::error::Result<()> {
        self.log.probes.fetch_add(1, Ordering::SeqCst);
        if self.probe_fails {
            return Err(app::error::Error::Encoder("the model is broken".into()));
        }
        Ok(())
    }

    fn describe(
        &mut self,
        system: &str,
        user: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> app::error::Result<Option<Written>> {
        let calls = self.log.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((n, shared)) = &self.stop_after
            && calls > *n
        {
            shared.stop.stop();
        }
        if let Some((n, shared, tx)) = &self.sync_after
            && calls == *n + 1
        {
            // As the reader of the program's input does it: the flag at once, and the command for the loop to take.
            shared.sync.store(true, Ordering::SeqCst);
            tx.send(app::service::Command::Sync).unwrap();
        }
        if cancelled() {
            return Ok(None);
        }
        self.log.systems.lock().unwrap().push(system.to_owned());
        self.log.users.lock().unwrap().push(user.to_owned());
        if self
            .fail_on
            .as_ref()
            .is_some_and(|f| user.contains(f.as_str()))
            || self.probe_fails
        {
            return Err(app::error::Error::Encoder("the model failed".into()));
        }
        if self.silent {
            return Ok(Some(Written {
                text: "  ".into(),
                complete: true,
            }));
        }
        let title = user
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("Title: "))
            .unwrap_or("?");
        let text = self
            .answers
            .iter()
            .find(|(part, _)| title.contains(part.as_str()))
            .map_or_else(|| format!("About {title}."), |(_, said)| said.clone());
        Ok(Some(Written {
            text,
            complete: true,
        }))
    }
}

/// A documents folder and an index folder.
struct Env {
    root: tempfile::TempDir,
    index: PathBuf,
}

impl Env {
    fn new() -> Env {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join("index");
        std::fs::create_dir_all(root.path().join("docs")).unwrap();
        Env { root, index }
    }
    fn docs(&self) -> PathBuf {
        self.root.path().join("docs")
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.docs().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
    fn main_index(&self) -> PathBuf {
        Side::Main.dir(&self.index)
    }
    fn options(&self, describe: bool) -> Options {
        let mut config = crawl::Config::default();
        config.main.push(self.docs());
        config.describe_documents = describe;
        Options {
            index: self.index.clone(),
            config,
            limits: governor::Limits {
                memory_mb: 400,
                share: governor::GraphicsShare::Full,
                ..governor::Limits::default()
            },
            backfill: true,
            prune: true,
            restarted: false,
            linger: Duration::ZERO,
            new_limit: 50,
            wait_with_model: Duration::from_secs(30),
            home: String::new(),
        }
    }
    /// What the index holds: `(title, ordinal, first line, last line, has a vector, text)` of every stretch.
    fn stretches(&self) -> Vec<(String, i64, i64, i64, bool, String)> {
        let view = app::index_view::IndexView::open(&self.main_index()).unwrap();
        let mut all: Vec<_> = view
            .stretch_dump()
            .unwrap()
            .into_iter()
            .map(|s| (s.title, s.ordinal, s.first, s.last, s.row.is_some(), s.text))
            .collect();
        all.sort();
        all
    }
    /// The descriptions: what the stretches with the description line say, by title.
    fn descriptions(&self) -> Vec<(String, String, bool)> {
        self.stretches()
            .into_iter()
            .filter(|s| s.2 == 0 && s.3 == 0)
            .map(|s| (s.0, s.5, s.4))
            .collect()
    }
}

type Open = (
    Service<FakeSource, FakeHost>,
    Arc<Recorder>,
    Arc<Shared>,
    // Kept open: a service whose input is gone stops.
    std::sync::mpsc::SyncSender<app::service::Command>,
    Arc<Log>,
);

fn open(env: &Env, describe: bool, source: Option<FakeDescribeSource>) -> Open {
    let sink = Arc::new(Recorder::default());
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let shared = Arc::new(Shared::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let encoders = FakeSource::new();
    let log = encoders.log.clone();
    let mut service = Service::open(
        env.options(describe),
        encoders,
        FakeHost::new(),
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    if let Some(source) = source {
        *source.log.encoders.lock().unwrap() = Some(log.clone());
        service.set_describe_source(Box::new(source));
    }
    (service, sink, shared, tx, log)
}

#[test]
fn off_by_default_nothing_is_described_and_the_model_is_not_loaded() {
    let env = Env::new();
    env.write("harbour.txt", &prose("harbour log"));
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, sink, ..) = open(&env, false, Some(source));
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert!(env.descriptions().is_empty());
    assert!(
        env.stretches().iter().all(|s| s.2 != 0),
        "no stretch has the description line"
    );
    assert!(sink.named("describe").is_empty());
    // The document's words and vector are there as ever.
    assert_eq!(env.stretches().len(), 1);
    assert!(env.stretches()[0].4);
}

#[test]
fn a_search_reply_is_the_same_with_the_level_off_as_before_it_existed() {
    let env = Env::new();
    for n in 0..6 {
        env.write(&format!("doc{n}.txt"), &prose(&format!("topic{n}")));
    }
    let (mut service, ..) = open(&env, false, None);
    service.serve().unwrap();
    drop(service);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher.search(&Query::new("topic3", false)).unwrap();
    assert_eq!(found.hits.len(), 1);
    let hit = &found.hits[0];
    assert_eq!(hit.segment, "chunk");
    assert_eq!(hit.loc, Some(1.0));
    assert_eq!(hit.info.get("chunks").map(String::as_str), Some("1"));
}

#[test]
fn a_document_gets_a_description_after_its_words_and_meaning_and_is_found_by_it() {
    let env = Env::new();
    let sailing = env.write("Sailing log.txt", &prose("sailing log"));
    for n in 0..8 {
        env.write(&format!("filler{n}.txt"), &prose(&format!("filler{n}")));
    }
    let (mut source, lm) = FakeDescribeSource::new();
    source.answers = vec![(
        "Sailing log".into(),
        "A record of yachts and lighthouses along the coast.".into(),
    )];
    let (mut service, sink, _shared, _tx, encoders) = open(&env, true, Some(source));
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    // One description for each of the nine documents, each with its vector (the meaning stage paid it).
    let descriptions = env.descriptions();
    assert_eq!(descriptions.len(), 9, "{descriptions:?}");
    assert!(
        descriptions.iter().all(|d| d.2),
        "every description has its vector"
    );
    assert!(
        descriptions
            .iter()
            .any(|d| d.0 == "Sailing log" && d.1.contains("lighthouses")),
        "{descriptions:?}"
    );
    // The model and the encoder were never alive together, in either order.
    assert_eq!(lm.overlapped.load(Ordering::SeqCst), 0);
    assert_eq!(encoders.overlapped.load(Ordering::SeqCst), 0);
    assert_eq!(lm.live.load(Ordering::SeqCst), 0, "the model is let go");
    // The model was given the system words, the title and the start of the text, cut by tokens.
    let users = lm.users.lock().unwrap().clone();
    assert_eq!(lm.systems.lock().unwrap()[0], describe::SYSTEM);
    let sailing_user = users.iter().find(|u| u.contains("Sailing log")).unwrap();
    assert!(
        sailing_user
            .starts_with("Title: Sailing log\n\nText:\nThe sailing log was written down at dusk"),
        "{sailing_user}"
    );
    assert!(
        lm.head_tokens
            .lock()
            .unwrap()
            .iter()
            .all(|n| *n == describe::HEAD_TOKENS),
        "the cut is the one constant"
    );
    // The level said how it went, and the loop's last word came after it.
    let names: Vec<String> = sink
        .all()
        .iter()
        .filter_map(|e| e["event"].as_str().map(str::to_owned))
        .collect();
    let described = names.iter().position(|n| n == "describe").unwrap();
    assert!(described < names.iter().rposition(|n| n == "idle").unwrap());
    drop(service);
    // A word only the description has finds the document, by its words and as a description, at the first chunk.
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher.search(&Query::new("lighthouses", false)).unwrap();
    assert_eq!(found.hits.len(), 1, "{found:?}");
    let hit = &found.hits[0];
    assert_eq!(hit.path, sailing.to_string_lossy());
    assert_eq!(hit.segment, "description");
    assert_eq!(hit.loc, Some(1.0));
    assert!(hit.excerpt.as_deref().unwrap().contains("lighthouses"));
    assert_eq!(
        hit.info.get("chunks").map(String::as_str),
        Some("1"),
        "the description is not a part of the file"
    );
}

#[test]
fn a_document_is_found_by_the_meaning_of_its_description() {
    let env = Env::new();
    let sailing = env.write("Sailing log.txt", &prose("sailing log"));
    for n in 0..40 {
        env.write(&format!("filler{n}.txt"), &prose(&format!("filler{n}")));
    }
    let (mut source, _lm) = FakeDescribeSource::new();
    source.answers = vec![("Sailing log".into(), "A record of yachts at sea.".into())];
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    // A query vector made of the description as the encoder was given it is that stretch exactly.
    let prompt =
        engine::query::prompts::document(Some("Sailing log"), "A record of yachts at sea.");
    let mut vector = Box::new([0f32; 768]);
    vector.copy_from_slice(&vector_of(&prompt));
    let mut q = Query::new("what is the yacht record", false);
    q.vector = Some(vector);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher.search(&q).unwrap();
    let top = &found.hits[0];
    assert_eq!(top.path, sailing.to_string_lossy());
    assert_eq!(top.segment, "description");
    assert!(top.z.unwrap() > 2.0, "{top:?}");
}

/// What the fake model writes of `Harbour.txt`: it has "tide", which the page also says, and words the page never has.
const HARBOUR_ABOUT: &str = "A record of yachts, tide and lighthouses at sea.";

/// A library of `Harbour.txt` (a page about a tide table, described by `HARBOUR_ABOUT`) and 40 fillers, described and
/// indexed. The file's name has none of the words the tests search for, so that a hit is never "name".
fn harbour_library(env: &Env) -> PathBuf {
    // The word is said once, in a long page, and twice as much to the point in the short description.
    let page = format!("{}The tide came in late. ", prose("harbour notes"));
    let harbour = env.write("Harbour.txt", &page);
    for n in 0..40 {
        env.write(&format!("filler{n}.txt"), &prose(&format!("filler{n}")));
    }
    let (mut source, _lm) = FakeDescribeSource::new();
    source.answers = vec![("Harbour".into(), HARBOUR_ABOUT.into())];
    let (mut service, ..) = open(env, true, Some(source));
    service.serve().unwrap();
    harbour
}

/// The query vector that is the description's own, as the encoder was given it.
fn harbour_vector() -> Vec<f32> {
    vector_of(&engine::query::prompts::document(
        Some("Harbour"),
        HARBOUR_ABOUT,
    ))
}

fn boxed(v: &[f32]) -> Box<[f32; 768]> {
    let mut vector = Box::new([0f32; 768]);
    vector.copy_from_slice(v);
    vector
}

#[test]
fn a_file_hit_by_its_page_and_its_description_keeps_the_page() {
    let env = Env::new();
    let harbour = harbour_library(&env);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    // "tide" is in the page and in the description: the words find both, and the page is what the hit shows.
    let found = searcher.search(&Query::new("tide", false)).unwrap();
    let hit = &found.hits[0];
    assert_eq!(hit.path, harbour.to_string_lossy());
    assert_eq!(hit.segment, "chunk", "{hit:?}");
    assert!(
        !hit.excerpt.as_deref().unwrap().contains("yachts"),
        "{hit:?}"
    );
}

#[test]
fn a_strong_description_does_not_take_the_place_of_the_page_that_has_the_words() {
    let env = Env::new();
    let harbour = harbour_library(&env);
    // The description's own vector (z far above the bar) and a word that is in the page.
    let mut q = Query::new("tide", false);
    q.vector = Some(boxed(&harbour_vector()));
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let hit = searcher.search(&q).unwrap().hits[0].clone();
    assert_eq!(hit.path, harbour.to_string_lossy());
    assert_eq!(hit.segment, "chunk", "{hit:?}");
}

#[test]
fn a_description_that_holds_only_some_of_the_words_finds_nothing() {
    let env = Env::new();
    harbour_library(&env);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    // One of two words is in the description and neither is in a page.
    let found = searcher
        .search(&Query::new("lighthouses zebra", false))
        .unwrap();
    assert!(found.hits.is_empty(), "{:?}", found.hits);
}

#[test]
fn a_description_alone_answers_a_query_the_page_never_says() {
    let env = Env::new();
    let harbour = harbour_library(&env);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    // By words: both are in the description and neither in the page or the name.
    let found = searcher
        .search(&Query::new("yachts lighthouses", false))
        .unwrap();
    assert_eq!(found.hits.len(), 1, "{:?}", found.hits);
    assert_eq!(found.hits[0].path, harbour.to_string_lossy());
    assert_eq!(found.hits[0].segment, "description");
    // By meaning: the description's own vector, with words nobody has.
    let mut q = Query::new("a seafaring diary", false);
    q.vector = Some(boxed(&harbour_vector()));
    let found = searcher.search(&q).unwrap();
    assert_eq!(found.hits[0].path, harbour.to_string_lossy());
    assert_eq!(found.hits[0].segment, "description");
    assert!(
        found.hits[0].z.unwrap() >= 2.0 + app::search::DESCRIPTION_Z_MARGIN,
        "{:?}",
        found.hits[0]
    );
}

#[test]
fn a_description_that_stands_out_only_a_little_finds_nothing() {
    let env = Env::new();
    harbour_library(&env);
    // A vector that is a little of the description and the rest something else.
    let wanted = harbour_vector();
    let other = vector_of("something unrelated to anything here");
    let mut mixed: Vec<f32> = wanted
        .iter()
        .zip(&other)
        .map(|(w, o)| 0.03 * w + 0.99 * o)
        .collect();
    let norm = mixed.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut mixed {
        *x /= norm;
    }
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    // The description's z as the search measures it: against the pages' scale.
    let mut reader = store::Reader::open(&env.main_index(), &app::identity::fingerprint()).unwrap();
    let snap = reader.snapshot().unwrap();
    let hits = snap.keyword_search("yachts", 5).unwrap();
    let store::Target::Stretch { id: stretch, .. } = hits[0].target else {
        panic!("a stretch")
    };
    let row = snap.stretch(stretch).unwrap().unwrap().vec_row.unwrap() as usize;
    let nearest = snap
        .vectors()
        .nearest(&mixed.as_slice().try_into().unwrap(), 1000, 1, None)
        .unwrap();
    let scale = engine::rank::Scale::from_sums(
        nearest.stats.count,
        nearest.stats.sum,
        nearest.stats.sum_sq,
    );
    let score = nearest.hits.iter().find(|h| h.row == row).unwrap().score;
    let z = scale.z(score);
    drop(snap);
    assert!(
        z > 2.5 && z < 2.0 + app::search::DESCRIPTION_Z_MARGIN - 0.5,
        "the test's vector must be in the band between the gate and the bar: z {z}"
    );
    // With the gate as it is, it is not a hit.
    let mut q = Query::new("a record of boats", false);
    q.vector = Some(boxed(&mixed));
    let found = searcher.search(&q).unwrap();
    assert!(
        found.hits.iter().all(|h| h.segment != "description"),
        "{:?}",
        found.hits
    );
}

#[test]
fn a_short_document_or_one_without_prose_is_marked_and_the_model_never_sees_it() {
    let env = Env::new();
    env.write("note.txt", "Buy milk and bread on the way home tonight.");
    env.write("numbers.txt", &"1 2 3 4 5 6 7 8 9 0 ".repeat(60));
    env.write("long.txt", &prose("long one"));
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1, "only the long one");
    let marks: Vec<_> = env
        .stretches()
        .into_iter()
        .filter(|s| s.2 == 0 && s.3 == 1)
        .collect();
    assert_eq!(marks.len(), 2, "{marks:?}");
    assert!(
        marks.iter().all(|m| m.5.is_empty() && !m.4),
        "a mark has no words and no vector"
    );
    drop(service);
    // Not looked at again at the next start.
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    // The two short ones are found as before: by their words, and as chunks.
    drop(service);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher.search(&Query::new("milk", false)).unwrap();
    assert_eq!(found.hits[0].segment, "chunk");
}

#[test]
fn a_changed_document_is_described_again_and_the_old_description_goes() {
    let env = Env::new();
    let path = env.write("plan.txt", &prose("first plan"));
    let (mut source, _) = FakeDescribeSource::new();
    source.answers = vec![("plan".into(), "A plan about canals.".into())];
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert_eq!(env.descriptions().len(), 1);
    std::fs::write(&path, prose("second plan, much changed")).unwrap();
    let (mut source, lm) = FakeDescribeSource::new();
    source.answers = vec![("plan".into(), "A plan about bridges.".into())];
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(
        lm.calls.load(Ordering::SeqCst),
        1,
        "the new content is owed a description"
    );
    let descriptions = env.descriptions();
    assert_eq!(
        descriptions.len(),
        1,
        "the old one went with its content: {descriptions:?}"
    );
    assert!(descriptions[0].1.contains("bridges"));
}

#[test]
fn a_deleted_document_takes_its_description_with_it() {
    let env = Env::new();
    let path = env.write("plan.txt", &prose("plan"));
    env.write("other.txt", &prose("other"));
    let (source, _) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert_eq!(env.descriptions().len(), 2);
    std::fs::remove_file(path).unwrap();
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 0);
    let descriptions = env.descriptions();
    assert_eq!(descriptions.len(), 1, "{descriptions:?}");
    assert_eq!(descriptions[0].0, "other");
}

#[test]
fn a_stop_keeps_what_was_made_and_the_next_start_goes_on_from_there() {
    let env = Env::new();
    for n in 0..5 {
        env.write(&format!("doc{n}.txt"), &prose(&format!("topic{n}")));
    }
    let (mut source, lm) = FakeDescribeSource::new();
    let (mut service, _sink, shared, _tx, _) = open(&env, true, None);
    source.stop_after = Some((2, shared));
    service.set_describe_source(Box::new(source));
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    let made = env.descriptions().len();
    assert_eq!(
        made, 2,
        "the two finished before the stop are kept, the third is cut short"
    );
    assert_eq!(lm.live.load(Ordering::SeqCst), 0);
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(
        lm.calls.load(Ordering::SeqCst),
        3,
        "the other three, none twice"
    );
    assert_eq!(env.descriptions().len(), 5);
}

#[test]
fn a_document_the_model_fails_on_is_given_up_and_the_rest_go_on() {
    let env = Env::new();
    env.write("good1.txt", &prose("good one"));
    env.write("bad.txt", &prose("the BADMARK text"));
    env.write("good2.txt", &prose("good two"));
    let (mut source, lm) = FakeDescribeSource::new();
    source.fail_on = Some("BADMARK".into());
    let (mut service, sink, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(env.descriptions().len(), 2);
    let gave_up: Vec<_> = env
        .stretches()
        .into_iter()
        .filter(|s| s.2 == 0 && s.3 == 2)
        .collect();
    assert_eq!(gave_up.len(), 1, "{gave_up:?}");
    assert_eq!(gave_up[0].0, "bad");
    assert!(
        lm.probes.load(Ordering::SeqCst) >= 1,
        "a known-good request told the model from the document"
    );
    assert!(!sink.named("error").is_empty(), "said once");
    drop(service);
    // Tried once more at the next start (it fails again: the text itself is what the model chokes on), and then not again.
    let (mut source, lm) = FakeDescribeSource::new();
    source.fail_on = Some("BADMARK".into());
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1);
    drop(service);
    let (mut source, lm) = FakeDescribeSource::new();
    source.fail_on = Some("BADMARK".into());
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_broken_model_ends_the_pass_and_blames_no_document() {
    let env = Env::new();
    for n in 0..6 {
        env.write(&format!("doc{n}.txt"), &prose(&format!("topic{n}")));
    }
    let (mut source, lm) = FakeDescribeSource::new();
    source.probe_fails = true;
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(
        lm.calls.load(Ordering::SeqCst),
        3,
        "three failures in a row, then the known-good request"
    );
    assert!(env.descriptions().is_empty());
    assert!(
        env.stretches().iter().all(|s| s.2 != 0),
        "no mark of any kind: nothing was blamed on a document"
    );
    drop(service);
    // A fresh process with a working model describes them all.
    let (source, _) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(env.descriptions().len(), 6);
}

#[test]
fn a_model_that_writes_nothing_gives_the_document_up_for_now_and_once_more_at_the_next_start() {
    let env = Env::new();
    env.write("doc.txt", &prose("topic"));
    let marks = |env: &Env, last: i64| {
        env.stretches()
            .iter()
            .filter(|s| s.2 == 0 && s.3 == last)
            .count()
    };
    let (mut source, lm) = FakeDescribeSource::new();
    source.silent = true;
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert!(env.descriptions().is_empty());
    assert_eq!(marks(&env, 2), 1, "a first give-up, not a final one");
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1, "not again in this run");
    assert_eq!(
        lm.probes.load(Ordering::SeqCst),
        0,
        "an empty answer is not a failure to be probed"
    );
    // The next start tries once more; the model is silent again, and now it is final.
    let (mut source, lm) = FakeDescribeSource::new();
    source.silent = true;
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1);
    assert_eq!((marks(&env, 2), marks(&env, 3)), (0, 1));
    // And the one after that does not ask the model at all.
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 0);
    assert!(env.descriptions().is_empty());
}

#[test]
fn a_document_given_up_on_that_works_at_the_next_start_is_described_then() {
    let env = Env::new();
    env.write("good.txt", &prose("good one"));
    env.write("flaky.txt", &prose("the BADMARK text"));
    let (mut source, _) = FakeDescribeSource::new();
    source.fail_on = Some("BADMARK".into());
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert_eq!(env.descriptions().len(), 1);
    // The model was only having a bad moment: the next start describes it and the mark is gone.
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1, "only the one given up");
    let descriptions = env.descriptions();
    assert_eq!(descriptions.len(), 2, "{descriptions:?}");
    assert!(descriptions.iter().all(|d| d.2), "with its vector");
    assert!(
        env.stretches().iter().all(|s| !(s.2 == 0 && s.3 >= 2)),
        "no give-up mark is left"
    );
}

#[test]
fn a_document_given_up_on_is_not_met_again_in_the_run_that_gave_up_on_it_across_passes() {
    let env = Env::new();
    let n = describe::DOCS_PER_PASS + 5;
    env.write("doc000.txt", &prose("the BADMARK text"));
    for i in 1..n {
        env.write(&format!("doc{i:03}.txt"), &prose(&format!("topic{i}")));
    }
    let (mut source, lm) = FakeDescribeSource::new();
    source.fail_on = Some("BADMARK".into());
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(env.descriptions().len(), n - 1);
    assert_eq!(
        lm.users
            .lock()
            .unwrap()
            .iter()
            .filter(|u| u.contains("BADMARK"))
            .count(),
        1,
        "asked once in the run, though the walk went over two passes"
    );
}

#[test]
fn a_sync_in_the_middle_of_a_pass_lets_the_model_go_before_the_encoder_opens() {
    let env = Env::new();
    for n in 0..6 {
        env.write(&format!("doc{n}.txt"), &prose(&format!("topic{n}")));
    }
    let (mut source, lm) = FakeDescribeSource::new();
    let (mut service, _sink, shared, tx, encoders) = open(&env, true, None);
    source.sync_after = Some((2, shared, tx.clone()));
    *source.log.encoders.lock().unwrap() = Some(encoders.clone());
    service.set_describe_source(Box::new(source));
    service.serve().unwrap();
    assert!(
        lm.opened.load(Ordering::SeqCst) >= 2,
        "the pass was cut short and came back"
    );
    assert_eq!(
        lm.overlapped.load(Ordering::SeqCst),
        0,
        "the model never opened with an encoder alive"
    );
    assert_eq!(
        encoders.overlapped.load(Ordering::SeqCst),
        0,
        "the encoder never opened with the model alive"
    );
    assert_eq!(lm.live.load(Ordering::SeqCst), 0);
    assert_eq!(env.descriptions().len(), 6, "all are described in the end");
    assert!(env.descriptions().iter().all(|d| d.2));
}

#[test]
fn a_model_that_is_not_there_waits_and_says_why_once() {
    let env = Env::new();
    env.write("doc.txt", &prose("topic"));
    let (mut source, lm) = FakeDescribeSource::new();
    source.unavailable = Some(Unavailable {
        why: "the model that writes descriptions isn't downloaded yet".into(),
        waiting: true,
    });
    let (mut service, sink, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert!(env.descriptions().is_empty());
    let said = sink.named("describe_unavailable");
    assert_eq!(said.len(), 1);
    assert_eq!(said[0]["waiting"], true);
}

#[test]
fn switching_the_level_off_takes_the_descriptions_away_and_leaves_the_documents() {
    let env = Env::new();
    for n in 0..3 {
        env.write(&format!("doc{n}.txt"), &prose(&format!("topic{n}")));
    }
    env.write("short.txt", "Too short to describe.");
    let (source, _) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    assert_eq!(env.descriptions().len(), 3);
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, sink, ..) = open(&env, false, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert!(
        env.stretches().iter().all(|s| s.2 != 0),
        "descriptions and marks are gone"
    );
    assert_eq!(
        env.stretches().len(),
        4,
        "the documents' own stretches stay"
    );
    assert_eq!(sink.named("describe_off")[0]["dropped"], 4);
    drop(service);
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher.search(&Query::new("About", false)).unwrap();
    assert!(found.hits.is_empty(), "no description is found any more");
}

#[test]
fn descriptions_written_under_another_prompt_are_made_again() {
    let env = Env::new();
    env.write("doc.txt", &prose("topic"));
    let (source, _) = FakeDescribeSource::new();
    let (mut service, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    drop(service);
    // An older run's note.
    let (writer, _) =
        store::Writer::open(&env.main_index(), app::identity::store_config("")).unwrap();
    writer
        .set_meta(store::DESCRIPTION_META, "another-model/0")
        .unwrap();
    drop(writer);
    let (mut source, lm) = FakeDescribeSource::new();
    source.answers = vec![("doc".into(), "A fresh description.".into())];
    let (mut service, sink, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.calls.load(Ordering::SeqCst), 1);
    assert_eq!(sink.named("describe_off")[0]["again"], true);
    let descriptions = env.descriptions();
    assert_eq!(descriptions.len(), 1);
    assert!(descriptions[0].1.contains("fresh"));
}

#[test]
fn the_pass_is_bounded_and_the_rest_waits_for_the_next_pass_of_the_same_run() {
    let env = Env::new();
    let n = describe::DOCS_PER_PASS + 5;
    for i in 0..n {
        env.write(&format!("doc{i:03}.txt"), &prose(&format!("topic{i}")));
    }
    let (source, lm) = FakeDescribeSource::new();
    let (mut service, sink, ..) = open(&env, true, Some(source));
    service.serve().unwrap();
    assert_eq!(env.descriptions().len(), n);
    assert_eq!(
        lm.opened.load(Ordering::SeqCst),
        2,
        "the model is loaded for each pass: two"
    );
    assert_eq!(lm.overlapped.load(Ordering::SeqCst), 0);
    assert!(sink.named("describe").len() >= 2);
}

/// An encoder that refuses any text with the word ZEROVEC in it (a vector of zeros, say), and is the fake one otherwise.
struct RefusingSource(FakeSource);
struct RefusingEncoder(FakeEncoder);

impl app::encoder::EncoderSource for RefusingSource {
    type Enc = RefusingEncoder;
    fn available(&self) -> bool {
        self.0.available()
    }
    fn open(&mut self) -> app::error::Result<RefusingEncoder> {
        Ok(RefusingEncoder(self.0.open()?))
    }
}

impl app::encoder::Encoder for RefusingEncoder {
    fn tokenize(&self, text: &str) -> Result<Vec<i32>, app::encoder::EncodeFailure> {
        self.0.tokenize(text)
    }
    fn embed(
        &mut self,
        texts: &[&str],
    ) -> Result<app::encoder::Embedded, app::encoder::EncodeFailure> {
        if let Some(at) = texts.iter().position(|t| t.contains("ZEROVEC")) {
            return Err(app::encoder::EncodeFailure {
                text: Some(at),
                message: "a vector of zeros".into(),
            });
        }
        self.0.embed(texts)
    }
    fn embed_tokens(
        &mut self,
        batch: &[app::encoder::Prepared<'_>],
    ) -> Result<app::encoder::Embedded, app::encoder::EncodeFailure> {
        let texts: Vec<&str> = batch.iter().map(|p| p.text).collect();
        self.embed(&texts)
    }
    fn set_threads(&mut self, threads: u32) -> app::error::Result<()> {
        self.0.set_threads(threads)
    }
    fn max_texts(&self) -> usize {
        self.0.max_texts()
    }
}

#[test]
fn an_encoder_that_refuses_a_description_loses_the_description_and_keeps_the_document() {
    let env = Env::new();
    let sailing = env.write("Sailing log.txt", &prose("sailing log"));
    env.write("Other.txt", &prose("other"));
    let (mut source, lm) = FakeDescribeSource::new();
    source.answers = vec![(
        "Sailing log".into(),
        "ZEROVEC lighthouses along the coast.".into(),
    )];
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut service = Service::open(
        env.options(true),
        RefusingSource(FakeSource::new()),
        FakeHost::new(),
        sink_dyn,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.set_describe_source(Box::new(source));
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    drop(service);
    assert_eq!(lm.opened.load(Ordering::SeqCst), 1);
    let stretches = env.stretches();
    // The refused description became a first give-up mark; the other document has its description and its vector.
    let sailing_rows: Vec<_> = stretches.iter().filter(|s| s.0 == "Sailing log").collect();
    assert_eq!(
        sailing_rows.len(),
        2,
        "its piece and the mark: {sailing_rows:?}"
    );
    assert!(
        sailing_rows
            .iter()
            .any(|s| s.2 == 0 && s.3 == 2 && s.5.is_empty()),
        "{sailing_rows:?}"
    );
    assert!(
        sailing_rows.iter().any(|s| s.2 > 0 && s.4),
        "the document's own piece keeps its vector: {sailing_rows:?}"
    );
    assert_eq!(env.descriptions().len(), 1, "the other document's");
    // The document is still there, as a file that is indexed and not one that failed, and searches find it.
    let mut searcher = Searcher::open(&env.main_index()).unwrap();
    let found = searcher
        .search(&Query::new("sailing log written", false))
        .unwrap();
    assert!(
        found
            .hits
            .iter()
            .any(|h| h.path == sailing.to_string_lossy()),
        "{found:?}"
    );
    assert!(
        searcher
            .search(&Query::new("lighthouses", false))
            .unwrap()
            .hits
            .is_empty(),
        "the refused words are gone"
    );
    assert!(
        sink.all()
            .iter()
            .all(|e| e["state"].as_str() != Some("failed")),
        "no file failed"
    );
}
