//! Helpers the integration tests share. Not every test file uses every helper.
#![allow(dead_code)]

use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[path = "footprint.rs"]
pub mod footprint;

/// The text model, or `None` (with the reason printed to stderr, past the test harness's capture) when `DIGUP_MODELS` is
/// not set. A test that gets `None` returns and passes: it did not run, and says so.
pub fn model_path() -> Option<PathBuf> {
    match std::env::var_os("DIGUP_MODELS") {
        Some(dir) => {
            let path = PathBuf::from(dir).join("embeddinggemma-2-Q8_0.gguf");
            if path.is_file() {
                Some(path)
            } else {
                // Set but wrong is not a skip: it would let a typo pass every test.
                panic!("DIGUP_MODELS is set but {} is not a file", path.display());
            }
        }
        None => {
            skip("needs the model: set DIGUP_MODELS to the folder with embeddinggemma-2-Q8_0.gguf");
            None
        }
    }
}

/// A chat model for the generator's tests, or `None` (with the reason printed) when `LLAMA_GEN_MODEL` is not set. The
/// variable holds the path of a Qwen3.5 text GGUF (the 0.8B is enough). Set but wrong is a panic, as for the encoder.
pub fn gen_model_path() -> Option<PathBuf> {
    match std::env::var_os("LLAMA_GEN_MODEL") {
        Some(path) => {
            let path = PathBuf::from(path);
            if path.is_file() {
                Some(path)
            } else {
                panic!(
                    "LLAMA_GEN_MODEL is set but {} is not a file",
                    path.display()
                );
            }
        }
        None => {
            skip("needs a chat model: set LLAMA_GEN_MODEL to a Qwen3.5 text GGUF");
            None
        }
    }
}

/// Says a test did not run and why. With `LLAMA_TESTS_REQUIRE_MODEL` set (the orchestrator sets it) a skip is a failure.
pub fn skip(reason: &str) {
    assert!(
        std::env::var_os("LLAMA_TESTS_REQUIRE_MODEL").is_none(),
        "LLAMA_TESTS_REQUIRE_MODEL is set, so this test may not be skipped: {reason}"
    );
    let _ = writeln!(std::io::stderr(), "SKIPPED ({reason})");
}

/// One model at a time per test process: each opens about 250 MB and the GPU is shared.
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A text and the vector the Swift engine made for it.
pub struct Case {
    pub name: String,
    pub text: String,
    pub vector: Vec<f32>,
}

/// `tests/fixtures/swift_full_2048.json`.
pub fn fixture() -> Result<Vec<Case>, Box<dyn Error>> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/swift_full_2048.json");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let cases = json["cases"].as_array().ok_or("no cases")?;
    cases
        .iter()
        .map(|c| {
            let vector = c["vector"]
                .as_array()
                .ok_or("no vector")?
                .iter()
                .map(|x| x.as_f64().map(|x| x as f32).ok_or("not a number"))
                .collect::<Result<Vec<f32>, _>>()?;
            Ok(Case {
                name: c["name"].as_str().ok_or("no name")?.to_string(),
                text: c["text"].as_str().ok_or("no text")?.to_string(),
                vector,
            })
        })
        .collect()
}

pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum();
    let na: f64 = a
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    let nb: f64 = b
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    dot / (na * nb)
}

/// Prints to stderr past the harness's capture, so numbers show without `--nocapture`.
pub fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}
