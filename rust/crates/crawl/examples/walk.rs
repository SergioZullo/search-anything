//! Walks folders with the default filters and prints counts. Never prints a path or a name: only numbers, reasons
//! and extensions.
//!
//!     cargo run --release -p crawl --example walk -- [--main] [--count] [--per-pattern] [--relevance] [--app-list N] FOLDER...

use crawl::{CodeFolder, Config, CountLimits, Plan};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    let mut main_folders = false;
    let mut count = false;
    let mut per_pattern = false;
    let mut relevance = false;
    let mut app_lines = 0usize;
    let mut folders = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // N made-up lines for the app-wide list (half folders, half files, none that match anything real).
            "--app-list" => app_lines = args.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            "--main" => main_folders = true,
            "--count" => count = true,
            "--per-pattern" => per_pattern = true,
            "--relevance" => relevance = true,
            _ => folders.push(std::path::PathBuf::from(arg)),
        }
    }
    let mut config = Config::default();
    for folder in folders {
        if main_folders {
            config.main.push(folder);
        } else {
            config.code.push(CodeFolder::new(folder));
        }
    }
    config.excluded_patterns = (0..app_lines)
        .map(|i| {
            if i % 2 == 0 {
                format!("**/zz-made-up-{i}/")
            } else {
                format!("*.zz-made-up-{i}.cs")
            }
        })
        .collect();
    let plan = Plan::new(&config);
    if per_pattern {
        return per_pattern_counts(&config);
    }
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    if count {
        let report = plan.count(CountLimits::default(), &cancel);
        println!("seconds: {:.2}", started.elapsed().as_secs_f64());
        println!("at least: {}", report.at_least);
        println!("unavailable places: {}", report.unavailable.len());
        for root in &report.roots {
            println!("kept: {}", root.kept);
            for (reason, removed) in &root.removed {
                println!("removed by {reason}: {}", removed.files);
            }
        }
        return;
    }
    let crawl = plan.crawl(&cancel);
    if relevance {
        return relevance_timing(&plan, &crawl);
    }
    let seconds = started.elapsed().as_secs_f64();
    println!("seconds: {seconds:.2}");
    println!("completion: {:?}", crawl.completion);
    println!("entries looked at: {}", crawl.entries_checked);
    println!("files kept: {}", crawl.files().len());
    println!(
        "bytes held for them: {} ({} a file)",
        crawl.files().bytes_held(),
        crawl.files().bytes_held() / crawl.files().len().max(1)
    );
    println!("unavailable places: {}", crawl.unavailable.len());
    println!("problems in the config: {}", crawl.problems.len());
    println!(
        "gitignore files over the limit: {}",
        crawl.ignore_files_too_big
    );
    println!("read by the stricter rules, which the looser ones left out:");
    for (what, count) in &crawl.brought_back {
        println!("  {what}: {count}");
    }
    println!("files left out, by reason:");
    for (reason, count) in &crawl.skipped {
        println!("  {reason}: {count}");
    }
    println!("folders not entered, by reason:");
    for (reason, count) in &crawl.skipped_folders {
        println!("  {reason}: {count}");
    }
    let mut by_extension: BTreeMap<String, u64> = BTreeMap::new();
    for file in crawl.files().iter() {
        let extension = file.path.extension().map_or_else(
            || "(none)".to_owned(),
            |ext| ext.to_string_lossy().to_lowercase(),
        );
        *by_extension.entry(extension).or_default() += 1;
    }
    let mut ordered: Vec<_> = by_extension.into_iter().collect();
    ordered.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    println!("kept, by extension:");
    for (extension, count) in ordered.iter().take(15) {
        println!("  {extension}: {count}");
    }
}

/// Files hidden by the generated code and bundled libraries presets, each and together, and what is kept. Numbers only.
fn per_pattern_counts(config: &Config) {
    let cancel = AtomicBool::new(false);
    let with = |generated: bool, bundled: bool, pattern: Option<&str>| {
        let mut config = config.clone();
        for folder in &mut config.code {
            folder.presets.generated_code = generated;
            folder.presets.bundled_libraries = bundled;
            folder.excluded_patterns = pattern.map(|p| vec![p.to_owned()]).unwrap_or_default();
        }
        Plan::new(&config).crawl(&cancel).files().len()
    };
    let baseline = with(false, false, None);
    let generated = baseline - with(true, false, None);
    let bundled = baseline - with(false, true, None);
    let kept = with(true, true, None);
    let both = baseline - kept;
    println!("kept with both presets off: {baseline}");
    println!(
        "generated code hides {generated}; bundled web libraries hide {bundled}; together {both} (overlap {})",
        generated + bundled - both
    );
    println!(
        "kept with both on: {kept}; hidden + kept = {} (must equal {baseline})",
        both + kept
    );
    for preset in [
        crawl::Preset::GeneratedCode,
        crawl::Preset::BundledLibraries,
    ] {
        println!("{preset:?}, by pattern (alone, on top of both presets off):");
        for pattern in crawl::preset_info(preset).patterns {
            // Other programs write in this tree while it is measured: compare with a fresh baseline each time.
            let hidden = with(false, false, None).saturating_sub(with(false, false, Some(pattern)));
            if hidden > 0 {
                println!("  {pattern}: {hidden}");
            }
        }
    }
}

/// 10,000 event paths: the kept files, the same names with other endings, and names that are not there.
fn relevance_timing(plan: &Plan, crawl: &crawl::Crawl) {
    let mut paths = Vec::new();
    let files: Vec<_> = crawl
        .files()
        .iter()
        .map(|file| file.path.to_path_buf())
        .collect();
    let mut index = 0;
    while paths.len() < 10_000 && !files.is_empty() {
        let file = &files[index % files.len()];
        paths.push(match index % 3 {
            0 => file.clone(),
            1 => file.with_extension("tmp.png"),
            _ => file.with_file_name(format!("gone-{index}.cs")),
        });
        index += 1;
    }
    let relevance = plan.relevance();
    let started = Instant::now();
    let relevant = paths.iter().filter(|path| relevance.relevant(path)).count();
    let cold = started.elapsed();
    let started = Instant::now();
    let again = paths.iter().filter(|path| relevance.relevant(path)).count();
    println!(
        "{} paths: cold {:.1} ms, warm {:.1} ms; relevant {relevant}/{again}; folders held {}",
        paths.len(),
        cold.as_secs_f64() * 1000.0,
        started.elapsed().as_secs_f64() * 1000.0,
        relevance.cached_folders()
    );
}
