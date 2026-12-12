//! The purpose level end to end, with a fake model that writes a sentence and the fake encoder: what the service does with
//! a code folder that has it on, in what order, and what it leaves alone.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

mod common;

use app::emit::{Recorder, Sink};
use app::indexer::{RunEnd, Shared};
use app::purpose::{self, Summarizer, SummarySource, Unavailable, Written};
use app::service::{Options, Service};
use common::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CSHARP: &str = "namespace Shop;\n\n/// <summary>Takes orders.</summary>\npublic class OrderService\n{\n    public void Cancel(int id)\n    {\n        var order = Find(id);\n        order.State = 2;\n    }\n\n    public int Count() => 1;\n\n    public decimal Total(int id)\n    {\n        var order = Find(id);\n        return order.Price;\n    }\n}\n";
const PYTHON: &str = "class Cart:\n    def checkout(self, total):\n        return total\n";

/// What the fake model was asked and what it did, shared with the test.
#[derive(Default)]
struct GenLog {
    users: Mutex<Vec<String>>,
    systems: Mutex<Vec<String>>,
    opened: AtomicUsize,
    live: Arc<AtomicUsize>,
    /// Calls that were cut short, and the number of calls made, to stop the pass at one of them.
    cancelled: AtomicUsize,
    calls: AtomicUsize,
    /// Known-good requests made to prove the model can answer at all.
    probes: AtomicUsize,
    /// The encoders' log, when a test cares that the model is never opened while an encoder is alive, and the times it was.
    encoders: Mutex<Option<Arc<Log>>>,
    overlapped: AtomicUsize,
}

struct FakeSummarySource {
    log: Arc<GenLog>,
    unavailable: Option<Unavailable>,
    /// A user text containing this makes the model fail.
    fail_on: Option<String>,
    /// A model that cannot answer anything, not even the known-good request.
    probe_fails: bool,
    /// After this many calls the model is dead: every call and every known-good request fails.
    die_after: Option<usize>,
    /// After this many calls the person stops the program (the summary being written is cut short).
    stop_after: Option<(usize, Arc<Shared>)>,
}

struct FakeGen {
    log: Arc<GenLog>,
    fail_on: Option<String>,
    probe_fails: bool,
    die_after: Option<usize>,
    stop_after: Option<(usize, Arc<Shared>)>,
}

impl FakeSummarySource {
    fn new() -> (FakeSummarySource, Arc<GenLog>) {
        let log = Arc::new(GenLog::default());
        (
            FakeSummarySource {
                log: log.clone(),
                unavailable: None,
                fail_on: None,
                probe_fails: false,
                die_after: None,
                stop_after: None,
            },
            log,
        )
    }
}

impl SummarySource for FakeSummarySource {
    fn unavailable(&mut self) -> Option<Unavailable> {
        self.unavailable.clone()
    }
    fn open(&mut self) -> app::error::Result<Box<dyn Summarizer>> {
        self.log.opened.fetch_add(1, Ordering::SeqCst);
        self.log.live.fetch_add(1, Ordering::SeqCst);
        let encoders = self.log.encoders.lock().unwrap().clone();
        if encoders.is_some_and(|e| e.live.load(Ordering::SeqCst) > 0) {
            self.log.overlapped.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Box::new(FakeGen {
            log: self.log.clone(),
            fail_on: self.fail_on.clone(),
            probe_fails: self.probe_fails,
            die_after: self.die_after,
            stop_after: self.stop_after.clone(),
        }))
    }
}

impl Drop for FakeGen {
    fn drop(&mut self) {
        self.log.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Summarizer for FakeGen {
    fn probe(&mut self) -> app::error::Result<()> {
        self.log.probes.fetch_add(1, Ordering::SeqCst);
        let dead = self
            .die_after
            .is_some_and(|n| self.log.calls.load(Ordering::SeqCst) > n);
        if self.probe_fails || dead {
            return Err(app::error::Error::Encoder("the model is broken".into()));
        }
        Ok(())
    }

    fn summarize(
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
        if cancelled() {
            self.log.cancelled.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        }
        if self.die_after.is_some_and(|n| calls > n) {
            return Err(app::error::Error::Encoder("the model died".into()));
        }
        self.log.systems.lock().unwrap().push(system.to_owned());
        self.log.users.lock().unwrap().push(user.to_owned());
        if self
            .fail_on
            .as_ref()
            .is_some_and(|f| user.contains(f.as_str()))
        {
            return Err(app::error::Error::Encoder("the model failed".into()));
        }
        let name = user
            .lines()
            .skip_while(|l| *l != "Method code:")
            .nth(1)
            .map_or("?", str::trim);
        Ok(Some(Written {
            text: format!("It does what {name} says."),
        }))
    }
}

fn config(bench: &Bench, structure: bool, purpose: bool) -> crawl::Config {
    let mut config = bench.config();
    config.code[0].enhance.structure = structure;
    config.code[0].enhance.purpose = purpose;
    config
}

fn options(bench: &Bench, structure: bool, purpose: bool) -> Options {
    Options {
        index: bench.index.clone(),
        config: config(bench, structure, purpose),
        limits: governor::Limits {
            memory_mb: 400,
            share: governor::GraphicsShare::Full,
            pause_on_low_power: true,
            ..governor::Limits::default()
        },
        backfill: true,
        prune: false,
        restarted: false,
        linger: Duration::ZERO,
        new_limit: 50,
        wait_with_model: Duration::from_secs(30),
        home: String::new(),
    }
}

type Open = (
    Service<FakeSource, FakeHost>,
    Arc<Recorder>,
    Arc<Shared>,
    // Kept open: a service whose input is gone stops.
    std::sync::mpsc::SyncSender<app::service::Command>,
);

fn open_with(
    bench: &Bench,
    structure: bool,
    purpose: bool,
    source: Option<FakeSummarySource>,
) -> Open {
    let sink = Arc::new(Recorder::default());
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let shared = Arc::new(Shared::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let encoders = FakeSource::new();
    let mut service = Service::open(
        options(bench, structure, purpose),
        encoders,
        FakeHost::new(),
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    if let Some(source) = source {
        service.set_purpose_source(Box::new(source));
    }
    (service, sink, shared, tx)
}

fn open(bench: &Bench, source: FakeSummarySource) -> Open {
    open_with(bench, true, true, Some(source))
}

fn files(bench: &Bench) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(bench.code_index())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn code(bench: &Bench) {
    bench.write("Orders.cs", CSHARP);
    bench.write("cart.py", PYTHON);
}

fn reader(bench: &Bench) -> summaries::Reader {
    summaries::Reader::open(&bench.code_index(), purpose::summaries_config()).unwrap()
}

fn f16_bytes(v: &[f32]) -> Vec<u8> {
    v.iter()
        .flat_map(|x| half::f16::from_f32(*x).to_le_bytes())
        .collect()
}

fn orders_key() -> symbols::ContentKey {
    app::structure::key(
        *blake3::hash(CSHARP.as_bytes()).as_bytes(),
        outline::Language::CSharp,
    )
}

#[test]
fn a_folder_with_the_level_on_gets_a_sentence_and_a_vector_for_each_long_method_after_the_structure_level()
 {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, sink, _shared, _tx) = open(&bench, source);
    assert_eq!(service.serve().unwrap(), app::exit::DONE);
    let all: Vec<String> = sink
        .all()
        .iter()
        .filter_map(|e| e["event"].as_str().map(str::to_owned))
        .collect();
    let at = |name: &str| all.iter().position(|n| n == name).unwrap_or(usize::MAX);
    assert!(
        at("structure") < at("purpose") && at("purpose") < at("idle"),
        "{all:?}"
    );
    // Cancel and Total, not the one-line Count, and nothing of the Python file.
    let users = lm.users.lock().unwrap().clone();
    assert_eq!(users.len(), 2, "{users:?}");
    assert!(
        users[0].contains("Cancel") && users[1].contains("Total"),
        "{users:?}"
    );
    let stats = reader(&bench).stats().unwrap();
    assert_eq!((stats.summaries, stats.embedded), (2, 2));
    assert_eq!(
        (stats.contents_done, stats.short),
        (1, 1),
        "the short one is counted"
    );
    // The vector is the encoder's, of the sentence as a document.
    let found = reader(&bench).overlapping(&orders_key(), 6, 10).unwrap();
    let sentence = "It does what public void Cancel(int id) says.";
    let want = vector_of(&engine::query::prompts::document(
        Some("code/Orders.cs"),
        sentence,
    ));
    assert_eq!(found, vec![f16_bytes(&want)]);
    let idle = &sink.named("idle")[0];
    assert_eq!(idle["code_purpose"]["done"], 2);
    assert_eq!(idle["code_purpose"]["waiting"], 0);
}

#[test]
fn the_user_text_is_what_was_measured_with_and_without_a_class_doc() {
    let bench = Bench::new();
    bench.write("Orders.cs", CSHARP);
    bench.write("Plain.cs", "public class Plain\n{\n    public int Two(int a)\n    {\n        var b = a * 2;\n        return b;\n    }\n}\n");
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    let users = lm.users.lock().unwrap().clone();
    let cancel = users.iter().find(|u| u.contains("Cancel")).unwrap();
    assert_eq!(
        cancel,
        "Class: Shop.OrderService\nSignature: public class OrderService\nClass doc: Takes orders.\n\nMethod code:\n    public void Cancel(int id)\n    {\n        var order = Find(id);\n        order.State = 2;\n    }"
    );
    let two = users.iter().find(|u| u.contains("Two")).unwrap();
    assert_eq!(
        two,
        "Class: Plain\nSignature: public class Plain\n\nMethod code:\n    public int Two(int a)\n    {\n        var b = a * 2;\n        return b;\n    }"
    );
    assert!(
        !users.iter().any(|u| u.contains("Count")),
        "only the methods of 3 lines or more"
    );
    let systems = lm.systems.lock().unwrap().clone();
    assert_eq!(systems[0], purpose::SYSTEM);
}

#[test]
fn a_sentence_is_embedded_under_the_title_of_its_file() {
    let bench = Bench::new();
    code(&bench);
    let (source, _lm) = FakeSummarySource::new();
    let encoders = FakeSource::new();
    let log = encoders.log.clone();
    let sink: Arc<dyn Sink> = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let mut service = Service::open(
        options(&bench, true, true),
        encoders,
        FakeHost::new(),
        sink,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.set_purpose_source(Box::new(source));
    service.serve().unwrap();
    let path = bench.root.path().join("code").join("Orders.cs");
    let (_, title) = engine::cut::place_of(path.to_str().unwrap(), "");
    let wanted = engine::query::prompts::document(
        Some(&title),
        "It does what public void Cancel(int id) says.",
    );
    assert!(
        log.texts.lock().unwrap().contains(&wanted),
        "{wanted:?} in {:?}",
        log.texts.lock().unwrap()
    );
}

#[test]
fn the_model_and_the_encoder_are_never_alive_together_and_the_model_goes_first() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let sink = Arc::new(Recorder::default());
    let (_tx, rx) = std::sync::mpsc::sync_channel(16);
    let encoders = FakeSource::new();
    *encoders.log.other_live.lock().unwrap() = Some(lm.live.clone());
    let enc_log = encoders.log.clone();
    *lm.encoders.lock().unwrap() = Some(enc_log.clone());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut service = Service::open(
        options(&bench, true, true),
        encoders,
        FakeHost::new(),
        sink_dyn,
        rx,
        Arc::new(Shared::default()),
    )
    .unwrap();
    service.set_purpose_source(Box::new(source));
    service.serve().unwrap();
    assert_eq!(
        enc_log.overlapped.load(Ordering::SeqCst),
        0,
        "an encoder was opened with the model alive"
    );
    assert_eq!(
        lm.overlapped.load(Ordering::SeqCst),
        0,
        "the model was opened with an encoder alive"
    );
    assert_eq!(lm.opened.load(Ordering::SeqCst), 1);
    assert_eq!(lm.live.load(Ordering::SeqCst), 0, "the model is let go");
    assert_eq!(
        enc_log.live.load(Ordering::SeqCst),
        0,
        "and so is the encoder"
    );
    // The summaries were embedded after the files' own stretches: the encoder's texts end with them.
    let texts = enc_log.texts.lock().unwrap().clone();
    assert!(
        texts
            .last()
            .is_some_and(|t| t.starts_with("title: code/Orders.cs | text: It does what")),
        "{texts:?}"
    );
}

#[test]
fn the_level_is_off_unless_asked_for_and_the_model_is_never_opened() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, false, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert!(
        !files(&bench).iter().any(|n| n.starts_with("summaries")),
        "{:?}",
        files(&bench)
    );
    assert!(sink.named("idle")[0].get("code_purpose").is_none());
}

#[test]
fn it_needs_the_structure_level_and_without_it_nothing_runs() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open_with(&bench, false, true, Some(source));
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert!(!files(&bench).iter().any(|n| n.starts_with("summaries")));
}

#[test]
fn switching_it_off_deletes_its_files_and_only_those() {
    let bench = Bench::new();
    code(&bench);
    let (source, _gen) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    drop(service);
    assert!(files(&bench).contains(&"summaries.sqlite".to_owned()));
    let before: Vec<String> = files(&bench)
        .into_iter()
        .filter(|n| !n.starts_with("summaries") && !n.starts_with("purpose"))
        .collect();
    let (mut service, sink, _shared, _tx) = open_with(&bench, true, false, None);
    assert_eq!(sink.named("purpose_off").len(), 1);
    service.serve().unwrap();
    let after = files(&bench);
    assert!(
        !after
            .iter()
            .any(|n| n.starts_with("summaries") || n.starts_with("purpose")),
        "{after:?}"
    );
    assert_eq!(
        after, before,
        "the index and the structure level are as they were"
    );
}

#[test]
fn a_model_that_cannot_run_is_said_once_with_why_and_nothing_is_opened() {
    let bench = Bench::new();
    code(&bench);
    let (mut source, lm) = FakeSummarySource::new();
    source.unavailable = Some(Unavailable {
        why: "the descriptions need the graphics chip, and this app uses the processor only".into(),
        waiting: false,
    });
    let (mut service, sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    service.purpose_pass().unwrap();
    service.purpose_pass().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    let said = sink.named("purpose_unavailable");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0]["why"].as_str().unwrap().contains("processor only"));
}

#[test]
fn a_pass_that_finds_nothing_changed_opens_neither_model() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 1);
    let encoders = service.indexer().source.log.opened.load(Ordering::SeqCst);
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::Done);
    assert_eq!(lm.opened.load(Ordering::SeqCst), 1);
    assert_eq!(
        service.indexer().source.log.opened.load(Ordering::SeqCst),
        encoders
    );
}

#[test]
fn a_stop_in_the_middle_keeps_what_was_made_and_the_next_start_makes_only_the_rest() {
    let bench = Bench::new();
    code(&bench);
    let (mut source, lm) = FakeSummarySource::new();
    let (service, _sink, shared, _tx) = open_with(&bench, true, true, None);
    // The person stops the program while the second summary is being written.
    source.stop_after = Some((1, shared.clone()));
    let mut service = service;
    service.set_purpose_source(Box::new(source));
    let code = service.serve().unwrap();
    assert_eq!(code, app::exit::DONE);
    assert_eq!(
        reader(&bench).stats().unwrap().summaries,
        1,
        "the first one is kept"
    );
    assert_eq!(lm.cancelled.load(Ordering::SeqCst), 1);
    drop(service);
    let (source2, lm2) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source2);
    service.serve().unwrap();
    let users = lm2.users.lock().unwrap().clone();
    assert_eq!(
        users.len(),
        1,
        "only the method that was not done: {users:?}"
    );
    assert!(users[0].contains("Total"));
    let stats = reader(&bench).stats().unwrap();
    assert_eq!(
        (stats.summaries, stats.embedded, stats.contents_done),
        (2, 2, 1)
    );
}

#[test]
fn a_content_whose_model_fails_three_times_is_given_up_and_what_it_made_stays() {
    let bench = Bench::new();
    code(&bench);
    let (mut source, lm) = FakeSummarySource::new();
    source.fail_on = Some("Total".into());
    let (mut service, sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    for _ in 0..2 {
        service.purpose_pass().unwrap();
    }
    let stats = reader(&bench).stats().unwrap();
    assert_eq!((stats.given_up, stats.summaries), (1, 1), "{stats:?}");
    let calls = lm.calls.load(Ordering::SeqCst);
    service.purpose_pass().unwrap();
    assert_eq!(
        lm.calls.load(Ordering::SeqCst),
        calls,
        "not tried a fourth time"
    );
    assert_eq!(
        sink.named("error")
            .iter()
            .filter(|e| e["kind"] == "purpose")
            .count(),
        1,
        "said once"
    );
}

#[test]
fn a_pass_gives_way_to_backfill_being_switched_off_and_resumes_later() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    // A new method arrives, then backfill goes off before the pass.
    bench.write(
        "Orders.cs",
        &CSHARP.replace(
            "Count() => 1",
            "Count()\n    {\n        return Find(0).Items;\n    }",
        ),
    );
    service.sync_all().unwrap();
    service.structure_pass().unwrap();
    shared.backfill.store(false, Ordering::SeqCst);
    let before = lm.users.lock().unwrap().len();
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::BackfillOff);
    assert_eq!(
        lm.users.lock().unwrap().len(),
        before,
        "nothing written while backfill is off"
    );
}

#[test]
fn a_changed_file_has_its_new_methods_described_and_the_old_summaries_are_collected() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    bench.write(
        "Orders.cs",
        &CSHARP.replace("order.State = 2;", "order.State = 3;"),
    );
    service.sync_all().unwrap();
    service.indexer().run().unwrap();
    service.tidy().unwrap();
    service.structure_pass().unwrap();
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::Done);
    assert_eq!(lm.users.lock().unwrap().len(), 4, "both long methods again");
    let stats = reader(&bench).stats().unwrap();
    assert_eq!(
        stats.summaries, 2,
        "the first version's rows were taken out"
    );
}

#[test]
fn summaries_of_a_model_that_is_not_the_pinned_one_are_never_used() {
    // The key carries the model: a reader of another model's rows sees none.
    let bench = Bench::new();
    code(&bench);
    let (source, _gen) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    drop(service);
    let other = summaries::Config {
        model: "0".repeat(64),
        ..purpose::summaries_config()
    };
    let r = summaries::Reader::open(&bench.code_index(), other).unwrap();
    assert_eq!(r.stats().unwrap().summaries, 0);
}

/// Four C# files with a method each of three lines or more.
fn four_files(bench: &Bench) {
    for n in 0..4 {
        bench.write(
            &format!("F{n}.cs"),
            &format!("public class C{n}\n{{\n    public int M{n}(int a)\n    {{\n        var b = a + {n};\n        return b;\n    }}\n}}\n"),
        );
    }
}

#[test]
fn a_model_that_fails_for_every_content_gives_none_of_them_up_and_is_said_once() {
    let bench = Bench::new();
    four_files(&bench);
    for start in 0..4 {
        let (mut source, lm) = FakeSummarySource::new();
        source.fail_on = Some(String::new());
        source.probe_fails = true;
        let (mut service, sink, _shared, _tx) = open(&bench, source);
        service.serve().unwrap();
        let stats = reader(&bench).stats().unwrap();
        assert_eq!(
            (stats.given_up, stats.contents_done, stats.summaries),
            (0, 0, 0),
            "start {start}: {stats:?}"
        );
        // The third error in a row ends the pass: the fourth content is not even asked.
        assert_eq!(lm.calls.load(Ordering::SeqCst), 3, "start {start}");
        let said = sink
            .named("error")
            .iter()
            .filter(|e| e["kind"] == "purpose")
            .count();
        assert_eq!(said, 1, "start {start}: said once");
        // The pass does not come back in this process.
        service.purpose_pass().unwrap();
        assert_eq!(
            lm.calls.load(Ordering::SeqCst),
            3,
            "start {start}: it rests"
        );
    }
}

/// Files `A0..A2` whose method names say `Bad` (the fake model fails on them for ever) and `B0..B3` that are fine.
fn three_bad_then_good(bench: &Bench) {
    for (name, method) in [
        ("A0", "BadA0"),
        ("A1", "BadA1"),
        ("A2", "BadA2"),
        ("B0", "GoodB0"),
        ("B1", "GoodB1"),
        ("B2", "GoodB2"),
        ("B3", "GoodB3"),
    ] {
        bench.write(
            &format!("{name}.cs"),
            &format!("public class C{name}\n{{\n    public int {method}(int a)\n    {{\n        var b = a + 1;\n        return b;\n    }}\n}}\n"),
        );
    }
}

#[test]
fn three_contents_that_fail_for_ever_at_the_front_do_not_block_the_good_ones_and_are_given_up() {
    let bench = Bench::new();
    three_bad_then_good(&bench);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let (mut source, _lm) = FakeSummarySource::new();
        source.fail_on = Some("Bad".into());
        let (mut service, _sink, _shared, _tx) = open(&bench, source);
        service.serve().unwrap();
        let stats = reader(&bench).stats().unwrap();
        seen.push((stats.given_up, stats.contents_done));
    }
    assert_eq!(
        seen.last(),
        Some(&(3, 4)),
        "(given up, done) after each start: {seen:?}"
    );
}

#[test]
fn a_model_that_cannot_answer_the_known_good_request_is_broken_and_no_content_is_blamed() {
    let bench = Bench::new();
    three_bad_then_good(&bench);
    for _ in 0..4 {
        let (mut source, lm) = FakeSummarySource::new();
        source.fail_on = Some(String::new());
        source.probe_fails = true;
        let (mut service, _sink, _shared, _tx) = open(&bench, source);
        service.serve().unwrap();
        assert_eq!(lm.probes.load(Ordering::SeqCst), 1);
        let stats = reader(&bench).stats().unwrap();
        assert_eq!((stats.given_up, stats.contents_done), (0, 0));
    }
}

#[test]
fn tries_made_in_a_run_that_ended_with_the_model_dead_are_not_counted() {
    let bench = Bench::new();
    for (name, method) in [
        ("F0", "M0"),
        ("F1", "MBad1"),
        ("F2", "M2"),
        ("F3", "M3"),
        ("F4", "M4"),
        ("F5", "M5"),
    ] {
        bench.write(
            &format!("{name}.cs"),
            &format!("public class C{name}\n{{\n    public int {method}(int a)\n    {{\n        var b = a + 1;\n        return b;\n    }}\n}}\n"),
        );
    }
    // Start 1: a sentence, a failure of F1's own, a sentence, then the model dies on F3, F4 and F5.
    let (mut source, _lm) = FakeSummarySource::new();
    source.fail_on = Some("Bad".into());
    source.die_after = Some(3);
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    drop(service);
    // Starts 2 and 3: a healthy model that fails on F1 only, with a new good file each time so that it is seen to work.
    // F1 has had two tries, not three.
    for n in 0..2 {
        bench.write(
            &format!("G{n}.cs"),
            &format!("public class CG{n}\n{{\n    public int Fine{n}(int a)\n    {{\n        var b = a + 1;\n        return b;\n    }}\n}}\n"),
        );
        let (mut source, _lm) = FakeSummarySource::new();
        source.fail_on = Some("Bad".into());
        let (mut service, _sink, _shared, _tx) = open(&bench, source);
        service.serve().unwrap();
    }
    let stats = reader(&bench).stats().unwrap();
    assert_eq!(stats.given_up, 0, "{stats:?}");
}

#[test]
fn a_pass_that_could_not_describe_a_file_does_not_say_it_is_complete() {
    let bench = Bench::new();
    code(&bench);
    let (source, _lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    // Indexed and outlined, then the file is gone from disk before the level gets to it.
    service.sync_all().unwrap();
    service.indexer().run().unwrap();
    service.structure_pass().unwrap();
    std::fs::remove_file(bench.code().join("Orders.cs")).unwrap();
    service.purpose_pass().unwrap();
    assert!(
        !bench.code_index().join("purpose.mark").exists(),
        "a mark says nothing is left to do"
    );
}

fn open_host(bench: &Bench, source: FakeSummarySource, host: FakeHost) -> Open {
    let sink = Arc::new(Recorder::default());
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let shared = Arc::new(Shared::default());
    let sink_dyn: Arc<dyn Sink> = sink.clone();
    let mut service = Service::open(
        options(bench, true, true),
        FakeSource::new(),
        host,
        sink_dyn,
        rx,
        shared.clone(),
    )
    .unwrap();
    service.set_purpose_source(Box::new(source));
    (service, sink, shared, tx)
}

#[test]
fn a_governor_that_says_wait_ends_the_pass_before_any_model_is_opened() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let host = FakeHost {
        hot: true,
        stop_after_waits: Some(20),
        ..FakeHost::new()
    };
    let (mut service, _sink, _shared, _tx) = open_host(&bench, source, host);
    service.serve().unwrap();
    assert_eq!(lm.opened.load(Ordering::SeqCst), 0);
    assert_eq!(lm.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_sync_asked_for_ends_the_pass_and_nothing_is_written_until_it_has_run() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    bench.write(
        "Orders.cs",
        &CSHARP.replace("order.State = 2;", "order.State = 3;"),
    );
    service.sync_all().unwrap();
    service.indexer().run().unwrap();
    service.structure_pass().unwrap();
    let before = lm.calls.load(Ordering::SeqCst);
    shared.sync.store(true, Ordering::SeqCst);
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::SyncWanted);
    assert_eq!(lm.calls.load(Ordering::SeqCst), before);
    shared.sync.store(false, Ordering::SeqCst);
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::Done);
    assert!(
        lm.calls.load(Ordering::SeqCst) > before,
        "and then it goes on"
    );
}

#[test]
fn a_file_waiting_to_be_indexed_ends_the_pass() {
    let bench = Bench::new();
    code(&bench);
    let (source, lm) = FakeSummarySource::new();
    let (mut service, _sink, _shared, _tx) = open(&bench, source);
    service.serve().unwrap();
    bench.write(
        "Orders.cs",
        &CSHARP.replace("order.State = 2;", "order.State = 3;"),
    );
    service.sync_all().unwrap();
    // Queued and not indexed: a fresh file goes before the backlog.
    let before = lm.calls.load(Ordering::SeqCst);
    assert_eq!(service.purpose_pass().unwrap(), RunEnd::SyncWanted);
    assert_eq!(lm.calls.load(Ordering::SeqCst), before);
}
