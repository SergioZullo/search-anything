//! Embeds a list of texts and measures it. Used for the peak-memory and speed figures.
//!
//! ```text
//! embed --model <gguf> --strings <json array of strings> [--ctx 2048] [--seqs 16] [--device metal|processor] [--threads N]
//!       [--mode batched|single] [--count] [--cycles N] [--out vectors.json]
//! ```
//!
//! `--cycles N` opens the model, embeds everything and drops it N times, printing the footprint after each. For the
//! peak, run it under `/usr/bin/time -l` and read "peak memory footprint".
use llama::{Device, Options, TextEncoder};
use std::error::Error;
use std::num::NonZeroU32;
use std::time::Instant;

#[path = "../tests/common/footprint.rs"]
mod footprint;

fn mb(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "n/a".to_string(),
        |b| format!("{:.1} MB", b as f64 / 1e6),
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let get = |key: &str| {
        args.iter()
            .position(|a| a == key)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let model = get("--model").ok_or("--model <gguf> is required")?;
    let strings_path = get("--strings").ok_or("--strings <json> is required")?;
    let texts: Vec<String> = serde_json::from_str(&std::fs::read_to_string(strings_path)?)?;
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let single = get("--mode").is_some_and(|m| m == "single");
    let cycles: usize = get("--cycles").map(|c| c.parse()).transpose()?.unwrap_or(1);
    let mut options = Options::default();
    if let Some(ctx) = get("--ctx") {
        options.context_tokens = ctx.parse()?;
    }
    if let Some(seqs) = get("--seqs") {
        options.max_sequences = seqs.parse()?;
    }
    if let Some(device) = get("--device") {
        options.device = match device.as_str() {
            "metal" => Device::Metal,
            "processor" => Device::Processor,
            other => return Err(format!("--device is metal or processor, not {other}").into()),
        };
    }
    if let Some(threads) = get("--threads") {
        options.threads =
            Some(NonZeroU32::new(threads.parse()?).ok_or("--threads must be at least 1")?);
    }

    if args.iter().any(|a| a == "--count") {
        // Token counts only, as `embed` would pack them.
        let encoder = TextEncoder::open(
            &model,
            &Options {
                warm_up: false,
                ..options.clone()
            },
        )?;
        for (i, text) in refs.iter().enumerate() {
            println!("{i}: {} tokens", encoder.token_count(text)?);
        }
        return Ok(());
    }
    let mut last = Vec::new();
    for cycle in 1..=cycles {
        let started = Instant::now();
        let mut encoder = TextEncoder::open(&model, &options)?;
        let load = started.elapsed();
        let started = Instant::now();
        let mut batches = 0;
        let mut process = std::time::Duration::ZERO;
        let mut vectors = Vec::new();
        if single {
            for text in &refs {
                for batch in encoder.embed_batches(std::slice::from_ref(text)) {
                    let batch = batch?;
                    batches += 1;
                    process += batch.process_time;
                    vectors.extend(batch.vectors);
                }
            }
        } else {
            for batch in encoder.embed_batches(&refs) {
                let batch = batch?;
                batches += 1;
                process += batch.process_time;
                vectors.extend(batch.vectors);
            }
        }
        let embed = started.elapsed();
        let held = footprint::current();
        drop(encoder);
        println!(
            "cycle {cycle}: open {:.3}s embed {:.3}s (process {:.3}s) texts {} batches {batches} footprint held {} after drop {}",
            load.as_secs_f64(),
            embed.as_secs_f64(),
            process.as_secs_f64(),
            vectors.len(),
            mb(held),
            mb(footprint::current()),
        );
        last = vectors;
    }
    if let Some(out) = get("--out") {
        let rows: Vec<&[f32]> = last.iter().map(|v| v.as_slice().as_slice()).collect();
        std::fs::write(out, serde_json::to_string(&rows)?)?;
    }
    Ok(())
}
