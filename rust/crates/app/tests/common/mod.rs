//! A fake encoder, a fake computer and a few helpers, for the tests of the flow.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report
#![allow(dead_code)]

use app::emit::Recorder;
use app::encoder::{Embedded, EncodeFailure, Encoder, EncoderSource, Prepared};
use app::error::{Error, Result};
use app::host::Host;
use app::index_view::IndexView;
use app::indexer::{Indexer, RunEnd, Settings, Shared};
use governor::{Decision, Readings, Waited};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the fake encoder was asked, shared with the test.
#[derive(Default)]
pub struct Log {
    /// Every text it embedded, in order.
    pub texts: Mutex<Vec<String>>,
    /// Batches run.
    pub batches: AtomicUsize,
    /// Times a model was opened.
    pub opened: AtomicUsize,
    /// The sizes of the batches, in texts.
    pub sizes: Mutex<Vec<usize>>,
    /// The QoS class of the thread that ran each batch (0x09 background, 0x11 utility, 0x15 default).
    pub qos: Mutex<Vec<Option<u32>>>,
    /// Encoders alive now (opened and not yet dropped).
    pub live: AtomicUsize,
    /// Times an encoder was opened while the other model (see `other_live`) was alive.
    pub overlapped: AtomicUsize,
    /// How many of the other model (the summaries') are alive now, when a test cares that the two are never together.
    pub other_live: Mutex<Option<Arc<AtomicUsize>>>,
}

pub struct FakeSource {
    pub log: Arc<Log>,
    /// The batch (counting from 0 in this source's life) that fails as a killed process would.
    pub die_at_batch: Option<usize>,
    pub available: bool,
}

pub struct FakeEncoder {
    log: Arc<Log>,
    die_at_batch: Option<usize>,
    ran: usize,
}

impl FakeSource {
    pub fn new() -> FakeSource {
        FakeSource {
            log: Arc::new(Log::default()),
            die_at_batch: None,
            available: true,
        }
    }
}

impl EncoderSource for FakeSource {
    type Enc = FakeEncoder;
    fn available(&self) -> bool {
        self.available
    }
    fn open(&mut self) -> Result<FakeEncoder> {
        self.log.opened.fetch_add(1, Ordering::SeqCst);
        self.log.live.fetch_add(1, Ordering::SeqCst);
        let other = self.log.other_live.lock().unwrap().clone();
        if other.is_some_and(|n| n.load(Ordering::SeqCst) > 0) {
            self.log.overlapped.fetch_add(1, Ordering::SeqCst);
        }
        Ok(FakeEncoder {
            log: self.log.clone(),
            die_at_batch: self.die_at_batch,
            ran: 0,
        })
    }
}

impl Drop for FakeEncoder {
    fn drop(&mut self) {
        self.log.live.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A unit vector made from the text: the same text always gives the same one.
pub fn vector_of(text: &str) -> Vec<f32> {
    let mut reader = blake3::Hasher::new().update(text.as_bytes()).finalize_xof();
    let mut bytes = [0u8; 768 * 2];
    reader.fill(&mut bytes);
    let mut v: Vec<f32> = bytes
        .chunks(2)
        .map(|c| f32::from(u16::from_le_bytes([c[0], c[1]]) % 2001) / 1000.0 - 1.0)
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut v {
        *x /= norm;
    }
    v
}

impl Encoder for FakeEncoder {
    fn tokenize(&self, text: &str) -> std::result::Result<Vec<i32>, EncodeFailure> {
        // About a token a word, and two for the ends.
        Ok(vec![0; text.split_whitespace().count() + 2])
    }
    fn embed_tokens(
        &mut self,
        batch: &[Prepared<'_>],
    ) -> std::result::Result<Embedded, EncodeFailure> {
        let texts: Vec<&str> = batch.iter().map(|p| p.text).collect();
        self.embed(&texts)
    }
    fn embed(&mut self, texts: &[&str]) -> std::result::Result<Embedded, EncodeFailure> {
        if self.die_at_batch == Some(self.ran) {
            return Err(EncodeFailure {
                text: None,
                message: "killed".into(),
            });
        }
        self.ran += 1;
        self.log.batches.fetch_add(1, Ordering::SeqCst);
        self.log.sizes.lock().map(|mut s| s.push(texts.len())).ok();
        self.log
            .qos
            .lock()
            .map(|mut q| q.push(governor::current_qos_class()))
            .ok();
        let tokens = texts.iter().map(|t| t.split_whitespace().count() + 2).sum();
        if let Ok(mut all) = self.log.texts.lock() {
            all.extend(texts.iter().map(|t| (*t).to_owned()));
        }
        Ok(Embedded {
            vectors: texts.iter().map(|t| vector_of(t)).collect(),
            tokens,
            process_time: Duration::from_millis(20),
        })
    }
    fn set_threads(&mut self, _threads: u32) -> Result<()> {
        Ok(())
    }
    fn max_texts(&self) -> usize {
        16
    }
}

/// A clock that is a number, and readings a test can change.
pub struct FakeHost {
    pub now: Duration,
    pub footprint: u64,
    pub thermal: governor::Thermal,
    /// Footprint added once a model has been opened (a test of the memory limit).
    pub footprint_when: Option<(Arc<Log>, u64)>,
    /// Footprint added while a model is alive, and gone when it is let go (a test of making room by dropping it).
    pub footprint_while_live: Option<(Arc<Log>, u64)>,
    pub waits: Vec<Duration>,
    /// Each batch's time passes on the clock too.
    pub tick: Duration,
    /// Too hot to work once a model has been opened.
    pub hot_when: Option<Arc<Log>>,
    /// Too hot to work from the start.
    pub hot: bool,
    /// The wait that says it was stopped.
    pub stop_after_waits: Option<usize>,
    /// Over the memory limit once this many batches have run.
    pub over_after_batches: Option<(Arc<Log>, usize)>,
    /// Low Power Mode is on: a gate that is shut to backlog work and open to a fresh file for a while.
    pub low_power: bool,
    /// How many times the computer was read: one for each question put to the governor and one for each cost told to it.
    pub reads: usize,
    /// A request to sync arrives at this reading (a person's edit, while a pass is at work).
    pub sync_at_read: Option<(usize, Arc<app::indexer::Shared>)>,
}

impl FakeHost {
    pub fn new() -> FakeHost {
        FakeHost {
            now: Duration::from_secs(1),
            footprint: 100 << 20,
            thermal: governor::Thermal::Nominal,
            footprint_when: None,
            footprint_while_live: None,
            waits: Vec::new(),
            tick: Duration::from_millis(5),
            hot_when: None,
            hot: false,
            stop_after_waits: None,
            over_after_batches: None,
            low_power: false,
            reads: 0,
            sync_at_read: None,
        }
    }
}

impl Host for FakeHost {
    fn now(&self) -> Duration {
        self.now
    }
    fn readings(&mut self, _with_idle: bool) -> Readings {
        self.now += self.tick;
        self.reads += 1;
        if let Some((at, shared)) = &self.sync_at_read
            && self.reads == *at
        {
            shared.sync.store(true, Ordering::SeqCst);
        }
        let mut r = Readings::all_clear(self.footprint);
        if self.low_power {
            r.low_power = Some(true);
        }
        if let Some((log, extra)) = &self.footprint_when
            && log.opened.load(Ordering::SeqCst) > 0
        {
            r.footprint_bytes = Some(self.footprint + extra);
        }
        if let Some((log, extra)) = &self.footprint_while_live
            && log.live.load(Ordering::SeqCst) > 0
        {
            r.footprint_bytes = Some(self.footprint + extra);
        }
        if let Some((log, n)) = &self.over_after_batches
            && log.batches.load(Ordering::SeqCst) >= *n
        {
            r.footprint_bytes = Some(self.footprint + (500 << 20));
        }
        r.thermal = Some(self.thermal);
        if self.hot
            || self
                .hot_when
                .as_ref()
                .is_some_and(|l| l.opened.load(Ordering::SeqCst) > 0)
        {
            r.thermal = Some(governor::Thermal::Serious);
        }
        r
    }
    fn wait(&mut self, decision: &Decision, stop: &governor::StopSignal) -> Waited {
        let d = match decision {
            Decision::Rest { duration, .. } => *duration,
            Decision::Wait { recheck, .. } => *recheck,
            _ => Duration::ZERO,
        };
        self.waits.push(d);
        self.now += d;
        if stop.is_stopped() || self.stop_after_waits.is_some_and(|n| self.waits.len() >= n) {
            Waited::Stopped
        } else {
            Waited::Done
        }
    }
    fn pause(&mut self, duration: Duration, stop: &governor::StopSignal) -> Waited {
        self.waits.push(duration);
        self.now += duration;
        if stop.is_stopped() {
            Waited::Stopped
        } else {
            Waited::Done
        }
    }
    fn perf_cores(&mut self) -> u32 {
        8
    }
}

/// A folder of files, an index folder, and an indexer over them.
pub struct Bench {
    pub root: tempfile::TempDir,
    pub index: PathBuf,
}

impl Bench {
    pub fn new() -> Bench {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join("index");
        std::fs::create_dir_all(root.path().join("code")).unwrap();
        Bench { root, index }
    }

    /// The index as text, without the folder's name (every test has its own).
    pub fn dump(&self) -> String {
        dump(&self.code_index()).replace(self.root.path().to_str().unwrap_or("?"), "")
    }

    /// The dump while an indexer still holds the index open.
    pub fn dump_of(&self, _indexer: &Indexer<FakeSource, FakeHost>) -> String {
        self.dump()
    }

    /// The code index inside the index folder.
    pub fn code_index(&self) -> PathBuf {
        app::identity::Side::Code.dir(&self.index)
    }

    pub fn code(&self) -> PathBuf {
        self.root.path().join("code")
    }

    pub fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.code().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    pub fn config(&self) -> crawl::Config {
        let mut config = crawl::Config::default();
        config.code.push(crawl::CodeFolder::new(self.code()));
        config
    }

    /// Opens the index and makes an indexer over the code folder.
    pub fn indexer(
        &self,
        source: FakeSource,
        host: FakeHost,
    ) -> (Indexer<FakeSource, FakeHost>, Arc<Recorder>) {
        self.indexer_with(source, host, |_| {})
    }

    pub fn indexer_with(
        &self,
        source: FakeSource,
        host: FakeHost,
        tune: impl FnOnce(&mut Settings),
    ) -> (Indexer<FakeSource, FakeHost>, Arc<Recorder>) {
        let (writer, _) =
            store::Writer::open(&self.code_index(), app::identity::store_config("")).unwrap();
        let view = IndexView::open(&self.code_index()).unwrap();
        let config = self.config();
        let plan = crawl::Plan::new(&config);
        let mut settings = Settings::new(
            governor::Limits {
                memory_mb: 400,
                share: governor::GraphicsShare::Full,
                ..governor::Limits::default()
            },
            config.limits.clone(),
            String::new(),
        );
        tune(&mut settings);
        let sink = Arc::new(Recorder::default());
        let shared = Arc::new(Shared::default());
        shared.backfill.store(true, Ordering::SeqCst);
        let indexer = Indexer::new(
            writer,
            view,
            plan,
            settings,
            host,
            source,
            sink.clone(),
            shared,
        );
        (indexer, sink)
    }

    /// Looks at the folder and queues what is there.
    pub fn sync(&self, indexer: &mut Indexer<FakeSource, FakeHost>) -> app::sync::SyncSummary {
        let cancel = AtomicBool::new(false);
        app::sync::full(
            &mut indexer.writer,
            &indexer.view,
            &indexer.plan,
            &mut app::sync::Held::default(),
            std::time::Instant::now(),
            &cancel,
        )
        .unwrap()
    }
}

/// The index as a text to compare: files with the content they point at, and every content's stretches with their
/// lines, words and a hash of their vector. Paths, hashes and bytes only, never ids or row numbers.
pub fn dump(index: &Path) -> String {
    let fingerprint = app::identity::fingerprint();
    let view = IndexView::open(index).unwrap();
    let mut reader = store::Reader::open(index, &fingerprint).unwrap();
    let snapshot = reader.snapshot().unwrap();
    let mut out = String::new();
    for (path, kind, state, detail, hash, variant) in view.file_dump().unwrap() {
        out.push_str(&format!(
            "file {path} {kind} {state} {} {} {}\n",
            detail.unwrap_or_default(),
            hash.unwrap_or_default(),
            variant.unwrap_or_default()
        ));
    }
    for s in view.stretch_dump().unwrap() {
        let vector = match s.row {
            Some(row) => {
                let halves = snapshot.vectors().row(row as usize).unwrap();
                let bytes: Vec<u8> = halves
                    .iter()
                    .flat_map(|h| h.to_bits().to_le_bytes())
                    .collect();
                blake3::hash(&bytes).to_hex().to_string()[..16].to_owned()
            }
            None => "-".into(),
        };
        out.push_str(&format!(
            "stretch {} {} {} {} {}-{} {} {:?}\n",
            s.hash, s.variant, s.title, s.ordinal, s.first, s.last, vector, s.text
        ));
    }
    out
}

pub fn must_finish(end: Result<RunEnd>) -> RunEnd {
    match end {
        Ok(end) => end,
        Err(Error::Encoder(m)) if m == "killed" => panic!("killed when it should not have been"),
        Err(e) => panic!("{e}"),
    }
}
