//! Query latency for the Apple-silicon report (docs/BASELINE.md, "Apple silicon, 2026-12-12"): what one search costs
//! and where it goes, on an index the report's workload made. Reads the index; changes nothing; the app never runs it.
//!
//! ```text
//! mseries_search --index <folder> --models <folder> [--rounds 5] [--device metal|processor]
//! ```
//!
//! Prints one JSON line. "Cold" is the first search of a fresh process (the index opened, the model loaded, nothing
//! cached by this process; the system's file cache is whatever it is, since dropping it needs sudo). "Warm" is the
//! same questions again in the same process. A search is split into: the question's vector (the encoder), the exact scan
//! of the vector file, the words (the same search without a vector), and the rest (the merge), which is the whole
//! search less the other two.
#![allow(clippy::too_many_lines)]

use app::args::Args;
use app::encoder::{Encoder, EncoderSource, LlamaSource};
use app::search::{Query, Searcher};
use engine::query::prompts;
use std::error::Error;
use std::path::Path;
use std::time::Instant;

#[path = "../../llama/tests/common/footprint.rs"]
mod footprint;

const CODE_QUERIES: &[&str] = &[
    "validate pending invoice",
    "how are stale shipments archived",
    "retry failed message dispatch",
    "compute weekly route distance",
    "expire unused session token",
    "merge partial stock counts",
    "revoke role permission",
    "estimate overdue balance",
    "collect sensor readings above a threshold",
    "rebuild the catalog price list",
    "resolve a booking clash",
    "split a payment across invoices",
    "load the default template for a channel",
    "normalize currency before refund",
    "rank suppliers by reorder time",
    "schedule a reminder after the deadline",
    "reserve a slot in the warehouse",
    "refresh shared profile",
    "apply a discount to a bundle",
    "release a held pallet",
    "match a student to a cohort",
    "archive an old transcript",
    "check the oven season for a recipe",
    "limit retries for a subscriber",
];

const DOC_QUERIES: &[&str] = &[
    "notes about refunds and receipts",
    "meeting about the weekly shift schedule",
    "what to do when a sensor alarm keeps firing",
    "reorder policy for suppliers",
    "how invites and roles work",
    "ingredients and allergens in the menu",
    "depot and driver planning",
    "exam rubric and attendance",
    "queue retries and topic templates",
    "price changes for product variants",
    "tax and currency handling",
    "timezone recurrence rules",
    "pantry serving sizes",
    "course grades summary",
    "channel dispatch checklist",
    "stock shelf layout",
];

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

fn stats(mut ms: Vec<f64>) -> serde_json::Value {
    ms.sort_by(|a, b| a.total_cmp(b));
    serde_json::json!({"n": ms.len(), "p50_ms": percentile(&ms, 0.5), "p95_ms": percentile(&ms, 0.95), "max_ms": percentile(&ms, 1.0)})
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut raw: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |name: &str| -> Option<String> {
        let i = raw.iter().position(|a| a == name)?;
        let v = raw.get(i + 1).cloned();
        raw.drain(i..=(i + 1).min(raw.len() - 1));
        v
    };
    let rounds: usize = take("--rounds").map_or(Ok(5), |v| v.parse())?;
    let processor = take("--device").is_some_and(|d| d == "processor");
    let args = Args::parse(&raw)?;
    let index = args.index()?;
    let mut source = LlamaSource::for_queries(args.models()?, processor);
    let t = Instant::now();
    let mut encoder = source.open()?;
    let load_s = t.elapsed().as_secs_f64();
    let after_load = footprint::current();
    let mut report = serde_json::Map::new();
    report.insert(
        "device".into(),
        if processor { "processor" } else { "metal" }.into(),
    );
    report.insert("model_load_s".into(), load_s.into());
    for (side, code, queries) in [("code", true, CODE_QUERIES), ("main", false, DOC_QUERIES)] {
        let dir = index.join(side);
        if !dir.join("engine.sqlite").is_file() {
            continue;
        }
        let opened = Instant::now();
        let mut searcher = Searcher::open(&dir)?;
        let open_ms = opened.elapsed().as_secs_f64() * 1e3;
        let mut reader = store::Reader::open(&dir, &app::identity::fingerprint())?;
        let (mut encode, mut total, mut words, mut scan, mut rest) =
            (vec![], vec![], vec![], vec![], vec![]);
        let mut first: Option<(f64, f64, f64)> = None;
        for round in 0..rounds {
            for text in queries {
                let prompt = if code {
                    prompts::code_query(text)
                } else {
                    prompts::query(text)
                };
                let t = Instant::now();
                let embedded = encoder
                    .embed(&[prompt.as_str()])
                    .map_err(|e| e.message.clone())?;
                let enc_ms = t.elapsed().as_secs_f64() * 1e3;
                let mut v = Box::new([0f32; 768]);
                v.copy_from_slice(&embedded.vectors[0]);

                let mut q = Query::new(text, code);
                q.vector = Some(v.clone());
                let t = Instant::now();
                let found = searcher.search(&q)?;
                let total_ms = t.elapsed().as_secs_f64() * 1e3;
                let _ = found.hits.len();

                let mut qw = Query::new(text, code);
                qw.vector = None;
                let t = Instant::now();
                let _ = searcher.search(&qw)?;
                let words_ms = t.elapsed().as_secs_f64() * 1e3;

                let snap = reader.snapshot()?;
                let t = Instant::now();
                let _ = snap.vectors().nearest(&v, 1024, 4, None)?;
                let scan_ms = t.elapsed().as_secs_f64() * 1e3;
                if round == 0 && first.is_none() {
                    first = Some((enc_ms, total_ms, words_ms));
                }
                if round > 0 || rounds == 1 {
                    encode.push(enc_ms);
                    total.push(total_ms);
                    words.push(words_ms);
                    scan.push(scan_ms);
                    rest.push((total_ms - words_ms - scan_ms).max(0.0));
                }
            }
        }
        let rows = reader_rows(&dir);
        report.insert(
            side.into(),
            serde_json::json!({
                "queries": queries.len(), "rounds": rounds, "vectors": rows,
                "open_searcher_ms": open_ms,
                "first_query_ms": first.map(|f| serde_json::json!({"encode": f.0, "search": f.1, "words_only": f.2})),
                "warm_encode": stats(encode), "warm_search_total": stats(total),
                "warm_words_only": stats(words), "warm_vector_scan_k1024": stats(scan),
                "warm_merge_and_rest": stats(rest),
            }),
        );
    }
    report.insert(
        "footprint_mb".into(),
        serde_json::json!({"after_model_load": after_load.map(|b| b as f64 / 1e6),
            "end": footprint::current().map(|b| b as f64 / 1e6)}),
    );
    println!("{}", serde_json::Value::Object(report));
    Ok(())
}

fn reader_rows(dir: &Path) -> usize {
    store::Reader::open(dir, &app::identity::fingerprint())
        .ok()
        .and_then(|mut r| r.snapshot().ok().map(|s| s.vectors().rows()))
        .unwrap_or(0)
}
