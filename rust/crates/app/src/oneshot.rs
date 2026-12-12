//! The commands that run once and print: `index`, `search`, `count`, `estimate`.

use crate::args::Args;
use crate::emit::Sink;
use crate::encoder::{Encoder, EncoderSource, LlamaSource};
use crate::error::{Error, Result};
use crate::host::RealHost;
use crate::identity::Side;
use crate::indexer::{RunEnd, Shared};
use crate::search::{Query, Searcher};
use crate::search_service::{SearchService, split_code};
use crate::service::{Options, Service};
use crate::settings;
use engine::query::prompts;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// A sink that drops everything: the one-shot commands print their own lines.
pub struct Quiet;

impl Sink for Quiet {
    fn emit(&self, _: &Value) {}
}

fn source(args: &Args) -> Result<LlamaSource> {
    let device = args.value("--device") == Some("cpu")
        || std::env::var("DIGUP_DEVICE").is_ok_and(|d| d == "cpu");
    Ok(LlamaSource::new(args.models()?, device))
}

/// The source for one query (see [`LlamaSource::for_queries`]).
fn query_source(args: &Args) -> Result<LlamaSource> {
    let device = args.value("--device") == Some("cpu")
        || std::env::var("DIGUP_DEVICE").is_ok_and(|d| d == "cpu");
    Ok(LlamaSource::for_queries(args.models()?, device))
}

/// `index`: one sync and all the indexing it asks for, in the words of `digup index`.
pub fn index(args: &Args) -> Result<i32> {
    let options = Options::from_args(args)?;
    let started = Instant::now();
    let sink: Arc<dyn Sink> = Arc::new(Quiet);
    let (_tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut service = Service::open_leaving_structure(
        options,
        source(args)?,
        RealHost::new(),
        sink,
        rx,
        Arc::new(Shared::default()),
    )?;
    service
        .indexer()
        .shared
        .backfill
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (summary, end) = service.once()?;
    println!("index: {}", args.index()?.display());
    println!(
        "sync: {} new · {} changed · {} moved · {} removed · {} unchanged",
        summary.added, summary.changed, summary.moved, summary.removed, summary.unchanged
    );
    let stats = &service.indexer().stats;
    if stats.states.is_empty() {
        println!("nothing pending");
    } else {
        let mut states: Vec<_> = stats.states.iter().collect();
        states.sort();
        let line: Vec<String> = states.iter().map(|(k, v)| format!("{v} {k}")).collect();
        println!(
            "done in {:.1} s: {}",
            started.elapsed().as_secs_f64(),
            line.join(" · ")
        );
    }
    println!(
        "{} stretches in {} batches ({} tokens), {} files were copies of known content, the model was {}",
        stats.encoded,
        stats.batches,
        stats.tokens,
        stats.duplicates,
        if stats.model_loaded {
            "loaded"
        } else {
            "not loaded"
        }
    );
    let wall = started.elapsed().as_secs_f64();
    println!(
        "model busy {:.1} s of {:.1} s ({:.0}%), {} commits",
        stats.busy.as_secs_f64(),
        wall,
        100.0 * stats.busy.as_secs_f64() / wall.max(0.001),
        stats.commits
    );
    let rests = service.rests();
    if rests.count > 0 {
        println!(
            "rests: {} asked {:.1} s, slept {:.1} s ({:.0} ms over per rest on average, {:.0} ms at worst)",
            rests.count,
            rests.asked.as_secs_f64(),
            rests.slept.as_secs_f64(),
            rests.slept.saturating_sub(rests.asked).as_secs_f64() * 1000.0 / rests.count as f64,
            rests.worst_overshoot.as_secs_f64() * 1000.0
        );
    }
    // What is still waiting, on both sides: said, and the exit code is not 0.
    let mut left = 0u64;
    for side in service.indexer().sides() {
        service.indexer().activate(side);
        left += service.indexer().writer.pending_count(None)?;
    }
    if left > 0 {
        println!(
            "{left} files are left to index{}",
            if matches!(end, RunEnd::Done | RunEnd::BackfillOff | RunEnd::SyncWanted) {
                " (they couldn't be read this time; the next run tries again)"
            } else {
                " (the run was stopped before the end; run it again to go on)"
            }
        );
    }
    Ok(exit_of(end, left))
}

/// The exit code of `index`: 0 only when everything was read.
fn exit_of(end: RunEnd, left: u64) -> i32 {
    match end {
        RunEnd::Done | RunEnd::BackfillOff | RunEnd::SyncWanted => i32::from(left > 0),
        RunEnd::Restart => crate::exit::RESTART,
        RunEnd::WaitedLong => crate::exit::WAITED,
        RunEnd::Stopped => 1,
        RunEnd::GovernorStop(why) => {
            eprintln!("stopped: {why}");
            crate::exit::STOPPED
        }
    }
}

/// `search`: one query, as `digup search`.
pub fn search(args: &Args) -> Result<i32> {
    let joined = args.positional.join(" ");
    if joined.is_empty() {
        return Err(Error::Usage("search for what?".into()));
    }
    let (code, text) = split_code(&joined);
    if text.is_empty() {
        return Err(Error::Usage("search the code for what?".into()));
    }
    let dir = args.index()?;
    // The options are read before anything is opened, so a bad one is a usage error whatever the index is like.
    let limit = args.number::<usize>("-n")?.unwrap_or(10);
    let z_gate = args.finite("--zgate")?;
    let word_weight = args.finite("--word-weight")?;
    let side = Side::of(code);
    if !side.dir(&dir).join("engine.sqlite").is_file() {
        // The same as the search service's `index: "none"`: nothing found because nothing is indexed.
        eprintln!(
            "not indexed yet: there is no index for {} here",
            if code { "code" } else { "documents" }
        );
        println!(
            "{}",
            if args.flag("--json") {
                "[]"
            } else {
                "no good matches"
            }
        );
        return Ok(0);
    }
    let mut searcher = Searcher::open(&side.dir(&dir))?;
    let started = Instant::now();
    let mut query = Query::new(&text, code);
    query.limit = limit;
    if let Some(z) = z_gate {
        query.z_gate = z;
    }
    query.word_weight = word_weight;
    if let Some(kind) = args.value("--kind") {
        query.kinds = Some(kind.split(',').map(str::to_owned).collect());
    }
    let vectors = searcher.vector_count()?;
    if vectors > 0 && args.value("--no-meaning").is_none() && !args.flag("--no-meaning") {
        let mut src = query_source(args)?;
        let mut encoder = src.open()?;
        let prompt = if code {
            prompts::code_query(&text)
        } else {
            prompts::query(&text)
        };
        let embedded = encoder
            .embed(&[prompt.as_str()])
            .map_err(|e| Error::Encoder(e.message))?;
        let first = embedded
            .vectors
            .into_iter()
            .next()
            .ok_or_else(|| Error::Encoder("no vector".into()))?;
        let mut v = Box::new([0f32; 768]);
        if first.len() != 768 {
            return Err(Error::Encoder(format!(
                "a vector of {} numbers",
                first.len()
            )));
        }
        v.copy_from_slice(&first);
        query.vector = Some(v);
    }
    if query.vector.is_none() {
        eprintln!(
            "searched by words only: {}",
            if vectors == 0 {
                "the index has no meaning vectors yet"
            } else {
                "meaning was turned off"
            }
        );
    }
    let encoded = Instant::now();
    let found = searcher.search(&query)?;
    let searched = Instant::now();
    if args.flag("--json") {
        let rows: Vec<Value> = found
            .hits
            .iter()
            .map(SearchService::<LlamaSource>::hit_json)
            .collect();
        let text =
            serde_json::to_string_pretty(&rows).map_err(|e| Error::Settings(e.to_string()))?;
        println!("{text}");
        return Ok(0);
    }
    if found.hits.is_empty() {
        println!("no good matches");
    }
    for (rank, hit) in found.hits.iter().enumerate() {
        let name = hit.path.rsplit('/').next().unwrap_or(&hit.path);
        let dir = hit.path.rsplit_once('/').map_or("", |(d, _)| d);
        let why = [
            hit.z.map(|z| format!("z {z:.1}")),
            hit.keyword_rank.map(|r| format!("words #{r}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        println!("{:>2}. {:<10} {name}   ({why})", rank + 1, hit.kind);
        println!("      {dir}");
        if let Some(excerpt) = &hit.excerpt {
            let cut: String = excerpt.chars().take(160).collect();
            println!("      “{cut}”");
        }
        if hit.paths.len() > 1 {
            println!("      and {} more copies", hit.paths.len() - 1);
        }
    }
    println!(
        "({vectors} vectors · query encoder {:.2} s incl. start-up · search {:.0} ms)",
        encoded.duration_since(started).as_secs_f64(),
        searched.duration_since(encoded).as_secs_f64() * 1000.0
    );
    Ok(0)
}

fn count_json(report: &crawl::CountReport) -> Value {
    let roots: Vec<Value> = report
        .roots
        .iter()
        .map(|r| {
            let removed: serde_json::Map<String, Value> = r
                .removed
                .iter()
                .map(|(reason, removed)| ((*reason).to_owned(), json!({"files": removed.files, "by_type": removed.by_type})))
                .collect();
            json!({
                "root": r.root.display().to_string(), "kept": r.kept, "kept_by_type": r.kept_by_type,
                "removed": removed,
            })
        })
        .collect();
    let unavailable: Vec<Value> = report
        .unavailable
        .iter()
        .map(|u| json!({"path": u.path.display().to_string(), "why": format!("{:?}", u.why)}))
        .collect();
    json!({"roots": roots, "at_least": report.at_least, "unavailable": unavailable})
}

fn count_of(args: &Args) -> Result<crawl::CountReport> {
    let config = settings::crawl_config(args)?;
    let plan = crawl::Plan::new(&config);
    let mut limits = crawl::CountLimits::default();
    if let Some(time) = args.seconds("--time-limit")? {
        limits.max_time = time;
    }
    Ok(plan.count(limits, &AtomicBool::new(false)))
}

/// `count`: what a crawl would keep and what each filter takes out, as JSON.
pub fn count(args: &Args) -> Result<i32> {
    // The index isn't touched; `--index` is still needed, so no command here can find somebody else's.
    args.index()?;
    let text = serde_json::to_string_pretty(&count_json(&count_of(args)?))
        .map_err(|e| Error::Settings(e.to_string()))?;
    println!("{text}");
    Ok(0)
}

/// What indexing one file takes on this computer: 121 s for 393 files, the baseline of `docs/BASELINE.md` (a rough
/// guide, about a third of a second a file).
pub const SECONDS_PER_FILE: f64 = 0.31;

/// `estimate`: files to index and a rough time, as JSON.
pub fn estimate(args: &Args) -> Result<i32> {
    args.index()?;
    let report = count_of(args)?;
    let files: u64 = report.roots.iter().map(|r| r.kept).sum();
    let value = json!({
        "files": files, "at_least": report.at_least,
        "seconds": (files as f64 * SECONDS_PER_FILE).round(),
        "basis": "0.31 s a file, from 393 files in 121 s (docs/BASELINE.md); a guide, not a promise",
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&value).map_err(|e| Error::Settings(e.to_string()))?
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_ends_with_1_when_it_was_stopped_or_files_are_left() {
        assert_eq!(exit_of(RunEnd::Done, 0), 0);
        assert_eq!(exit_of(RunEnd::Done, 3), 1);
        assert_eq!(exit_of(RunEnd::Stopped, 0), 1);
        assert_eq!(exit_of(RunEnd::Restart, 5), crate::exit::RESTART);
    }
}
