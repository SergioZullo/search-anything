//! `search-service`: the searcher as a process, as `Sources/digup/SearchService.swift` is.
//!
//! One JSON request a line on stdin, one reply a line on stdout carrying the request's `id`:
//!
//! - `search` `{q, code, kinds, limit, meaning, prefix_last}` gives `{hits, strong, meaning, ms{embed, search}}` and
//!   `warning` when something was left out. Each hit has the fields of `digup search --json`, and new here `paths`: every
//!   path with the same content, the best copy first (`path` is the first).
//! - `embed_ahead` `{q, code}`, `text` `{segment}`, `reload`, `folders`, `prewarm`, `status`, `summaries`, `quit`.
//!
//! The model loads at the first query (or `prewarm`) and goes after `encoder_idle`; the process ends after `idle`
//! without a request, so its memory is back with the system. `render` `{path, kind: "pdf", loc, pixels}` is a PDF page's
//! picture, made by the PDF reader and answered as `{image: <path of a JPEG in <index>/previews>}` (`pictures`); the other
//! kinds (images and video) are the Swift engine's.

use crate::docworker::Config;
use crate::emit::{Sink, event};
use crate::encoder::{Encoder, EncoderSource};
use crate::error::{Error, Result};
use crate::identity::Side;
use crate::index_view::IndexView;
use crate::pictures::Pictures;
use crate::search::{Found, Hit, PURPOSE_TOP, Query, Searcher};
use engine::query::{code_query, prompts};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Vectors of recent queries kept (the panel sends what is typed on every key).
pub const CACHE_QUERIES: usize = 64;
/// Requests waiting while one is answered, in lines.
const REQUEST_QUEUE: usize = 256;
/// ... and in bytes, as the supervisor's queue for the indexing child is (`supervise::STDIN_QUEUE_BYTES`): 256 lines of
/// up to 1 MB each could otherwise be 256 MB. A request that would take the queue past it is not kept: it gets the error
/// reply with its id, in its place in the order.
pub const REQUEST_QUEUE_BYTES: usize = 4 << 20;
/// The most characters of a query that are looked at.
const MAX_QUERY_CHARS: usize = 4096;
/// The most hits one request may ask for.
pub const MAX_LIMIT: usize = 500;

/// The state of the encoder, as `status` says it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EncoderState {
    Stopped,
    Ready,
    Unavailable,
}

impl EncoderState {
    fn name(self) -> &'static str {
        match self {
            EncoderState::Stopped => "stopped",
            EncoderState::Ready => "ready",
            EncoderState::Unavailable => "unavailable",
        }
    }
}

/// Settings of the service.
pub struct Options {
    /// The index folder.
    pub index: PathBuf,
    /// The model goes after this long without a query.
    pub encoder_idle: Duration,
    /// The process ends after this long without a request.
    pub idle: Duration,
}

/// Where requests come from: a channel of lines. The queue made by [`queue_requests`] also keeps the account of the bytes
/// waiting, which taking a line gives back.
pub trait RequestSource {
    /// The next request line, waiting up to `wait`.
    fn next(&self, wait: Duration) -> std::result::Result<String, RecvTimeoutError>;

    /// A flag that is set when a `quit` has been read, so that work that takes a while (a render)
    /// can end at once. None for a source that has no such reading ahead.
    fn stop_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }
}

impl RequestSource for Receiver<String> {
    fn next(&self, wait: Duration) -> std::result::Result<String, RecvTimeoutError> {
        self.recv_timeout(wait)
    }
}

/// Request lines waiting, with the bytes they hold counted.
pub struct QueuedRequests {
    /// Each line with the bytes it was counted for (0 for a marker or a line that was too long).
    lines: Receiver<(String, usize)>,
    bytes: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl RequestSource for QueuedRequests {
    fn next(&self, wait: Duration) -> std::result::Result<String, RecvTimeoutError> {
        let (line, charged) = self.lines.recv_timeout(wait)?;
        // Taken off the account when it leaves the queue.
        self.bytes.fetch_sub(charged, Ordering::SeqCst);
        Ok(line)
    }

    fn stop_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.stop.clone())
    }
}

/// What the reader queues in place of a request it could not keep.
const QUEUE_FULL_OP: &str = "queue_full";

/// The service.
pub struct SearchService<S: EncoderSource> {
    options: Options,
    source: S,
    encoder: Option<S::Enc>,
    state: EncoderState,
    searchers: HashMap<Side, Searcher>,
    cache: VecDeque<(String, Box<[f32; 768]>)>,
    last: Instant,
    last_query: Instant,
    roots: Option<Vec<String>>,
    skipped: Vec<String>,
    code_roots: Option<Vec<String>>,
    code_skipped: Vec<String>,
    types: Vec<String>,
    sink: Arc<dyn Sink>,
    clock: Box<dyn Fn() -> Instant + Send>,
    pictures: Pictures,
    /// Set when a `quit` was read or the input ended: a render in progress is stopped by it.
    stop: Arc<AtomicBool>,
}

fn is_inside(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a path is under one of `folders` and none of `skipped` (`FolderSelection.isSearched`, without the rule about
/// hidden folders on the way: the index holds only what the crawl kept).
pub fn is_searched(path: &str, folders: &[String], skipped: &[String]) -> bool {
    folders.iter().any(|folder| {
        (path == folder || is_inside(path, folder))
            && !skipped
                .iter()
                .any(|skip| is_inside(skip, folder) && (path == skip || is_inside(path, skip)))
    })
}

impl<S: EncoderSource> SearchService<S> {
    /// Opens the index (and makes it, empty, when there is none).
    pub fn new(options: Options, source: S, sink: Arc<dyn Sink>) -> Result<SearchService<S>> {
        let now = Instant::now();
        let mut service = SearchService {
            source,
            encoder: None,
            state: EncoderState::Stopped,
            searchers: HashMap::new(),
            cache: VecDeque::new(),
            last: now,
            last_query: now,
            roots: None,
            skipped: Vec::new(),
            code_roots: None,
            code_skipped: Vec::new(),
            types: Vec::new(),
            sink,
            clock: Box::new(Instant::now),
            stop: Arc::new(AtomicBool::new(false)),
            pictures: Pictures::new(options.index.join("previews"), Config::this_program()),
            options,
        };
        service.open_searcher();
        Ok(service)
    }

    /// For tests: a clock to drive the idle timers.
    pub fn with_clock(mut self, clock: Box<dyn Fn() -> Instant + Send>) -> Self {
        self.last = clock();
        self.last_query = self.last;
        self.clock = clock;
        self
    }

    /// For tests: the PDF reader (and the limits it is held to) that makes the pictures.
    pub fn with_pdf_reader(mut self, reader: Config) -> Self {
        self.pictures = self.pictures.with_reader(reader);
        self
    }

    /// Lets go of the open indexes; the next request opens what it needs, and sees what indexing has added since.
    fn open_searcher(&mut self) {
        self.searchers.clear();
    }

    /// Whether this side has an index at all.
    fn has(&self, side: Side) -> bool {
        side.dir(&self.options.index)
            .join("engine.sqlite")
            .is_file()
    }

    /// One index, opened when first asked for: a search of code does not open the index of documents.
    fn searcher(&mut self, side: Side) -> Result<&mut Searcher> {
        if !self.searchers.contains_key(&side) {
            let opened = Searcher::open(&side.dir(&self.options.index))?;
            self.searchers.insert(side, opened);
        }
        self.searchers
            .get_mut(&side)
            .ok_or_else(|| Error::Settings("no index".into()))
    }

    /// `none` (no index on this side), `unreadable` (there, but it can't be opened) or `ready`.
    fn index_state(&mut self, side: Side) -> &'static str {
        if !self.has(side) {
            "none"
        } else if self.searcher(side).is_err() {
            "unreadable"
        } else {
            "ready"
        }
    }

    /// Vectors of an index, 0 for one that isn't there or can't be read.
    fn vectors(&mut self, side: Side) -> Result<usize> {
        if self.index_state(side) != "ready" {
            return Ok(0);
        }
        self.searcher(side)?.vector_count()
    }

    fn encoder(&mut self) -> Option<&mut S::Enc> {
        if self.encoder.is_none() {
            if self.state == EncoderState::Unavailable {
                return None;
            }
            let started = Instant::now();
            match self.source.open() {
                Ok(encoder) => {
                    self.encoder = Some(encoder);
                    self.state = EncoderState::Ready;
                    self.sink.emit(&event(
                        "encoder",
                        json!({"state": "ready", "seconds": (started.elapsed().as_secs_f64() * 100.0).round() / 100.0}),
                    ));
                }
                Err(e) => {
                    self.state = EncoderState::Unavailable;
                    let message: String = e.to_string().chars().take(300).collect();
                    self.sink.emit(&event(
                        "encoder",
                        json!({"state": "unavailable", "error": message}),
                    ));
                    return None;
                }
            }
        }
        self.encoder.as_mut()
    }

    fn stop_encoder(&mut self) {
        self.encoder = None;
        self.cache.clear();
        if self.state != EncoderState::Unavailable {
            self.state = EncoderState::Stopped;
        }
    }

    /// The query's vector, from the cache or the model; `None` when the model can't run (words still work).
    fn vector(&mut self, text: &str, code: bool) -> Option<Box<[f32; 768]>> {
        self.last_query = (self.clock)();
        let key = format!("{}{text}", if code { "code\0" } else { "" });
        if let Some(at) = self.cache.iter().position(|(k, _)| *k == key) {
            let entry = self.cache.remove(at)?;
            let v = entry.1.clone();
            self.cache.push_back(entry);
            return Some(v);
        }
        let prompt = if code {
            prompts::code_query(text)
        } else {
            prompts::query(text)
        };
        let encoder = self.encoder()?;
        let made = encoder.embed(&[prompt.as_str()]);
        match made {
            Ok(e) => {
                let first = e.vectors.into_iter().next()?;
                let mut out = Box::new([0f32; 768]);
                if first.len() != 768 {
                    return None;
                }
                out.copy_from_slice(&first);
                if self.cache.len() >= CACHE_QUERIES {
                    self.cache.pop_front();
                }
                self.cache.push_back((key, out.clone()));
                Some(out)
            }
            Err(e) => {
                eprintln!("encoder: {}", e.message);
                self.stop_encoder();
                None
            }
        }
    }

    /// A hit as the original's `hitFields` has it, with `paths`.
    pub fn hit_json(hit: &Hit) -> Value {
        let mut row = Map::new();
        row.insert("path".into(), hit.path.clone().into());
        row.insert("paths".into(), json!(hit.paths));
        row.insert("kind".into(), hit.kind.clone().into());
        row.insert("segment".into(), hit.segment.into());
        row.insert("segment_id".into(), json!(hit.segment_id.unwrap_or(0)));
        row.insert("score".into(), json!(hit.score));
        row.insert("modified".into(), json!(hit.modified));
        row.insert("size".into(), json!(hit.size));
        let mut info = json!(hit.info);
        if let Some(symbol) = &hit.symbol {
            // What the hit is inside of: added to what the original keeps of a file, never in its place.
            info["symbol"] = json!({"name": symbol.name, "kind": symbol.kind});
        }
        row.insert("info".into(), info);
        for (name, value) in [
            ("z", hit.z),
            ("cosine", hit.cosine),
            ("loc", hit.loc),
            ("loc_end", hit.loc_end),
            ("focus", hit.focus),
        ] {
            if let Some(v) = value {
                // The original writes line, page and part numbers as integers (the shell reads them as such); the
                // scores stay fractions.
                let whole = matches!(name, "loc" | "loc_end" | "focus") && v.fract() == 0.0;
                row.insert(name.into(), if whole { json!(v as i64) } else { json!(v) });
            }
        }
        if let Some(rank) = hit.keyword_rank {
            row.insert("keyword_rank".into(), json!(rank));
        }
        if let Some(excerpt) = &hit.excerpt {
            row.insert("excerpt".into(), excerpt.clone().into());
        }
        Value::Object(row)
    }

    /// What the shell is given of a hit's copies at most.
    const MAX_PATHS: usize = 100;

    /// Takes out what the folder choice or a missing file leaves out. Existence is looked at only for the paths that
    /// are returned (at most `MAX_PATHS` a hit); the number of the others is returned for each hit.
    fn filter(&self, found: &mut Found, code: bool) -> Vec<usize> {
        let mut more = Vec::new();
        let (roots, skipped) = if code {
            (&self.code_roots, &self.code_skipped)
        } else {
            (&self.roots, &self.skipped)
        };
        found.hits.retain_mut(|hit| {
            hit.paths.retain(|p| {
                roots.as_ref().is_none_or(|r| is_searched(p, r, skipped))
                    && !(!code
                        && self
                            .types
                            .iter()
                            .any(|t| p.to_lowercase().ends_with(&format!(".{t}"))))
            });
            let mut kept = Vec::new();
            let mut rest = 0;
            for p in std::mem::take(&mut hit.paths) {
                if kept.len() >= Self::MAX_PATHS {
                    rest += 1;
                } else if Path::new(&p).exists() {
                    kept.push(p);
                }
            }
            hit.paths = kept;
            if let Some(first) = hit.paths.first() {
                hit.path = first.clone();
                more.push(rest);
                true
            } else {
                false
            }
        });
        let scores: Vec<f64> = found.hits.iter().map(|h| h.score).collect();
        found.strong = engine::query::strong_count(&scores, engine::query::STRONG_RATIO);
        more
    }

    fn search(&mut self, request: &Value) -> Result<Value> {
        let full = request["q"].as_str().unwrap_or("");
        // At a character, never inside one.
        let text: String = full.chars().take(MAX_QUERY_CHARS).collect();
        let code = request["code"].as_bool().unwrap_or(false);
        let limit = match request.get("limit") {
            None => 40,
            Some(n) => n
                .as_u64()
                .map(|n| usize::try_from(n).unwrap_or(MAX_LIMIT))
                .ok_or_else(|| Error::Usage("limit must be a whole number, 0 or more".into()))?,
        }
        .clamp(1, MAX_LIMIT);
        let want_meaning = request["meaning"].as_bool().unwrap_or(true);
        let started = Instant::now();
        let vector = if want_meaning && !text.is_empty() {
            self.vector(&text, code)
        } else {
            None
        };
        let embedded = Instant::now();
        let mut query = Query::new(&text, code);
        query.vector = vector.clone();
        query.limit = limit;
        query.prefix_last = request["prefix_last"].as_bool().unwrap_or(false);
        // The symbols channel: off unless the request says so, and only for code.
        query.symbols = request["symbols"].as_bool().unwrap_or(false);
        query.kinds = request["kinds"].as_array().map(|k| {
            k.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
        // Wider than asked: what the folder choice or a missing file takes away is made up from the ones behind.
        query.limit = limit.saturating_mul(2).min(MAX_LIMIT * 2);
        let side = Side::of(code);
        if !self.has(side) {
            return Ok(json!({"hits": [], "strong": 0, "meaning": false, "index_state": "none"}));
        }
        // The purpose re-rank: only when asked for, only for code, only with a query vector and a summaries file. With the
        // flag off, or no file, nothing below differs from a search without the level.
        let purpose = code
            && request["purpose"].as_bool().unwrap_or(false)
            && vector.is_some()
            && self.searcher(side).is_ok_and(Searcher::purpose_ready);
        if purpose {
            query.limit = query.limit.max(PURPOSE_TOP * 2);
        } else if code && request["purpose"].as_bool().unwrap_or(false) {
            // A file that could not be opened is said once, though no re-rank came of it.
            self.say_purpose_problem(side);
        }
        let mut found = match self.searcher(side).and_then(|s| s.search(&query)) {
            Ok(found) => found,
            Err(e) => {
                // The index is there and can't be read: not the same as one with nothing in it.
                let message: String = e.to_string().chars().take(300).collect();
                return Ok(json!({
                    "hits": [], "strong": 0, "meaning": false, "index_state": "unreadable", "error": message,
                }));
            }
        };
        let mut more = self.filter(&mut found, code);
        if purpose && let Some(vector) = vector.as_deref() {
            self.rerank(side, &mut found, &mut more, vector);
        }
        found.hits.truncate(limit);
        more.truncate(limit);
        if code {
            // After the hits are final: `filter` may move a hit to another copy of the file. A failure of the symbols
            // file costs the labels, never the search.
            let problem = self.searcher(side).ok().and_then(|searcher| {
                searcher.label_hits(&mut found.hits);
                searcher.take_symbols_problem()
            });
            if let Some(problem) = problem {
                let message: String = problem.chars().take(300).collect();
                self.sink.emit(&event(
                    "error",
                    json!({"message": format!("{message}. Results go without class and method names until the index is opened again"), "fatal": false, "kind": "structure", "code": true}),
                ));
            }
        }
        let scores: Vec<f64> = found.hits.iter().map(|h| h.score).collect();
        found.strong = engine::query::strong_count(&scores, engine::query::STRONG_RATIO);
        Ok(json!({
            "hits": found.hits.iter().zip(&more).map(|(hit, more)| {
                let mut row = Self::hit_json(hit);
                if *more > 0 {
                    row["more_paths"] = (*more).into();
                }
                row
            }).collect::<Vec<_>>(),
            "strong": found.strong,
            "meaning": vector.is_some(),
            "index_state": "ready",
            "ms": {
                "embed": u64::try_from(embedded.duration_since(started).as_millis()).unwrap_or(u64::MAX),
                "search": u64::try_from(embedded.elapsed().as_millis()).unwrap_or(u64::MAX),
            },
        }))
    }

    /// Says what went wrong with the purpose level's file, once (the searcher keeps it until it is taken).
    fn say_purpose_problem(&mut self, side: Side) {
        let problem = self
            .searcher(side)
            .ok()
            .and_then(Searcher::take_purpose_problem);
        self.say_problem(problem);
    }

    fn say_problem(&self, problem: Option<String>) {
        if let Some(problem) = problem {
            let message: String = problem.chars().take(300).collect();
            self.sink.emit(&event(
                "error",
                json!({"message": format!("{message}. Results go without the descriptions' help until the index is opened again"), "fatal": false, "kind": "purpose", "code": true}),
            ));
        }
    }

    /// Puts the best of the hits in the order the purpose level gives them (see `Searcher::purpose_order`). A failure of
    /// its file costs the re-rank, never the search.
    fn rerank(
        &mut self,
        side: Side,
        found: &mut Found,
        more: &mut Vec<usize>,
        vector: &[f32; 768],
    ) {
        let (ordered, problem) = match self.searcher(side) {
            Ok(searcher) => {
                let ordered = searcher.purpose_order(&found.hits, vector);
                (ordered, searcher.take_purpose_problem())
            }
            Err(_) => (None, None),
        };
        if let Some((order, scores)) = ordered {
            let mut hits: Vec<Option<Hit>> = std::mem::take(&mut found.hits)
                .into_iter()
                .map(Some)
                .collect();
            let mut extra: Vec<Option<usize>> =
                std::mem::take(more).into_iter().map(Some).collect();
            let top = order.len();
            for &from in &order {
                if let (Some(mut hit), Some(rest)) = (hits[from].take(), extra[from].take()) {
                    hit.score = scores[from];
                    found.hits.push(hit);
                    more.push(rest);
                }
            }
            for i in top..hits.len() {
                if let (Some(hit), Some(rest)) = (hits[i].take(), extra[i].take()) {
                    found.hits.push(hit);
                    more.push(rest);
                }
            }
        }
        self.say_problem(problem);
    }

    /// How many methods the purpose level would describe in a code folder (`purpose_count`), for the cost shown in
    /// Settings before the level is switched on.
    fn purpose_count(&mut self, request: &Value) -> Result<Value> {
        let folder = request["folder"]
            .as_str()
            .ok_or_else(|| Error::Usage("which folder?".into()))?
            .to_owned();
        if !self.has(Side::Code) {
            return Ok(
                json!({"methods": 0, "files": 0, "not_outlined": 0, "structure": false, "capped": false}),
            );
        }
        let count = self.searcher(Side::Code)?.count_methods(&folder)?;
        Ok(json!({
            "methods": count.methods, "files": count.files, "not_outlined": count.not_outlined,
            "structure": count.structure, "capped": count.capped,
        }))
    }

    fn status(&mut self) -> Result<Value> {
        let mut reply = Map::new();
        reply.insert("encoder".into(), self.state.name().into());
        reply.insert(
            "index".into(),
            self.options.index.display().to_string().into(),
        );
        let (mut files, mut searchable, mut pending) = (0u64, 0u64, 0u64);
        let mut states = Map::new();
        for side in Side::BOTH {
            let vectors = self.vectors(side)?;
            reply.insert(
                if side.is_code() {
                    "code_vectors"
                } else {
                    "vectors"
                }
                .into(),
                vectors.into(),
            );
            let state = self.index_state(side);
            states.insert(
                if side.is_code() { "code" } else { "main" }.into(),
                state.into(),
            );
            if state != "ready" {
                continue;
            }
            let counts = self.searcher(side)?.counts()?;
            for (_, state, n) in &counts.files {
                files += n;
                match state {
                    store::State::Done | store::State::Partial => searchable += n,
                    store::State::Pending => pending += n,
                    _ => {}
                }
            }
        }
        reply.insert("index_state".into(), Value::Object(states));
        reply.insert("files".into(), files.into());
        reply.insert("searchable".into(), searchable.into());
        reply.insert("pending".into(), pending.into());
        reply.insert("unfinished".into(), 0.into());
        Ok(Value::Object(reply))
    }

    fn summaries(&mut self, request: &Value) -> Result<Value> {
        let code = request["code"].as_bool().unwrap_or(false);
        let roots = if code { &self.code_roots } else { &self.roots }
            .clone()
            .unwrap_or_default();
        let side = Side::of(code);
        if !self.has(side) {
            return Ok(json!({"roots": []}));
        }
        let view = IndexView::open(&side.dir(&self.options.index))?;
        let mut out = Vec::new();
        for root in roots {
            let folder = Path::new(&root);
            let missing = !folder.is_dir();
            let unreadable = !missing && std::fs::read_dir(folder).is_err();
            let mut states: std::collections::BTreeMap<&str, u64> = [
                ("indexed", 0),
                ("pending", 0),
                ("failed", 0),
                ("skipped", 0),
                ("unfinished", 0),
            ]
            .into();
            let mut kinds: std::collections::BTreeMap<String, u64> = Default::default();
            let mut reasons: std::collections::BTreeMap<String, u64> = Default::default();
            let mut total = 0usize;
            view.each_under(&root, |file| {
                total += 1;
                *kinds.entry(file.kind.clone()).or_default() += 1;
                match file.state.as_str() {
                    "done" => *states.entry("indexed").or_default() += 1,
                    "partial" => {
                        *states.entry("indexed").or_default() += 1;
                        *states.entry("unfinished").or_default() += 1;
                    }
                    "pending" => *states.entry("pending").or_default() += 1,
                    "failed" => *states.entry("failed").or_default() += 1,
                    _ => {
                        *states.entry("skipped").or_default() += 1;
                        *reasons
                            .entry(file.detail.clone().unwrap_or_else(|| "not read".into()))
                            .or_default() += 1;
                    }
                }
            })?;
            let mut fields = Map::new();
            fields.insert("path".into(), root.clone().into());
            fields.insert("missing".into(), missing.into());
            fields.insert("unreadable".into(), unreadable.into());
            for (k, v) in states {
                fields.insert(k.into(), v.into());
            }
            fields.insert("files".into(), total.into());
            fields.insert("kinds".into(), json!(kinds));
            fields.insert("skipped_reasons".into(), json!(reasons));
            out.push(Value::Object(fields));
        }
        Ok(json!({"roots": out}))
    }

    fn strings(request: &Value, name: &str) -> Option<Vec<String>> {
        request[name].as_array().map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
    }

    /// A PDF page's picture. Only a file in the folders searched is read, and none before they are known (`pictures`).
    fn render(&mut self, request: &Value) -> Result<Value> {
        let stop = self.stop.clone();
        let image = self
            .pictures
            .of(request, self.roots.as_deref(), &self.skipped, &|| {
                stop.load(Ordering::SeqCst)
            })?;
        Ok(json!({"image": image}))
    }

    /// One request. `Ok(None)` is `quit`.
    pub fn handle(&mut self, request: &Value) -> Result<Option<Value>> {
        let op = request["op"].as_str().unwrap_or("");
        let reply = match op {
            "search" => {
                let mut reply = self.search(request)?;
                if request["q"]
                    .as_str()
                    .is_some_and(|q| q.chars().nth(MAX_QUERY_CHARS).is_some())
                {
                    reply["cut"] = true.into();
                }
                reply
            }
            "embed_ahead" => {
                let text = request["q"].as_str().unwrap_or("");
                if !text.is_empty() {
                    let code = request["code"].as_bool().unwrap_or(false);
                    let _ = self.vector(text, code);
                }
                json!({"ok": true})
            }
            "text" => {
                let id = request["segment"]
                    .as_i64()
                    .ok_or_else(|| Error::Usage("which segment?".into()))?;
                let side = Side::of(request["code"].as_bool().unwrap_or(false));
                json!({"text": self.searcher(side)?.text(id)?})
            }
            "reload" => {
                self.open_searcher();
                let vectors = self.vectors(Side::Main)?;
                let code_vectors = self.vectors(Side::Code)?;
                json!({"ok": true, "vectors": vectors, "code_vectors": code_vectors})
            }
            "summaries" => self.summaries(request)?,
            "purpose_count" => self.purpose_count(request)?,
            "folders" => {
                if let Some(v) = Self::strings(request, "roots") {
                    self.roots = Some(v);
                }
                if let Some(v) = Self::strings(request, "skipped") {
                    self.skipped = v;
                }
                if let Some(v) = Self::strings(request, "types") {
                    self.types = v
                        .iter()
                        .map(|t| t.trim_start_matches('.').to_lowercase())
                        .collect();
                }
                if let Some(v) = Self::strings(request, "code_roots") {
                    self.code_roots = Some(v);
                }
                if let Some(v) = Self::strings(request, "code_skipped") {
                    self.code_skipped = v;
                }
                json!({"ok": true})
            }
            "prewarm" => {
                self.last_query = (self.clock)();
                let _ = self.encoder();
                let vectors = self.vectors(Side::Main)?;
                json!({"ok": true, "encoder": self.state.name(), "vectors": vectors})
            }
            "status" => self.status()?,
            "render" => self.render(request)?,
            "quit" => return Ok(None),
            "too_long" => return Err(Error::Usage("the request was longer than 1 MB".into())),
            QUEUE_FULL_OP => {
                return Err(Error::Usage(
                    "too many requests were waiting; this one was not kept".into(),
                ));
            }
            other => return Err(Error::Usage(format!("unknown op {other}"))),
        };
        Ok(Some(reply))
    }

    /// Looks at the clock: the model goes after `encoder_idle`. True when the process should end.
    pub fn tick(&mut self) -> bool {
        let now = (self.clock)();
        let idle = now.duration_since(self.last_query);
        if self.encoder.is_some() && idle > self.options.encoder_idle {
            self.stop_encoder();
            self.sink.emit(&event(
                "encoder",
                json!({"state": "stopped", "reason": "idle"}),
            ));
        }
        if now.duration_since(self.last) > self.options.idle {
            self.sink.emit(&event("exit", json!({"reason": "idle"})));
            return true;
        }
        false
    }

    /// Answers requests until `quit`, the end of input, or the idle time. The exit code.
    pub fn serve(&mut self, requests: &impl RequestSource) -> i32 {
        if let Some(flag) = requests.stop_flag() {
            self.stop = flag;
        }
        self.sink.emit(&event(
            "ready",
            json!({"index": self.options.index.display().to_string()}),
        ));
        loop {
            match requests.next(Duration::from_millis(500)) {
                Ok(line) => {
                    self.last = (self.clock)();
                    let request: Value = match serde_json::from_str(&line) {
                        Ok(v) => v,
                        Err(e) => {
                            // Nothing says which request it was, but it is still answered.
                            let message: String = e.to_string().chars().take(200).collect();
                            self.sink.emit(&json!({
                                "ok": false, "id": Value::Null, "error": format!("not a request: {message}"),
                            }));
                            continue;
                        }
                    };
                    let id = request.get("id").cloned().unwrap_or(Value::Null);
                    let reply = match self.handle(&request) {
                        Ok(Some(reply)) => reply,
                        Ok(None) => {
                            let mut reply = json!({"ok": true});
                            reply["id"] = id;
                            self.sink.emit(&reply);
                            return 0;
                        }
                        Err(e) => {
                            let message: String = e.to_string().chars().take(500).collect();
                            json!({"ok": false, "error": message})
                        }
                    };
                    let mut reply = reply;
                    reply["id"] = id;
                    self.sink.emit(&reply);
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.tick() {
                        return 0;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return 0,
            }
        }
    }
}

/// What the reader sends in place of a line over `lines::MAX_LINE`: the service answers it with an error that carries
/// the request's `id` when `head` (the first bytes of the line) holds it.
pub fn too_long(head: &str) -> String {
    json!({"op": "too_long", "id": id_in_head(head)}).to_string()
}

/// The `"id"` of a request that was cut off after its first bytes: a number or a string, a member of the outermost
/// object, found by reading the members one after another (so an `"id"` inside another member's value is not taken
/// for it). `null` when it isn't there, isn't a plain number or string, or comes after the part that was kept.
pub fn id_in_head(head: &str) -> Value {
    scan_id(head.as_bytes()).unwrap_or(Value::Null)
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// The string that starts at `b[i]` (a quote), and where it ends. `None` when it is not complete.
fn string_at(b: &[u8], i: usize) -> Option<(String, usize)> {
    let mut end = i + 1;
    loop {
        match b.get(end)? {
            b'\\' => end += 2,
            b'"' => break,
            _ => end += 1,
        }
    }
    let text = serde_json::from_slice::<String>(&b[i..=end]).ok()?;
    Some((text, end + 1))
}

/// Where the value that starts at `b[i]` ends. `None` when it is not complete in `b`.
fn skip_value(b: &[u8], i: usize) -> Option<usize> {
    match b.get(i)? {
        b'"' => string_at(b, i).map(|(_, end)| end),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut at = i;
            loop {
                match b.get(at)? {
                    b'"' => {
                        at = string_at(b, at)?.1;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at + 1);
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        }
        _ => {
            let mut at = i;
            while !matches!(b.get(at)?, b',' | b'}' | b']') && !b[at].is_ascii_whitespace() {
                at += 1;
            }
            Some(at)
        }
    }
}

fn scan_id(b: &[u8]) -> Option<Value> {
    let mut i = skip_space(b, 0);
    if b.get(i)? != &b'{' {
        return None;
    }
    i += 1;
    loop {
        i = skip_space(b, i);
        match b.get(i)? {
            b',' => {
                i += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let (key, next) = string_at(b, i)?;
        i = skip_space(b, next);
        if b.get(i)? != &b':' {
            return None;
        }
        i = skip_space(b, i + 1);
        let end = skip_value(b, i)?;
        if key == "id" {
            let value: Value = serde_json::from_slice(&b[i..end]).ok()?;
            return matches!(value, Value::Number(_) | Value::String(_)).then_some(value);
        }
        i = end;
    }
}

/// The error reply's request for a line that did not fit in the queue: only its id is kept.
fn queue_full(head: &str) -> String {
    json!({"op": QUEUE_FULL_OP, "id": id_in_head(head)}).to_string()
}

/// Lines of stdin as requests. A line over 1 MB is skipped without being kept and becomes `too_long(head)`.
pub fn read_requests() -> QueuedRequests {
    queue_requests(
        std::io::BufReader::new(std::io::stdin()),
        REQUEST_QUEUE_BYTES,
    )
}

/// Lines of `input` as requests, at most [`REQUEST_QUEUE`] waiting and at most `max_bytes` of them (a line that would
/// take the bytes past it, with something already waiting, is replaced by a small marker that is answered with an error
/// and its id; a single request alone in the queue is always kept, it is under 1 MB). Bytes are added before a line is
/// sent and given back when it is taken.
pub fn queue_requests<R: std::io::BufRead + Send + 'static>(
    input: R,
    max_bytes: usize,
) -> QueuedRequests {
    let (tx, rx) = mpsc::sync_channel(REQUEST_QUEUE);
    let bytes = Arc::new(AtomicUsize::new(0));
    let counted = bytes.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    std::thread::spawn(move || {
        let mut input = input;
        loop {
            let (line, charged) = match crate::lines::read_line(&mut input, crate::lines::MAX_LINE)
            {
                Ok(crate::lines::Line::Text(line)) => {
                    // Read ahead of the service, which may be busy with a render: it is told at once.
                    if line.contains("quit")
                        && serde_json::from_str::<Value>(&line).is_ok_and(|r| r["op"] == "quit")
                    {
                        stopping.store(true, Ordering::SeqCst);
                    }
                    let size = line.len();
                    let waiting = counted.load(Ordering::SeqCst);
                    if waiting > 0 && waiting.saturating_add(size) > max_bytes {
                        let head: String = line.chars().take(4096).collect();
                        (queue_full(&head), 0)
                    } else {
                        counted.fetch_add(size, Ordering::SeqCst);
                        (line, size)
                    }
                }
                Ok(crate::lines::Line::TooLong { head }) => (too_long(&head), 0),
                Ok(crate::lines::Line::End) | Err(_) => break,
            };
            if tx.send((line, charged)).is_err() {
                break;
            }
        }
    });
    QueuedRequests {
        lines: rx,
        bytes,
        stop,
    }
}

/// The text a "code:" query asks for, when it is one (the shell sends `code` as a field; the one-shot search takes
/// the prefix).
pub fn split_code(query: &str) -> (bool, String) {
    match code_query::text_of(query) {
        Some(text) => (true, text),
        None => (false, query.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quit_is_seen_as_it_is_read_even_before_the_service_takes_it() {
        let input = std::io::Cursor::new(
            b"{\"op\":\"render\",\"id\":1}\n{\"op\":\"quit\",\"id\":2}\n".to_vec(),
        );
        let queue = queue_requests(input, 1 << 20);
        let flag = queue.stop_flag().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.load(Ordering::SeqCst));
    }

    #[test]
    fn a_line_that_only_mentions_quit_is_not_a_quit() {
        let input = std::io::Cursor::new(b"{\"op\":\"search\",\"q\":\"quit smoking\"}\n".to_vec());
        let queue = queue_requests(input, 1 << 20);
        assert!(queue.next(Duration::from_secs(5)).is_ok());
        assert!(!queue.stop_flag().unwrap().load(Ordering::SeqCst));
    }

    #[test]
    fn the_id_is_read_from_the_start_of_a_request_that_was_cut_off() {
        let id = |head: &str| id_in_head(head);
        assert_eq!(id(r#"{"id":11,"op":"search","q":"abc"#), json!(11));
        assert_eq!(
            id(r#" {"op" : "search", "id" : "a\"b", "q":"#),
            json!("a\"b")
        );
        assert_eq!(
            id(r#"{"note":"\"id\": 5","list":[{"id":1}],"id":-2.5e1,"q""#),
            json!(-25.0)
        );
        // Not there, not plain, not complete, not an object.
        assert_eq!(id(r#"{"q":"abc"#), Value::Null);
        assert_eq!(id(r#"{"id":{"a":1},"q":"#), Value::Null);
        assert_eq!(id(r#"{"id":12"#), Value::Null);
        assert_eq!(id(r#"{"id":"abc"#), Value::Null);
        assert_eq!(id("xxxx"), Value::Null);
        assert_eq!(id(""), Value::Null);
    }
}
