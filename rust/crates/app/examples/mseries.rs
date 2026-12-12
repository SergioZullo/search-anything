//! Measurement tool for the Apple-silicon report (docs/BASELINE.md, "Apple silicon, 2026-12-12"). Nothing in the app
//! uses it; it only reads the app's parts.
//!
//! ```text
//! mseries index <engine's own index options: --index --models --limits --memory-limit --code-root, folders ...>
//!         [--ctx N] [--seqs N] [--device metal|processor] [--llama-threads N] [--csv FILE]
//!         [--dump-prompts FILE.json] [--dump-vectors FILE.bin]
//!     The one-shot `index`, with the encoder, the computer and the commit's start timed (the same flow, the same
//!     governor). Prints one JSON line: where the meaning stage's wall time went.
//! mseries cmp <index A> <index B>
//!     Cosine of the vectors the two indexes hold for the same stretch (same content hash, variant and ordinal): min,
//!     1st percentile, median, and the stretches only one of them has.
//! ```
#![allow(clippy::too_many_lines)]

use app::args::Args;
use app::emit::Sink;
use app::encoder::{Embedded, EncodeFailure, Encoder, EncoderSource, Prepared};
use app::error::{Error as AppError, Result as AppResult};
use app::host::{Host, RealHost, Rests};
use app::indexer::{RunEnd, Shared};
use app::service::{Options, Service};
use governor::{Decision, Readings, StopSignal, Waited};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[path = "../../llama/tests/common/footprint.rs"]
mod footprint;

// ---------------------------------------------------------------------------------------------------- the counters

static T0: OnceLock<Instant> = OnceLock::new();

fn ns_now() -> u64 {
    let t0 = T0.get_or_init(Instant::now);
    u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

const fn zero() -> AtomicU64 {
    AtomicU64::new(0)
}

/// Nanoseconds and counts. Each is added to from the one thread the indexer runs on.
static TOKEN_COUNT_NS: AtomicU64 = zero();
static TOKEN_COUNT_N: AtomicU64 = zero();
static EMBED_NS: AtomicU64 = zero();
static PROCESS_NS: AtomicU64 = zero();
static EMBED_CPU_NS: AtomicU64 = zero();
static SLEEP_NS: AtomicU64 = zero();
static SLEEP_ASKED_NS: AtomicU64 = zero();
static WAIT_NS: AtomicU64 = zero();
static READINGS_NS: AtomicU64 = zero();
static COMMIT_NS: AtomicU64 = zero();
static COMMITS: AtomicU64 = zero();
static AFTER_COMMIT_NS: AtomicU64 = zero();
/// When the last commit began (ns, plus one so that zero is "none"), and when it ended.
static COMMIT_BEGAN: AtomicU64 = zero();
static COMMIT_ENDED: AtomicU64 = zero();
static OPEN_BEGAN: AtomicU64 = zero();
static OPEN_ENDED: AtomicU64 = zero();
static PEAK_FOOTPRINT: AtomicU64 = zero();

fn add(counter: &AtomicU64, ns: u64) {
    counter.fetch_add(ns, Ordering::Relaxed);
}

fn get(counter: &AtomicU64) -> f64 {
    counter.load(Ordering::Relaxed) as f64 / 1e9
}

struct Batch {
    tokens: usize,
    texts: usize,
    process_ns: u64,
    embed_ns: u64,
}

static BATCHES: Mutex<Vec<Batch>> = Mutex::new(Vec::new());

/// The texts the encoder was given and the vectors it gave back, when `--dump-prompts` or `--dump-vectors` asks.
static DUMP_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DUMP: Mutex<Vec<(String, Vec<f32>)>> = Mutex::new(Vec::new());

/// FNV-1a, the same as `mseries_probe`'s, so the two tools' dumps can be compared.
fn fnv(text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Processor time (user plus system, all threads) so far.
fn cpu_ns() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` is a writable `rusage`; RUSAGE_SELF needs no other argument; the call only writes the struct.
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if status != 0 {
        return 0;
    }
    // SAFETY: `getrusage` returned 0, so it filled the struct.
    let usage = unsafe { usage.assume_init() };
    let micros = |t: libc::timeval| (t.tv_sec as u64) * 1_000_000 + t.tv_usec as u64;
    (micros(usage.ru_utime) + micros(usage.ru_stime)) * 1000
}

// -------------------------------------------------------------------------------------------------- the encoder

struct ProfSource {
    file: PathBuf,
    options: llama::Options,
}

struct ProfEncoder {
    inner: llama::TextEncoder,
    max_texts: usize,
}

impl EncoderSource for ProfSource {
    type Enc = ProfEncoder;

    fn available(&self) -> bool {
        self.file.is_file()
    }

    fn open(&mut self) -> AppResult<ProfEncoder> {
        if !self.file.is_file() {
            return Err(AppError::ModelMissing(self.file.clone()));
        }
        OPEN_BEGAN.store(ns_now() + 1, Ordering::Relaxed);
        let inner = llama::TextEncoder::open(&self.file, &self.options)?;
        OPEN_ENDED.store(ns_now() + 1, Ordering::Relaxed);
        Ok(ProfEncoder {
            inner,
            max_texts: self.options.max_sequences as usize,
        })
    }
}

fn failure(e: llama::Error) -> EncodeFailure {
    EncodeFailure {
        text: e.text_index(),
        message: e.to_string(),
    }
}

impl ProfEncoder {
    fn profiled(
        &mut self,
        texts: &[&str],
        tokens: Option<&[&[i32]]>,
    ) -> Result<Embedded, EncodeFailure> {
        let cpu0 = cpu_ns();
        let began = Instant::now();
        let mut batches = match tokens {
            Some(tokens) => self.inner.embed_tokens(tokens),
            None => self.inner.embed_batches(texts),
        };
        let first = match batches.next() {
            Some(Ok(batch)) => batch,
            Some(Err(e)) => return Err(failure(e)),
            None => {
                return Err(EncodeFailure {
                    text: None,
                    message: "no batch came back".into(),
                });
            }
        };
        if first.range != (0..texts.len()) {
            return Err(EncodeFailure {
                text: None,
                message: "the encoder took part of the texts as one batch".into(),
            });
        }
        let elapsed = nanos(began.elapsed());
        add(&EMBED_NS, elapsed);
        add(&EMBED_CPU_NS, cpu_ns().saturating_sub(cpu0));
        let process_ns = nanos(first.process_time);
        add(&PROCESS_NS, process_ns);
        if let Some(bytes) = footprint::current() {
            PEAK_FOOTPRINT.fetch_max(bytes, Ordering::Relaxed);
        }
        if DUMP_ON.load(Ordering::Relaxed)
            && let Ok(mut dump) = DUMP.lock()
        {
            for (t, v) in texts.iter().zip(&first.vectors) {
                dump.push(((*t).to_owned(), v.as_slice().to_vec()));
            }
        }
        if let Ok(mut log) = BATCHES.lock() {
            log.push(Batch {
                tokens: first.tokens,
                texts: texts.len(),
                process_ns,
                embed_ns: elapsed,
            });
        }
        Ok(Embedded {
            vectors: first
                .vectors
                .iter()
                .map(|v| v.as_slice().to_vec())
                .collect(),
            tokens: first.tokens,
            process_time: first.process_time,
        })
    }
}

impl Encoder for ProfEncoder {
    fn tokenize(&self, text: &str) -> Result<Vec<i32>, EncodeFailure> {
        let began = Instant::now();
        let n = self.inner.tokens(text).map_err(failure);
        add(&TOKEN_COUNT_NS, nanos(began.elapsed()));
        add(&TOKEN_COUNT_N, 1);
        n
    }

    fn embed(&mut self, texts: &[&str]) -> Result<Embedded, EncodeFailure> {
        self.profiled(texts, None)
    }

    fn embed_tokens(&mut self, batch: &[Prepared<'_>]) -> Result<Embedded, EncodeFailure> {
        let texts: Vec<&str> = batch.iter().map(|p| p.text).collect();
        let tokens: Vec<&[i32]> = batch.iter().map(|p| p.tokens).collect();
        self.profiled(&texts, Some(&tokens))
    }

    fn set_threads(&mut self, threads: u32) -> AppResult<()> {
        let n = std::num::NonZeroU32::new(threads.max(1))
            .ok_or_else(|| AppError::Encoder("no threads".into()))?;
        Ok(self.inner.set_threads(n)?)
    }

    fn max_texts(&self) -> usize {
        self.max_texts
    }
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

// ------------------------------------------------------------------------------------------------------- the host

struct ProfHost {
    inner: RealHost,
}

impl ProfHost {
    /// The first time the flow looks at the clock or the computer after a commit ended: what came between (the rest
    /// of the commit's bookkeeping and, when a load is next, reading the owed text back from the index).
    fn after_commit(&self) {
        let ended = COMMIT_ENDED.swap(0, Ordering::Relaxed);
        if ended != 0 {
            add(&AFTER_COMMIT_NS, (ns_now() + 1).saturating_sub(ended));
        }
    }
}

impl Host for ProfHost {
    fn rests(&self) -> Rests {
        self.inner.rests()
    }

    fn now(&self) -> Duration {
        let began = COMMIT_BEGAN.swap(0, Ordering::Relaxed);
        if began != 0 {
            let ended = ns_now() + 1;
            add(&COMMIT_NS, ended.saturating_sub(began));
            add(&COMMITS, 1);
            COMMIT_ENDED.store(ended, Ordering::Relaxed);
        }
        self.inner.now()
    }

    fn readings(&mut self, with_idle: bool) -> Readings {
        self.after_commit();
        let began = Instant::now();
        let r = self.inner.readings(with_idle);
        add(&READINGS_NS, nanos(began.elapsed()));
        r
    }

    fn wait(&mut self, decision: &Decision, stop: &StopSignal) -> Waited {
        let began = Instant::now();
        let waited = self.inner.wait(decision, stop);
        match decision {
            Decision::Rest { duration, .. } => {
                add(&SLEEP_NS, nanos(began.elapsed()));
                add(&SLEEP_ASKED_NS, nanos(*duration));
            }
            _ => add(&WAIT_NS, nanos(began.elapsed())),
        }
        waited
    }

    fn pause(&mut self, duration: Duration, stop: &StopSignal) -> Waited {
        self.inner.pause(duration, stop)
    }

    fn perf_cores(&mut self) -> u32 {
        self.inner.perf_cores()
    }
}

fn before_vectors(_: &mut store::Writer) {
    COMMIT_BEGAN.store(ns_now() + 1, Ordering::Relaxed);
}

struct Quiet;

impl Sink for Quiet {
    fn emit(&self, _: &Value) {}
}

// ------------------------------------------------------------------------------------------------------- `index`

/// Takes my own options out of the list; what is left is the engine's command line.
fn take(list: &mut Vec<String>, name: &str) -> Result<Option<String>, Box<dyn Error>> {
    if let Some(i) = list.iter().position(|a| a == name) {
        let value = list
            .get(i + 1)
            .cloned()
            .ok_or_else(|| format!("{name} needs a value"))?;
        list.drain(i..=i + 1);
        return Ok(Some(value));
    }
    Ok(None)
}

fn index(mut list: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut llama_options = llama::Options::default();
    if let Some(v) = take(&mut list, "--ctx")? {
        llama_options.context_tokens = v.parse()?;
    }
    if let Some(v) = take(&mut list, "--seqs")? {
        llama_options.max_sequences = v.parse()?;
    }
    if let Some(v) = take(&mut list, "--llama-threads")? {
        llama_options.threads = std::num::NonZeroU32::new(v.parse()?);
    }
    if let Some(v) = take(&mut list, "--device")? {
        llama_options.device = match v.as_str() {
            "metal" => llama::Device::Metal,
            "processor" => llama::Device::Processor,
            other => return Err(format!("--device is metal or processor, not {other}").into()),
        };
    }
    let csv = take(&mut list, "--csv")?;
    let dump_prompts = take(&mut list, "--dump-prompts")?;
    let dump_vectors = take(&mut list, "--dump-vectors")?;
    DUMP_ON.store(
        dump_prompts.is_some() || dump_vectors.is_some(),
        Ordering::Relaxed,
    );
    let args = Args::parse(&list)?;
    let options = Options::from_args(&args)?;
    let share = format!("{:?}", options.limits.share);
    let source = ProfSource {
        file: args.models()?.join(app::encoder::MODEL_FILE),
        options: llama_options.clone(),
    };
    let started = Instant::now();
    let _ = ns_now();
    let (_tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut service = Service::open_leaving_structure(
        options,
        source,
        ProfHost {
            inner: RealHost::new(),
        },
        Arc::new(Quiet),
        rx,
        Arc::new(Shared::default()),
    )?;
    service.indexer().settings.before_vectors = before_vectors;
    service
        .indexer()
        .shared
        .backfill
        .store(true, Ordering::SeqCst);
    let (summary, end) = service.once()?;
    let wall = started.elapsed().as_secs_f64();
    let stats = service.indexer().stats.clone();
    let rests = service.rests();
    let mut left = 0u64;
    let mut owed = 0u64;
    let mut vectors = 0u64;
    for side in service.indexer().sides() {
        service.indexer().activate(side);
        left += service.indexer().writer.pending_count(None)?;
        let counts = service.indexer().writer.counts()?;
        owed += counts.owed;
        vectors += counts.vectors;
    }
    let log = BATCHES.lock().map_err(|_| "the batch log is poisoned")?;
    let tokens: usize = log.iter().map(|b| b.tokens).sum();
    let texts: usize = log.iter().map(|b| b.texts).sum();
    if let Some(path) = csv {
        let mut out = String::from("tokens,texts,process_ms,embed_ms\n");
        for b in log.iter() {
            out.push_str(&format!(
                "{},{},{:.3},{:.3}\n",
                b.tokens,
                b.texts,
                b.process_ns as f64 / 1e6,
                b.embed_ns as f64 / 1e6
            ));
        }
        std::fs::write(path, out)?;
    }
    if DUMP_ON.load(Ordering::Relaxed) {
        let dump = DUMP.lock().map_err(|_| "the dump is poisoned")?;
        // Once per text (the last vector of it), in the order the texts first came.
        let mut seen: BTreeMap<u64, usize> = BTreeMap::new();
        let mut order: Vec<usize> = Vec::new();
        for (i, (t, _)) in dump.iter().enumerate() {
            match seen.get(&fnv(t)) {
                Some(&at) => order[at] = i,
                None => {
                    seen.insert(fnv(t), order.len());
                    order.push(i);
                }
            }
        }
        if let Some(path) = &dump_prompts {
            let texts: Vec<&str> = order.iter().map(|&i| dump[i].0.as_str()).collect();
            std::fs::write(path, serde_json::to_string(&texts)?)?;
        }
        if let Some(path) = &dump_vectors {
            let mut bytes = Vec::new();
            for &i in &order {
                bytes.extend_from_slice(&fnv(&dump[i].0).to_le_bytes());
                for x in &dump[i].1 {
                    bytes.extend_from_slice(&x.to_le_bytes());
                }
            }
            std::fs::write(path, bytes)?;
        }
    }
    // The meaning stage's wall time: from the model's load to the end of the run.
    let meaning_from = OPEN_ENDED.load(Ordering::Relaxed).saturating_sub(1) as f64 / 1e9;
    let words_wall = OPEN_BEGAN.load(Ordering::Relaxed).saturating_sub(1) as f64 / 1e9;
    let model_load = (get(&OPEN_ENDED) - get(&OPEN_BEGAN)).max(0.0);
    let meaning_wall = (wall - meaning_from).max(0.0);
    let embed = get(&EMBED_NS);
    let process = get(&PROCESS_NS);
    let token_count = get(&TOKEN_COUNT_NS);
    let sleep = get(&SLEEP_NS);
    let commit = get(&COMMIT_NS);
    let after_commit = get(&AFTER_COMMIT_NS);
    let readings = get(&READINGS_NS);
    let accounted = embed + token_count + sleep + commit + after_commit + readings + get(&WAIT_NS);
    let valid = matches!(end, RunEnd::Done | RunEnd::BackfillOff) && left == 0 && owed == 0;
    let line = json!({
        "share": share,
        "ctx": llama_options.context_tokens, "seqs": llama_options.max_sequences,
        "valid": valid, "end": format!("{end:?}"), "left": left, "owed": owed, "vectors": vectors,
        "engine_wall_s": wall, "files_new": summary.added,
        "stretches": stats.encoded, "batches": stats.batches, "tokens": tokens, "texts": texts,
        "tokens_per_batch": tokens as f64 / log.len().max(1) as f64,
        "texts_per_batch": texts as f64 / log.len().max(1) as f64,
        "words_stage_s": words_wall, "model_load_s": model_load, "meaning_wall_s": meaning_wall,
        "busy_process_s": process,
        "embed_call_s": embed,
        "embed_prep_s": embed - process,
        "token_count_s": token_count, "token_count_calls": TOKEN_COUNT_N.load(Ordering::Relaxed),
        "embed_cpu_s": get(&EMBED_CPU_NS),
        "commit_s": commit, "commits": COMMITS.load(Ordering::Relaxed),
        "after_commit_s": after_commit,
        "readings_s": readings,
        "sleep_s": sleep, "sleep_asked_s": get(&SLEEP_ASKED_NS), "wait_s": get(&WAIT_NS),
        "other_s": meaning_wall - accounted,
        "busy_share_of_meaning": process / meaning_wall.max(0.001),
        "tokens_per_busy_s": tokens as f64 / process.max(0.001),
        "tokens_per_meaning_s": tokens as f64 / meaning_wall.max(0.001),
        "rests": rests.count,
        "peak_footprint_mb": PEAK_FOOTPRINT.load(Ordering::Relaxed) as f64 / 1e6,
        "process_cpu_s": cpu_ns() as f64 / 1e9,
    });
    println!("{line}");
    std::process::exit(i32::from(!valid));
}

// --------------------------------------------------------------------------------------------------------- `cmp`

type Vectors = BTreeMap<(String, String, i64), Vec<f32>>;

/// Every vector an index holds, by the content's hash and variant and the stretch's place in it.
fn load(dir: &Path) -> Result<Vectors, Box<dyn Error>> {
    let db = rusqlite::Connection::open_with_flags(
        dir.join("engine.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let bytes = std::fs::read(dir.join("vectors.f16"))?;
    let mut out = Vectors::new();
    let mut q = db.prepare(
        "SELECT hex(c.hash), c.variant, s.ordinal, s.vec_row FROM stretches s JOIN contents c ON c.id = s.content \
         WHERE s.vec_row IS NOT NULL",
    )?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        let (hash, variant, ordinal, vec_row): (String, String, i64, i64) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        let at = store::HEADER_BYTES + usize::try_from(vec_row)? * store::ROW_BYTES;
        let raw = bytes
            .get(at..at + store::ROW_BYTES)
            .ok_or("a vector row is past the end of the file")?;
        let v: Vec<f32> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| half::f16::from_le_bytes(*c).to_f32())
            .collect();
        out.insert((hash, variant, ordinal), v);
    }
    Ok(out)
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut na, mut nb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    dot / (na.sqrt() * nb.sqrt())
}

fn cmp(a: &Path, b: &Path) -> Result<(), Box<dyn Error>> {
    let mut all = Vec::new();
    let (mut only_a, mut only_b) = (0usize, 0usize);
    for side in ["code", "main"] {
        let (da, db) = (a.join(side), b.join(side));
        if !da.join("engine.sqlite").is_file() || !db.join("engine.sqlite").is_file() {
            continue;
        }
        let (va, vb) = (load(&da)?, load(&db)?);
        for (key, x) in &va {
            match vb.get(key) {
                Some(y) => all.push(cosine(x, y)),
                None => only_a += 1,
            }
        }
        only_b += vb.keys().filter(|k| !va.contains_key(*k)).count();
    }
    all.sort_by(|x, y| x.total_cmp(y));
    let pick = |p: f64| all[((all.len() as f64 - 1.0) * p).round() as usize];
    if all.is_empty() {
        return Err("no vectors in common".into());
    }
    println!(
        "{}",
        json!({"compared": all.len(), "only_a": only_a, "only_b": only_b,
               "min": pick(0.0), "p01": pick(0.01), "median": pick(0.5), "max": pick(1.0)})
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err("mseries index|cmp ... (see the top of the file)".into());
    }
    let command = args.remove(0);
    match command.as_str() {
        "index" => index(args),
        "cmp" => match args.as_slice() {
            [a, b] => cmp(Path::new(a), Path::new(b)),
            _ => Err("mseries cmp <index A> <index B>".into()),
        },
        other => Err(format!("unknown command {other}").into()),
    }
}
