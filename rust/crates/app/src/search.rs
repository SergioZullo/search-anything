//! Search: meaning and words over the index, as `Searcher.swift` does it, with the ranking in `engine::rank`.
//!
//! Differences from the original, all listed in the report:
//! - One index holds code and other files. A search for code ("code: …") looks at code files only and any other at the
//!   rest, but the z scale (mean and deviation of the cosines) covers every vector of the index, where the original's
//!   code index had its own. The same on an index of code alone.
//! - Files with the same content are one hit; `paths` lists them all, best first.

use crate::error::Result;
use crate::index_view::IndexView;
use crate::structure;
use engine::kinds::FileKind;
use engine::rank::{self, Candidate, Scale};
use engine::{lookup, query};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use store::Target;

/// What is asked.
#[derive(Clone, Debug)]
pub struct Query {
    /// The words typed (without "code:").
    pub text: String,
    /// The query's vector, when meaning is wanted and the encoder could make one.
    pub vector: Option<Box<[f32; 768]>>,
    /// A search of code: only code files, names looked up as names.
    pub code: bool,
    /// Only these kinds (by name), whatever the query says.
    pub kinds: Option<Vec<String>>,
    /// At most this many hits.
    pub limit: usize,
    /// Meaning counts from this many deviations.
    pub z_gate: f64,
    /// Words weigh this much against meaning. `None`: the original's (2 for files, 1 for code).
    pub word_weight: Option<f64>,
    /// The last word is a start of a word (typing).
    pub prefix_last: bool,
    /// Only files under these folders. `None`: everywhere.
    pub folders: Option<Vec<String>>,
    /// Code only: the symbols of the structure level are searched by the words too and fused with the results. Off
    /// unless asked for (DECISIONS 12): the ranking is the one it always was.
    pub symbols: bool,
}

impl Query {
    /// A search with the original's defaults.
    pub fn new(text: &str, code: bool) -> Query {
        Query {
            text: text.to_owned(),
            vector: None,
            code,
            kinds: None,
            limit: 20,
            z_gate: rank::Z_GATE,
            word_weight: None,
            prefix_last: false,
            folders: None,
            symbols: false,
        }
    }
}

/// One result.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// The path of the best copy.
    pub path: String,
    /// Every path with this content, the best copy first.
    pub paths: Vec<String>,
    /// The kind of file.
    pub kind: String,
    /// "lines", "cells", "chunk", "page", "description" (what a model wrote of a document) or "name".
    pub segment: &'static str,
    /// The stretch the hit points at (none for a name).
    pub segment_id: Option<i64>,
    /// The ranking score.
    pub score: f64,
    /// Seconds since 1970.
    pub modified: f64,
    /// Bytes.
    pub size: u64,
    /// What the original keeps of a file: `chunks` for a document, `lines` and `repo` for code.
    pub info: std::collections::BTreeMap<String, String>,
    /// How far the best stretch stands out.
    pub z: Option<f64>,
    /// Its cosine.
    pub cosine: Option<f64>,
    /// Place among the word matches, from 1.
    pub keyword_rank: Option<usize>,
    /// First line of the stretch.
    pub loc: Option<f64>,
    /// Last line of the stretch.
    pub loc_end: Option<f64>,
    /// The line to open at, for code.
    pub focus: Option<f64>,
    /// A line of the text, with the matched words between « and ».
    pub excerpt: Option<String>,
    /// The innermost class or method around the hit's line, when the folder has the structure level on. Added after
    /// ranking (`Searcher::label_hits`); it never changes where a hit stands.
    pub symbol: Option<SymbolLabel>,
}

/// What the hit is inside of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolLabel {
    /// The qualified name: `Acme.Orders.OrderService.Cancel`.
    pub name: String,
    /// What it is, as `outline::Kind::name` says: "method", "class".
    pub kind: &'static str,
}

/// The most code files `Searcher::count_methods` looks at: a folder of a million files is answered with what the first
/// 200,000 hold, and says so.
pub const MAX_COUNT_FILES: u64 = 200_000;

/// The most code files `count_methods` walks past, of any folder, and the longest it walks: past either, the count says it
/// is a lower bound (`capped`).
pub const MAX_COUNT_SCANNED: u64 = 1_000_000;
/// The longest `count_methods` walks.
pub const MAX_COUNT_TIME: std::time::Duration = std::time::Duration::from_secs(3);

/// What `Searcher::count_methods` found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MethodCount {
    /// Methods of three lines or more.
    pub methods: u64,
    /// C# files under the folder.
    pub files: u64,
    /// Contents (of those files) with no outline yet: the number of methods is at least what it says.
    pub not_outlined: u64,
    /// The structure level's file is there.
    pub structure: bool,
    /// More files than the count looks at.
    pub capped: bool,
}

/// What a search found.
#[derive(Debug)]
pub struct Found {
    /// Best first.
    pub hits: Vec<Hit>,
    /// How many of them are strong (`query::strong_count`).
    pub strong: usize,
    /// Vectors in the index.
    pub vectors: usize,
}

/// Reads an index to search it.
pub struct Searcher {
    reader: store::Reader,
    view: IndexView,
    threads: usize,
    /// Where the person's home is: the walk up from a file to its repo stops there.
    home: String,
    /// What a content looks like (stretches, last line), for the hits shown: at most `SHAPES` kept.
    shapes: std::collections::HashMap<i64, (usize, u32)>,
    /// The index's folder.
    dir: PathBuf,
    /// The structure level's file, when there is one and it can be read.
    sym: SymbolsSide,
    /// The purpose level's file, when there is one and it can be read.
    pur: SummariesSide,
}

/// Symbols that match the words are asked for this many at most, for the channel.
const SYMBOL_LIMIT: usize = 50;
/// Reciprocal rank fusion's constant, the conventional one (Cormack et al., 2009): a place `r` in a list is worth
/// `1 / (60 + r)`. Fixed; only the weight below was tuned.
const RRF_K: f64 = 60.0;
/// How much a place in the symbols' list is worth against the same place in the code search's own list, which weighs 1.
/// The one number of the channel: 0.5, the best of 0.5, 1, 2 and 4 on the tune split of the owner's C# eval (2026-12-11),
/// where every step up was worse. Even so it ranked worse than the code search alone (rust/DECISIONS.md, intended
/// differences), which is why the request flag is off by default.
const SYMBOL_WEIGHT: f64 = 0.5;

/// How many of the code search's best hits the purpose level re-ranks (the plain top 50, as measured).
pub const PURPOSE_TOP: usize = 50;
/// How much the best description's cosine with the query counts in a hit's score: `score + PURPOSE_WEIGHT x cosine`.
/// The one number of the re-rank. Offline it was 2 (R@1 7 to 8, R@5 11 to 15, R@10 13 to 16 of 20 on the tune split of the
/// owner's C# eval); with the finished code and a real pass, 2026-12-12: W=1 gave 8, 14, 16, W=2 gave 8, 15, 16 and W=3 gave
/// 8, 16, 16 (one question more at R@5), none worse than without. 2 is kept (rust/DECISIONS.md, 15).
pub const PURPOSE_WEIGHT: f64 = 2.0;

/// How far above the gate a description's meaning must stand for a document to be found by its description alone
/// (DECISIONS 16). A description is a model's guess of a document, a sentence or two that is near many queries, and it
/// only ever rescues a file whose own pages did not stand out. Measured 2026-12-13 on the testbed's two evals (85
/// queries, 12 descriptions, the real model and encoder), with the gate at 2: of the 40 hits found by a description
/// alone, none was the right file and the highest z was 4.02; 2.5 puts the bar at 4.5, above all of them. The testbed has
/// no query that a description answers, so this bar is set by what must not be found, not by what should be.
pub const DESCRIPTION_Z_MARGIN: f64 = 2.5;
/// The share of the query's words a description must hold for a document to be found by its words alone: all of them.
/// With half (what a page needs) the testbed's "grocery list" and "INV-2041" each found an unrelated document by one
/// word of its description; with all of them none did (2026-12-13).
pub const DESCRIPTION_COVERAGE: f64 = 1.0;

/// The structure level's file as a search sees it: opened when it is there, left when it is gone or has failed.
#[derive(Default)]
struct SymbolsSide {
    reader: Option<symbols::Reader>,
    /// It could not be opened or failed in use: not tried again until the index is opened again.
    failed: bool,
    /// What went wrong, for the service to say once.
    problem: Option<String>,
    /// Which file the reader was opened on (see [`file_id`]).
    opened: Option<FileId>,
}

/// The purpose level's file as a search sees it: opened when it is there, left when it is gone or has failed.
#[derive(Default)]
struct SummariesSide {
    reader: Option<summaries::Reader>,
    failed: bool,
    problem: Option<String>,
    opened: Option<FileId>,
}

impl SummariesSide {
    fn refresh(&mut self, dir: &Path) {
        let path = dir.join(summaries::DB_FILE);
        let now = file_id(&path);
        if now.is_none() {
            self.reader = None;
            self.failed = false;
            self.opened = None;
            return;
        }
        // A file that was deleted and made again is another file: see `SymbolsSide::refresh`.
        if self.opened.is_some() && self.opened != now {
            self.reader = None;
            self.failed = false;
        }
        if self.reader.is_some() || self.failed {
            return;
        }
        match summaries::Reader::open(dir, crate::purpose::summaries_config()) {
            Ok(reader) => {
                self.reader = Some(reader);
                self.opened = now;
            }
            Err(summaries::Error::NotFound(_)) => {}
            Err(e) => {
                // Remembered as the file it was: a file made again in its place (a damaged one set aside) is tried anew.
                self.opened = now;
                self.fail(&e);
            }
        }
    }

    fn fail(&mut self, error: &summaries::Error) {
        self.problem.get_or_insert_with(|| error.to_string());
        self.reader = None;
        self.failed = true;
    }
}

/// Which file a path names, so that the same name for another file is noticed: the device and inode where there are
/// such, otherwise when it was created.
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(path: &Path) -> Option<FileId> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let created = meta
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((created.as_secs(), u64::from(created.subsec_nanos())))
}

impl SymbolsSide {
    /// Opens the file when it has appeared, forgets it when it has gone.
    fn refresh(&mut self, dir: &Path) {
        let path = dir.join(symbols::DB_FILE);
        let now = file_id(&path);
        if now.is_none() {
            self.reader = None;
            self.failed = false;
            self.opened = None;
            return;
        }
        // A file that was deleted and made again (switched off and on, a damaged one set aside) is another file: the
        // reader of the old one would go on answering from it, unlinked, and never see the new outlines.
        if self.opened.is_some() && self.opened != now {
            self.reader = None;
            self.failed = false;
        }
        if self.reader.is_some() || self.failed {
            return;
        }
        match symbols::Reader::open(dir, structure::symbols_config()) {
            Ok(reader) => {
                self.reader = Some(reader);
                self.opened = now;
            }
            // Made a moment ago and not yet given its tables: the next search looks again.
            Err(symbols::Error::NotFound(_)) => {}
            Err(e) => self.fail(&e),
        }
    }

    /// A failure: no more symbols for this index, whatever the search itself does. A search never decides that the file
    /// is damaged (it leaves no note to have it set aside): only the writer, which owns the file, finds that out.
    fn fail(&mut self, error: &symbols::Error) {
        self.problem.get_or_insert_with(|| error.to_string());
        self.reader = None;
        self.failed = true;
    }
}

/// Contents whose shape is kept between searches.
const SHAPES: usize = 512;

/// Whether a query is looked at for words standing together: documents only, with words found, and not a lookup
/// (codes, ids, numbers) or an identifier, whose words are not a phrase.
fn together_wanted(is_code: bool, lookup: bool, identifier: bool, has_words: bool) -> bool {
    !is_code && !lookup && !identifier && has_words
}

struct Word {
    file: i64,
    stretch: Option<i64>,
    snippet: Option<String>,
    original: Option<String>,
}

impl Searcher {
    /// Opens the index folder.
    pub fn open(dir: &Path) -> Result<Searcher> {
        let reader = store::Reader::open(dir, &crate::identity::fingerprint())?;
        let view = IndexView::open(dir)?;
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
        Ok(Searcher {
            reader,
            view,
            threads,
            home: std::env::var("HOME").unwrap_or_default(),
            shapes: std::collections::HashMap::new(),
            dir: dir.to_owned(),
            sym: SymbolsSide::default(),
            pur: SummariesSide::default(),
        })
    }

    /// What went wrong with the structure level's file since this was last asked, said in words. Once for a failure.
    pub fn take_symbols_problem(&mut self) -> Option<String> {
        self.sym.problem.take()
    }

    /// Whether `summaries.sqlite` is there and can be read: a search then re-ranks when asked to.
    pub fn purpose_ready(&mut self) -> bool {
        self.pur.refresh(&self.dir);
        self.pur.reader.is_some()
    }

    /// What went wrong with the purpose level's file since this was last asked, said in words. Once for a failure.
    pub fn take_purpose_problem(&mut self) -> Option<String> {
        self.pur.problem.take()
    }

    /// The order the best [`PURPOSE_TOP`] of `hits` (best first) take when each one's score is raised by
    /// [`PURPOSE_WEIGHT`] times the cosine of the query with the best description of a method whose lines overlap the
    /// hit's, and those scores. Never adds a hit, and a hit with no description keeps its score. `None` when there is no
    /// file or nothing was found, or the file failed (the search goes on without it). Ties keep the code search's order.
    pub fn purpose_order(
        &mut self,
        hits: &[Hit],
        vector: &[f32; 768],
    ) -> Option<(Vec<usize>, Vec<f64>)> {
        self.pur.refresh(&self.dir);
        let reader = self.pur.reader.as_ref()?;
        let top = hits.len().min(PURPOSE_TOP);
        let mut scores: Vec<f64> = hits.iter().take(top).map(|h| h.score).collect();
        let mut raised = false;
        let mut failure = None;
        for (i, hit) in hits.iter().take(top).enumerate() {
            if hit.kind != FileKind::Code.as_str() {
                continue;
            }
            let (Some(language), Some(first), Some(last)) =
                (structure::language_of(&hit.path), hit.loc, hit.loc_end)
            else {
                continue;
            };
            let Ok(Some(hash)) = self.view.hash_of_path(&hit.path) else {
                continue;
            };
            let key = structure::key(hash, language);
            match reader.overlapping(&key, first as u32, last as u32) {
                Ok(vectors) => {
                    let best = vectors
                        .iter()
                        .map(|v| cosine_f16(vector, v))
                        .fold(None, |best: Option<f64>, c| {
                            Some(best.map_or(c, |b| b.max(c)))
                        });
                    if let Some(best) = best {
                        scores[i] += PURPOSE_WEIGHT * best;
                        raised = true;
                    }
                }
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = failure {
            self.pur.fail(&e);
            return None;
        }
        if !raised {
            return None;
        }
        let mut order: Vec<usize> = (0..top).collect();
        // Stable: equal scores keep the code search's order.
        order.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]));
        Some((order, scores))
    }

    /// Methods of three lines or more in the outlines of the C# files under `folder` (what the purpose level would write a
    /// sentence for), counted from the code index and `symbols.sqlite`; nothing is read from the files. At most
    /// [`MAX_COUNT_FILES`] files are looked at (`capped`).
    pub fn count_methods(&mut self, folder: &str) -> Result<MethodCount> {
        self.sym.refresh(&self.dir);
        let mut count = MethodCount::default();
        let mut seen: HashSet<[u8; 32]> = HashSet::new();
        let mut after = String::new();
        let (began, mut scanned) = (std::time::Instant::now(), 0u64);
        'walk: loop {
            let page = self.view.code_files_after(&after, 1000)?;
            let Some(last) = page.last.clone() else { break };
            after = last;
            for (path, hash) in page.files {
                // Files of every folder are walked past to find this one's: the walk is bounded by what it looks at, and by
                // time, so that a folder with few files in a huge index does not hold the search service.
                scanned += 1;
                if scanned > MAX_COUNT_SCANNED || began.elapsed() > MAX_COUNT_TIME {
                    count.capped = true;
                    break 'walk;
                }
                if !structure::is_inside(&path, folder) {
                    continue;
                }
                let Some(language) = structure::language_of(&path) else {
                    continue;
                };
                if !crate::purpose::described(language) {
                    continue;
                }
                count.files += 1;
                if count.files > MAX_COUNT_FILES {
                    count.capped = true;
                    break 'walk;
                }
                if !seen.insert(hash) {
                    continue;
                }
                let key = structure::key(hash, language);
                let Some(reader) = self.sym.reader.as_ref() else {
                    count.not_outlined += 1;
                    continue;
                };
                // A failure of the file is an error of the count, not a number: a count of 0 would be shown as "nothing to do".
                match reader.status(&key).map_err(|e| {
                    crate::error::Error::Settings(format!("the outlines can't be read: {e}"))
                })? {
                    symbols::Status::Outlined => {
                        count.methods += reader
                            .count_spans(
                                &key,
                                outline::Kind::Method,
                                crate::purpose::MIN_METHOD_LINES,
                            )
                            .map_err(|e| {
                                crate::error::Error::Settings(format!(
                                    "the outlines can't be read: {e}"
                                ))
                            })?;
                    }
                    _ => count.not_outlined += 1,
                }
            }
            if !page.full {
                break;
            }
        }
        count.structure = self.sym.reader.is_some();
        Ok(count)
    }

    /// Labels code hits with the innermost symbol around their line, when `symbols.sqlite` is there: the `focus` line,
    /// else the first line of the stretch. A hit with no file content or no known language gets none; a failure of the
    /// symbols file ends the labelling (never the search). Ranking is not touched.
    pub fn label_hits(&mut self, hits: &mut [Hit]) {
        let mut sym = std::mem::take(&mut self.sym);
        sym.refresh(&self.dir);
        if let Some(reader) = sym.reader.as_ref() {
            for hit in hits.iter_mut() {
                if hit.kind != FileKind::Code.as_str() {
                    continue;
                }
                let (Some(language), Some(line)) =
                    (structure::language_of(&hit.path), hit.focus.or(hit.loc))
                else {
                    continue;
                };
                let Ok(Some(hash)) = self.view.hash_of_path(&hit.path) else {
                    continue;
                };
                let key = structure::key(hash, language);
                match reader.symbol_at(&key, line as u32) {
                    Ok(Some(found)) => {
                        hit.symbol = Some(SymbolLabel {
                            name: found.qualified_name,
                            kind: found.kind.name(),
                        });
                    }
                    Ok(None) => {}
                    Err(e) => {
                        sym.fail(&e);
                        break;
                    }
                }
            }
        }
        self.sym = sym;
    }

    /// Vectors in the index (live rows).
    pub fn vector_count(&mut self) -> Result<usize> {
        let snapshot = self.reader.snapshot()?;
        Ok(snapshot.vectors().live_rows())
    }

    /// The text of a stretch.
    pub fn text(&mut self, stretch: i64) -> Result<Option<String>> {
        let snapshot = self.reader.snapshot()?;
        Ok(snapshot.stretch(stretch)?.map(|s| s.text))
    }

    /// Counts for a status line: (files, searchable, pending, vectors).
    pub fn counts(&mut self) -> Result<store::Counts> {
        let snapshot = self.reader.snapshot()?;
        Ok(snapshot.counts()?)
    }

    /// Looks at the index as it is now.
    pub fn search(&mut self, q: &Query) -> Result<Found> {
        // The symbols' state is taken out for the search and put back on every way out, an error included: a `?` must not
        // leave this searcher with a default one (a damaged file reopened, a problem not yet said forgotten).
        let mut sym = std::mem::take(&mut self.sym);
        let found = self.search_with(q, &mut sym);
        self.sym = sym;
        found
    }

    fn search_with(&mut self, q: &Query, sym: &mut SymbolsSide) -> Result<Found> {
        if q.symbols && q.code {
            sym.refresh(&self.dir);
        }
        let snapshot = self.reader.snapshot()?;
        let view = &self.view;
        let is_code = q.code;
        let word_weight = q.word_weight.unwrap_or(if is_code {
            rank::CODE_WORD_WEIGHT
        } else {
            rank::WORD_WEIGHT
        });
        let kind_ok = |kind: &str| -> bool {
            if let Some(kinds) = &q.kinds {
                return kinds.iter().any(|k| k == kind);
            }
            (kind == FileKind::Code.as_str()) == is_code
        };
        let folder_ok = |path: &str| -> bool {
            q.folders.as_ref().is_none_or(|folders| {
                folders.iter().any(|f| {
                    let f = f.trim_end_matches('/');
                    path.strip_prefix(f)
                        .is_some_and(|rest| rest.starts_with('/'))
                })
            })
        };
        let mut files: HashMap<i64, Option<store::FileInfo>> = HashMap::new();
        let mut file_of =
            |snapshot: &store::Snapshot<'_>, id: i64| -> Result<Option<store::FileInfo>> {
                if let Some(known) = files.get(&id) {
                    return Ok(known.clone());
                }
                let info = snapshot.file(id)?;
                files.insert(id, info.clone());
                Ok(info)
            };
        let mut allowed = |snapshot: &store::Snapshot<'_>, id: i64| -> Result<bool> {
            Ok(file_of(snapshot, id)?.is_some_and(|f| kind_ok(&f.kind) && folder_ok(&f.path)))
        };

        // Meaning: every vector scored, a scale from all of them, each file's best stretch.
        let vectors = snapshot.vectors();
        // file → (z, cosine, row)
        let mut best: HashMap<i64, (f64, f64, usize)> = HashMap::new();
        // The same for a file's description (DECISIONS 16): kept apart, so that it never takes the place of a page.
        let mut best_desc: HashMap<i64, (f64, f64, usize)> = HashMap::new();
        let mut scale: Option<Scale> = None;
        let mut content_files: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut files_for = |snapshot: &store::Snapshot<'_>, content: i64| -> Result<Vec<i64>> {
            if let Some(f) = content_files.get(&content) {
                return Ok(f.clone());
            }
            let ids: Vec<i64> = snapshot
                .files_of_content(content)?
                .iter()
                .map(|f| f.id)
                .collect();
            content_files.insert(content, ids.clone());
            Ok(ids)
        };
        if let Some(vector) = q.vector.as_deref()
            && vectors.live_rows() > 0
        {
            let total = vectors.rows();
            // The scale is the pages' own: the scan leaves a description's vector out of its sums, so that having
            // descriptions never moves a page's z (DECISIONS 16). Nothing is computed here for that: the rows of
            // descriptions are a bit each in the snapshot, one a described document.
            let mut k = 1024usize.min(total);
            loop {
                let found = vectors.try_nearest(vector, k, self.threads, None)?;
                let stats = found.stats;
                let sc = Scale::from_sums(stats.count, stats.sum, stats.sum_sq);
                scale = Some(sc);
                let rows: Vec<u64> = found.hits.iter().map(|h| h.row as u64).collect();
                let contents = view.contents_of_rows(&rows)?;
                best.clear();
                best_desc.clear();
                for hit in &found.hits {
                    let Some(content) = contents.get(&(hit.row as u64)) else {
                        continue;
                    };
                    let z = sc.z(hit.score);
                    let is_desc = vectors.is_apart(hit.row);
                    for file in files_for(&snapshot, *content)? {
                        let into = if is_desc { &mut best_desc } else { &mut best };
                        if into.get(&file).is_none_or(|b| z > b.0) && allowed(&snapshot, file)? {
                            into.insert(file, (z, f64::from(hit.score), hit.row));
                        }
                    }
                }
                let last_z = found.hits.last().map(|h| sc.z(h.score));
                let exhausted = found.hits.len() < k || k >= total;
                if exhausted || last_z.is_none_or(|z| z < q.z_gate) {
                    break;
                }
                k = k.saturating_mul(4).min(total);
            }
        }

        // Words.
        let terms = query::terms(&q.text);
        let identifier = if is_code {
            lookup::identifier(&q.text)
        } else {
            None
        };
        let mut patterns = match &identifier {
            Some(id) => vec![lookup::phrase(id)],
            None => query::patterns(&terms, q.prefix_last),
        };
        if identifier.is_none() {
            for i in 0..terms.len().min(patterns.len()) {
                if engine::swift::count(&terms[i]) >= 3
                    && !patterns[i].ends_with('*')
                    && !snapshot.keyword_exists(&patterns[i])?
                {
                    patterns[i].push('*');
                }
            }
        }
        let mut words: Vec<Word> = Vec::new();
        let mut coverage: HashMap<i64, f64> = HashMap::new();
        // Files whose only word match is in their description, with that stretch (DECISIONS 16).
        let mut described: Vec<Word> = Vec::new();
        if !patterns.is_empty() {
            let expression = patterns.join(" OR ");
            let mut seen: HashSet<i64> = HashSet::new();
            let found = snapshot.keyword_search(&expression, 1000)?;
            // Which of the (at most 1000) stretch hits are descriptions: one query for all of them.
            let stretch_ids: Vec<i64> = found
                .iter()
                .filter_map(|h| match h.target {
                    Target::Stretch { id, .. } => Some(id),
                    Target::Name { .. } => None,
                })
                .collect();
            let descriptions = snapshot.description_stretches(&stretch_ids)?;
            'rows: for hit in found {
                let candidates: Vec<(i64, Option<i64>)> = match hit.target {
                    Target::Name { file } => vec![(file, None)],
                    Target::Stretch { id, content } => files_for(&snapshot, content)?
                        .into_iter()
                        .map(|f| (f, Some(id)))
                        .collect(),
                };
                for (file, stretch) in candidates {
                    if words.len() >= 100 {
                        break 'rows;
                    }
                    if !allowed(&snapshot, file)? {
                        continue;
                    }
                    // A description never takes the place of the file's own words: it waits, and is looked at only
                    // for a file with none.
                    if stretch.is_some_and(|id| descriptions.contains(&id)) {
                        if !seen.contains(&file) && !described.iter().any(|w| w.file == file) {
                            described.push(Word {
                                file,
                                stretch,
                                snippet: hit.snippet.clone(),
                                original: hit.original.clone(),
                            });
                        }
                        continue;
                    }
                    if !seen.insert(file) {
                        continue;
                    }
                    words.push(Word {
                        file,
                        stretch,
                        snippet: hit.snippet.clone(),
                        original: hit.original.clone(),
                    });
                }
            }
            if !words.is_empty() {
                let ids: Vec<i64> = words.iter().map(|w| w.file).collect();
                for pattern in &patterns {
                    for file in snapshot.files_matching(pattern, &ids)? {
                        *coverage.entry(file).or_default() += 1.0 / patterns.len() as f64;
                    }
                }
            }
            // A file found only by its description counts when the description holds enough of the query's words.
            described.retain(|w| !seen.contains(&w.file));
            if !described.is_empty() {
                let ids: Vec<i64> = described.iter().map(|w| w.file).collect();
                let mut share: HashMap<i64, f64> = HashMap::new();
                for pattern in &patterns {
                    for file in snapshot.files_matching_description(pattern, &ids)? {
                        *share.entry(file).or_default() += 1.0 / patterns.len() as f64;
                    }
                }
                for w in described {
                    let held = share.get(&w.file).copied().unwrap_or(0.0);
                    if held >= DESCRIPTION_COVERAGE && words.len() < 100 {
                        coverage.insert(w.file, held);
                        words.push(w);
                    }
                }
            }
        }

        // A word match with no meaning match near the top still has a z: its own best stretch against the query.
        if let (Some(vector), Some(sc)) = (q.vector.as_deref(), scale) {
            for w in &words {
                if best.contains_key(&w.file) {
                    continue;
                }
                let Some(info) = file_of(&snapshot, w.file)? else {
                    continue;
                };
                let Some(content) = info.content else {
                    continue;
                };
                let mut top: Option<(f64, f64, usize)> = None;
                for row in view.rows_of_content(content)? {
                    let row = row as usize;
                    if vectors.is_apart(row) {
                        continue;
                    }
                    let Some(half) = vectors.row(row) else {
                        continue;
                    };
                    let cosine: f32 = half
                        .iter()
                        .zip(vector.iter())
                        .map(|(h, q)| f32::from(*h) * q)
                        .sum();
                    let z = sc.z(cosine);
                    if top.is_none_or(|t| z > t.0) {
                        top = Some((z, f64::from(cosine), row));
                    }
                }
                if let Some(t) = top {
                    best.insert(w.file, t);
                }
            }
        }

        // A description is a rescue, not a rival (DECISIONS 16): a file whose pages stand out keeps its pages, in score
        // and in what the hit points at. One whose pages do not is found by its description only when the description
        // stands out by `DESCRIPTION_Z_MARGIN` more than a page must.
        let mut rescued: HashSet<i64> = HashSet::new();
        for (file, d) in &best_desc {
            if best.get(file).is_some_and(|b| b.0 >= q.z_gate) {
                continue;
            }
            if d.0 >= q.z_gate + DESCRIPTION_Z_MARGIN {
                best.insert(*file, *d);
                rescued.insert(*file);
            }
        }

        // Ranking.
        let lookup_query = query::is_lookup(&terms) || identifier.is_some();
        let hinted = query::kind_hints(&q.text);
        // Words that stand together in one stretch count for more than the same words scattered. One more FTS query, for
        // documents only (not code, not a lookup, not an identifier), and only when the words are different words to the
        // index (`store::near_expression`). The bonus is per file: any stretch of its own words, never its name or a
        // description. Cost: FTS5 works out the NEAR over every stretch that has the words, then keeps the files asked
        // for (at most 100): measured in DECISIONS, 2026-12-13.
        let mut near: HashMap<i64, i64> = HashMap::new();
        if together_wanted(
            is_code,
            lookup_query,
            identifier.is_some(),
            !words.is_empty(),
        ) && let Some(expression) = store::near_expression(&patterns, rank::NEAR_WINDOW)?
        {
            let ids: Vec<i64> = words.iter().map(|w| w.file).collect();
            near.extend(snapshot.files_matching_together(&expression, &ids)?);
        }
        let mut ids: Vec<i64> = best.keys().copied().collect();
        for w in &words {
            if !best.contains_key(&w.file) {
                ids.push(w.file);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut candidates = Vec::with_capacity(ids.len());
        for id in &ids {
            let kind = file_of(&snapshot, *id)?.map(|f| f.kind).unwrap_or_default();
            candidates.push(Candidate {
                id: *id,
                z: best.get(id).map(|b| b.0),
                coverage: coverage.get(id).copied().unwrap_or(0.0),
                hinted: hinted.iter().any(|h| h.as_str() == kind),
                together: near.contains_key(id),
                keyword_rank: words.iter().position(|w| w.file == *id),
            });
        }
        let mut ranked = rank::rank(&candidates, lookup_query, word_weight, q.z_gate, usize::MAX);
        // The symbols channel: only when asked for, only for code, only where the structure level has a file.
        let mut forced: HashMap<i64, (i64, u32)> = HashMap::new();
        if q.symbols && is_code {
            let file_ok = |info: &store::FileInfo| kind_ok(&info.kind) && folder_ok(&info.path);
            if let Some(fused) = fuse(&snapshot, view, sym, q, &ranked, &mut file_of, &file_ok)? {
                ranked = fused.ranked;
                forced = fused.forced;
            }
        }
        let word_of: HashMap<i64, (usize, &Word)> = words
            .iter()
            .enumerate()
            .map(|(i, w)| (w.file, (i + 1, w)))
            .collect();

        let mut hits: Vec<Hit> = Vec::new();
        let mut folded: HashMap<Option<i64>, usize> = HashMap::new();
        for (cand, score) in ranked {
            let Some(info) = file_of(&snapshot, cand.id)? else {
                continue;
            };
            if let Some(content) = info.content
                && let Some(at) = folded.get(&Some(content))
            {
                hits[*at].paths.push(info.path.clone());
                continue;
            }
            if hits.len() >= q.limit {
                continue;
            }
            let semantic = best.get(&cand.id).copied();
            let keyword = word_of.get(&cand.id).copied();
            // A document found by its description but also by its own words points at those words.
            let use_meaning = rank::points_at_meaning(cand.z, q.z_gate, keyword.is_some())
                && !(rescued.contains(&cand.id) && keyword.is_some());
            // The stretch the hit points at.
            let mut stretch_id: Option<i64> = None;
            if use_meaning && let Some((_, _, row)) = semantic {
                stretch_id = snapshot.stretch_of_row(row)?;
            } else if let Some((_, w)) = keyword {
                // A file that earned the bonus points at the stretch that earned it.
                stretch_id = near.get(&cand.id).copied().or(w.stretch);
            }
            // A hit the symbols found and the code search did not: the stretch that holds the symbol.
            let from_symbol = forced.get(&cand.id).copied();
            if stretch_id.is_none() {
                stretch_id = from_symbol.map(|(stretch, _)| stretch);
            }
            let mut focus = None;
            let rank_here = hits.len();
            if is_code && let (Some(id), Some(content)) = (stretch_id, info.content) {
                let name = q.text.trim().replace("()", "");
                let words_here =
                    keyword.is_some_and(|(_, w)| w.stretch == Some(id)) || identifier.is_some();
                let (moved, line) = code_place(
                    &snapshot,
                    view,
                    content,
                    id,
                    if rank_here < 10 {
                        identifier.as_deref()
                    } else {
                        None
                    },
                    &name,
                    &terms,
                    words_here,
                )?;
                stretch_id = Some(moved);
                focus = line.map(|l| l as f64);
            }
            if focus.is_none()
                && let Some((_, first_line)) = from_symbol
            {
                focus = Some(f64::from(first_line));
            }
            let stretch = match stretch_id {
                Some(id) => snapshot.stretch(id)?,
                None => None,
            };
            // A description a model wrote of a document (DECISIONS 16): the stretch with the description line. It points at
            // the document's first chunk or page, as a name does at the file, and says what it is, so that it is shown as a
            // guess by a model and never as the file's own words.
            let is_description = info.kind != "code"
                && stretch
                    .as_ref()
                    .is_some_and(|s| store::is_description_line(s.first_line));
            let first_page = match &stretch {
                Some(s) if is_description && info.kind == "pdf" => {
                    snapshot.first_line_of_content(s.content)?
                }
                _ => None,
            };
            let segment = match (&stretch, info.kind.as_str()) {
                (None, _) => "name",
                (Some(_), _) if is_description => "description",
                (Some(_), "code") if info.path.ends_with(".ipynb") => "cells",
                (Some(_), "code") => "lines",
                // A PDF's stretch is a page. Swift's `page_image` (a picture of the page was embedded) is not made: see
                // DECISIONS, the Rust engine embeds the page's words.
                (Some(_), "pdf") => "page",
                (Some(_), _) => "chunk",
            };
            let mut snippet = keyword.and_then(|(_, w)| {
                (w.stretch == stretch_id || stretch_id.is_none())
                    .then(|| w.original.as_ref().or(w.snippet.as_ref()))
                    .flatten()
                    .filter(|s| s.contains('«'))
                    .map(|s| rank::excerpt(s, 400))
            });
            if snippet.is_none()
                && let Some(s) = &stretch
            {
                snippet = Some(rank::excerpt(&s.text, 400));
            }
            let is_code_stretch = stretch.is_some() && info.kind == "code";
            let at = hits.len();
            if let Some(content) = info.content {
                folded.insert(Some(content), at);
            }
            hits.push(Hit {
                path: info.path.clone(),
                paths: vec![info.path.clone()],
                kind: info.kind.clone(),
                segment,
                segment_id: stretch_id,
                score,
                modified: info.mtime_ns as f64 / 1e9,
                size: info.size,
                z: semantic.map(|s| s.0),
                cosine: semantic.map(|s| s.1),
                keyword_rank: keyword.map(|(r, _)| r),
                // Code: the first line. A PDF: the page (stored as the stretch's first line, since pages can be skipped).
                // A document: the number of the chunk, counting from 1, as the original keeps it.
                loc: stretch.as_ref().map(|s| {
                    if is_description {
                        // Where the document opens: a PDF's first page that has words (a cover can be a picture), else 1.
                        if info.kind == "pdf" {
                            f64::from(first_page.unwrap_or(1))
                        } else {
                            1.0
                        }
                    } else if is_code_stretch || info.kind == "pdf" {
                        f64::from(s.first_line)
                    } else {
                        f64::from(s.ordinal) + 1.0
                    }
                }),
                loc_end: is_code_stretch
                    .then(|| stretch.as_ref().map_or(0.0, |s| f64::from(s.last_line))),
                focus,
                excerpt: snippet,
                info: Default::default(),
                symbol: None,
            });
        }
        // The other copies of what is shown, even those that didn't rank on their own, belong in `paths`.
        for hit in &mut hits {
            if let Some(info) = snapshot.file_by_path(&hit.path)?
                && let Some(content) = info.content
            {
                let mut all: Vec<store::FileInfo> = snapshot.files_of_content(content)?;
                all.sort_by_key(|f| f.id);
                for f in all {
                    if !hit.paths.contains(&f.path) {
                        hit.paths.push(f.path);
                    }
                }
            }
        }
        for hit in &mut hits {
            fill_info(hit, &snapshot, &self.view, &mut self.shapes, &self.home)?;
        }
        let scores: Vec<f64> = hits.iter().map(|h| h.score).collect();
        let strong = query::strong_count(&scores, query::STRONG_RATIO);
        let live = vectors.live_rows();
        drop(snapshot);
        Ok(Found {
            hits,
            strong,
            vectors: live,
        })
    }
}

/// The cosine of a query's vector with a stored vector (float16, little-endian). Both have length 1, so it is their dot
/// product.
fn cosine_f16(query: &[f32; 768], stored: &[u8]) -> f64 {
    stored
        .as_chunks::<2>()
        .0
        .iter()
        .zip(query.iter())
        .map(|(b, q)| f64::from(half::f16::from_le_bytes(*b).to_f32()) * f64::from(*q))
        .sum()
}

/// What fusing the symbols' list with the code search's list made.
struct Fused {
    ranked: Vec<(Candidate, f64)>,
    /// For a file only the symbols found: the stretch to point at, and the first line of the symbol.
    forced: HashMap<i64, (i64, u32)>,
}

/// The place of a file's content in a list: the content, or the file itself when it has none.
fn group_of(info: &store::FileInfo) -> i64 {
    info.content.unwrap_or(-info.id - 1)
}

/// Fuses the code search's ranking with a keyword search of the symbols by reciprocal rank fusion: a content's score is
/// `1 / (60 + place in the code search)` plus `SYMBOL_WEIGHT / (60 + place of its best symbol)`, each part only when it
/// is in that list; every content is placed once, copies together. A symbol that is in no code result brings in its
/// file (the first copy), pointing at the first stretch that overlaps the symbol's lines. Scores in the result are the
/// fused ones. `None` when there is nothing to fuse with (no file, no words, or a failure of the symbols file, which
/// then rests): the ranking stays as it was.
#[allow(clippy::too_many_arguments)]
fn fuse(
    snapshot: &store::Snapshot<'_>,
    view: &IndexView,
    sym: &mut SymbolsSide,
    q: &Query,
    ranked: &[(Candidate, f64)],
    file_of: &mut impl FnMut(&store::Snapshot<'_>, i64) -> Result<Option<store::FileInfo>>,
    file_ok: &dyn Fn(&store::FileInfo) -> bool,
) -> Result<Option<Fused>> {
    let Some(reader) = sym.reader.as_ref() else {
        return Ok(None);
    };
    let words: Vec<&str> = q.text.split_whitespace().collect();
    if words.is_empty() {
        return Ok(None);
    }
    let found = match reader.search(&words, SYMBOL_LIMIT) {
        Ok(found) => found,
        Err(e) => {
            sym.fail(&e);
            return Ok(None);
        }
    };
    // Places in the code search's list, by content.
    let mut code_place: HashMap<i64, usize> = HashMap::new();
    let mut groups: Vec<Option<i64>> = Vec::with_capacity(ranked.len());
    for (cand, _) in ranked {
        let group = file_of(snapshot, cand.id)?.map(|info| group_of(&info));
        if let Some(group) = group {
            let next = code_place.len() + 1;
            code_place.entry(group).or_insert(next);
        }
        groups.push(group);
    }
    // Places in the symbols' list, by content: the best symbol of each, and the files that read those bytes as the
    // symbol's language.
    struct Target {
        place: usize,
        first: u32,
        last: u32,
    }
    let mut targets: HashMap<i64, Target> = HashMap::new();
    let mut order: Vec<i64> = Vec::new();
    let mut files_of: HashMap<i64, Vec<i64>> = HashMap::new();
    for (i, hit) in found.hits.iter().enumerate() {
        for content in view.contents_with_hash(&hit.key.hash)? {
            // Only the first copies by id are looked at, in the query: thousands of vendored copies of one file are not
            // all loaded to keep a hundred.
            let mut files: Vec<store::FileInfo> = Vec::new();
            for id in view.file_ids_of_content(content, MOST_COPIES)? {
                if let Some(f) = snapshot.file(id)?
                    && structure::language_of(&f.path).map(structure::language_tag)
                        == Some(hit.key.variant.as_str())
                    && file_ok(&f)
                {
                    files.push(f);
                }
            }
            if files.is_empty() {
                continue;
            }
            files.sort_by_key(|f| f.id);
            files.truncate(MOST_COPIES);
            if let std::collections::hash_map::Entry::Vacant(slot) = targets.entry(content) {
                slot.insert(Target {
                    place: i + 1,
                    first: hit.first_line,
                    last: hit.last_line,
                });
                order.push(content);
                files_of.insert(content, files.iter().map(|f| f.id).collect());
            }
        }
    }
    let fused = |group: i64| -> f64 {
        code_place
            .get(&group)
            .map_or(0.0, |place| 1.0 / (RRF_K + *place as f64))
            + targets
                .get(&group)
                .map_or(0.0, |t| SYMBOL_WEIGHT / (RRF_K + t.place as f64))
    };
    let mut out: Vec<(Candidate, f64)> = Vec::with_capacity(ranked.len() + order.len());
    for ((cand, _), group) in ranked.iter().zip(&groups) {
        out.push((*cand, group.map_or(0.0, fused)));
    }
    let mut forced = HashMap::new();
    for content in order {
        if code_place.contains_key(&content) {
            continue;
        }
        let (Some(target), Some(file)) = (
            targets.get(&content),
            files_of.get(&content).and_then(|f| f.first().copied()),
        ) else {
            continue;
        };
        let spans = view.stretch_spans(content)?;
        let stretch = spans
            .iter()
            .find(|(_, first, last)| *first <= target.last && *last >= target.first)
            .or(spans.first());
        if let Some((id, _, _)) = stretch {
            forced.insert(file, (*id, target.first));
        }
        out.push((
            Candidate {
                id: file,
                z: None,
                coverage: 0.0,
                hinted: false,
                together: false,
                keyword_rank: None,
            },
            fused(content),
        ));
    }
    // Stable: equal scores keep the code search's order, then the symbols'.
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(Some(Fused {
        ranked: out,
        forced,
    }))
}

/// Copies of one content considered for the channel: more are the same file again.
const MOST_COPIES: usize = 100;

/// What the shell reads of a file besides its path: `chunks` for a document, `lines` and `repo` for code, as the
/// original keeps them. Worked out for the hits shown only, from their stretches and their place on disk.
fn fill_info(
    hit: &mut Hit,
    snapshot: &store::Snapshot<'_>,
    view: &IndexView,
    shapes: &mut std::collections::HashMap<i64, (usize, u32)>,
    home: &str,
) -> Result<()> {
    let Some(content) = snapshot
        .file_by_path(&hit.path)?
        .and_then(|file| file.content)
    else {
        return Ok(());
    };
    let (stretches, last_line) = match shapes.get(&content) {
        Some(shape) => *shape,
        None => {
            let shape = view.shape_of_content(content)?;
            if shapes.len() >= SHAPES {
                shapes.clear();
            }
            shapes.insert(content, shape);
            shape
        }
    };
    if stretches == 0 {
        return Ok(());
    }
    if hit.kind == "code" {
        hit.info.insert("lines".into(), last_line.to_string());
        if let (Some(repo), _) = engine::cut::place_of(&hit.path, home) {
            hit.info.insert("repo".into(), repo);
        }
    } else if hit.kind == "pdf" {
        hit.info.insert("pages".into(), stretches.to_string());
    } else {
        hit.info.insert("chunks".into(), stretches.to_string());
    }
    Ok(())
}

/// Code: the stretch to point at and the line in it to open at (`Searcher.codePlace`).
#[allow(clippy::too_many_arguments)]
fn code_place(
    snapshot: &store::Snapshot<'_>,
    view: &IndexView,
    content: i64,
    stretch: i64,
    identifier: Option<&[String]>,
    name: &str,
    terms: &[String],
    words_here: bool,
) -> Result<(i64, Option<usize>)> {
    if let Some(identifier) = identifier {
        let mut best: Option<(i64, usize, u8)> = None;
        for (id, first, text) in view.stretches_matching(content, &lookup::phrase(identifier))? {
            if best.is_some_and(|b| b.2 >= 2) {
                break;
            }
            if let Some((line, strength)) = lookup::definition(name, &text, first as usize)
                && strength > best.map_or(0, |b| b.2)
            {
                best = Some((id, line, strength));
            }
        }
        if let Some((id, line, _)) = best {
            return Ok((id, Some(line)));
        }
    }
    if !(words_here || identifier.is_some()) {
        return Ok((stretch, None));
    }
    let Some(s) = snapshot.stretch(stretch)? else {
        return Ok((stretch, None));
    };
    let words: Vec<String> = if identifier.is_none() {
        terms.to_vec()
    } else {
        vec![engine::swift::lowercased(name)]
    };
    Ok((
        stretch,
        lookup::first_line(&words, &s.text, s.first_line as usize),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // test code: a failure is the report
mod together_tests {
    use super::*;

    #[test]
    fn code_lookups_and_identifiers_make_no_near_query() {
        assert!(together_wanted(false, false, false, true));
        assert!(!together_wanted(true, false, false, true));
        assert!(!together_wanted(false, true, false, true));
        assert!(!together_wanted(false, false, true, true));
        assert!(!together_wanted(false, false, false, false));
    }

    #[test]
    fn what_people_type_never_makes_an_error() {
        for q in [
            "kiln glaze schedule",
            "a \"quoted\" phrase",
            "star* wars*",
            "NEAR(a b) AND c",
            "ইলিশ মাছ রান্না",
            "وصفة الكبسة",
            "東京 旅行",
            "studio studios",
            "pottery pot",
            "x",
        ] {
            let terms = query::terms(q);
            for prefix_last in [false, true] {
                let patterns = query::patterns(&terms, prefix_last);
                store::near_expression(&patterns, rank::NEAR_WINDOW).unwrap();
            }
        }
    }

    #[test]
    fn a_word_typed_as_the_start_of_another_makes_no_near_query() {
        let patterns = query::patterns(&query::terms("pottery pot"), true);
        assert_eq!(
            store::near_expression(&patterns, rank::NEAR_WINDOW).unwrap(),
            None
        );
    }
}
