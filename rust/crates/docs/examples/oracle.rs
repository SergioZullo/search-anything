//! Compares this crate's text with what the Swift engine read from the same files: the oracle written by
//! `scripts/testbed/doc_text.swift` (a JSON array of `{path, ext, text | error}`, paths relative to the testbed).
//!
//! ```sh
//! cargo run -p docs --example oracle -- <testbed folder> <text-oracle.json> [types, comma separated]
//! ```
//!
//! Prints one line per file and the counts; exits 1 if any file of the chosen types differs.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(root), Some(oracle)) = (args.first(), args.get(1)) else {
        eprintln!("usage: oracle <testbed folder> <text-oracle.json> [types]");
        return ExitCode::from(2);
    };
    let types: Option<Vec<String>> = args
        .get(2)
        .map(|list| list.split(',').map(str::to_owned).collect());
    let records = match std::fs::read(oracle)
        .map_err(|e| e.to_string())
        .and_then(|bytes| {
            serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).map_err(|e| e.to_string())
        }) {
        Ok(records) => records,
        Err(why) => {
            eprintln!("can't read {oracle}: {why}");
            return ExitCode::from(2);
        }
    };
    let (mut same, mut differ) = (0, 0);
    for record in &records {
        let path = record["path"].as_str().unwrap_or_default();
        let ext = record["ext"].as_str().unwrap_or_default();
        if types.as_ref().is_some_and(|t| !t.iter().any(|x| x == ext)) {
            continue;
        }
        let expected = match (record["text"].as_str(), record["error"].as_str()) {
            (Some(text), _) => Ok(text.to_owned()),
            (None, Some(error)) => Err(error.to_owned()),
            _ => Err("(no text or error in the oracle)".to_owned()),
        };
        let data = match std::fs::read(std::path::Path::new(root).join(path)) {
            Ok(data) => data,
            Err(why) => {
                println!("MISSING {path}: {why}");
                differ += 1;
                continue;
            }
        };
        let actual = docs::text(ext, &data).map_err(|e| e.to_string());
        if actual == expected {
            same += 1;
            println!("same    {path}");
        } else {
            differ += 1;
            println!("DIFFERS {path}");
            println!("  swift: {expected:?}");
            println!("  rust:  {actual:?}");
        }
    }
    println!("{same} same, {differ} differ");
    if differ == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
