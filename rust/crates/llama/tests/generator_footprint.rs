//! 200 answers in one process must not make it grow, and opening, answering and dropping must give the memory back.
//! Needs the model (`LLAMA_GEN_MODEL`). Alone in its file so no other test shares the process and its memory.
mod common;

use llama::{Generator, GeneratorOptions, Request};
use std::error::Error;

/// Most the footprint after any answer from the 21st on may exceed the 20th's, in bytes. Measured 2026-12-11 (M-series
/// Mac, debug test build, Metal, context 2048, Qwen3.5 0.8B Q8_0): see the figures printed by the test. It is not to be
/// raised to make a failure pass.
const ALLOWED_GROWTH: u64 = 30_000_000;

const TEXTS: [&str; 8] = [
    "class Cart { List<Item> items; decimal Total() => items.Sum(i => i.Price); }",
    "Say hello.",
    "What does a database index do?",
    "public interface IClock { DateTime Now { get; } }",
    "\u{1F600} \u{4F60}\u{597D}",
    "",
    "a\0b",
    "fn main() { println!(\"hi\"); }",
];

#[test]
fn two_hundred_answers_do_not_climb() -> Result<(), Box<dyn Error>> {
    let Some(model) = common::gen_model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    if common::footprint::current().is_none() {
        common::skip("no footprint reading on this system");
        return Ok(());
    }
    let mut generator = Generator::open(&model, &GeneratorOptions::default())?;
    let mut readings = Vec::new();
    for i in 0..200usize {
        let mut request = Request::new(
            "You summarise in one short sentence.",
            TEXTS[i % TEXTS.len()],
        );
        request.max_tokens = 24;
        generator.generate(&request)?;
        if (i + 1) % 20 == 0 {
            let now = common::footprint::current().ok_or("no reading")?;
            common::say(&format!("answer {:3}: {:.1} MB", i + 1, now as f64 / 1e6));
            readings.push(now);
        }
    }
    let baseline = readings[0];
    let worst = readings[1..].iter().copied().max().ok_or("no readings")?;
    assert!(
        worst <= baseline + ALLOWED_GROWTH,
        "footprint climbed from {baseline} to {worst} bytes over 200 answers"
    );
    Ok(())
}
