//! Opening, answering and dropping the generator must not make the process grow. Needs the model (`LLAMA_GEN_MODEL`).
//! Alone in its file so no other test shares the process and its memory.
mod common;

use llama::{Generator, GeneratorOptions, Request};
use std::error::Error;

/// Most the footprint after any cycle from the third on may exceed the third's, in bytes. Measured 2026-12-11 (M-series
/// Mac, debug test build, Metal, context 2048, Qwen3.5 0.8B Q8_0): after drop 125, 84, 137, 146 and 146 MB for cycles 1
/// to 5, so it settles at about 146 MB and does not climb (macOS gives Metal's memory back late, which is why the first
/// cycles are uneven). 30 MB is three times the spread of cycles 3 to 5. It is not to be raised to make a failure pass.
const ALLOWED_GROWTH: u64 = 30_000_000;

#[test]
fn six_open_answer_drop_cycles_do_not_climb() -> Result<(), Box<dyn Error>> {
    let Some(model) = common::gen_model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    if common::footprint::current().is_none() {
        common::skip("no footprint reading on this system");
        return Ok(());
    }
    let mut after_drop = Vec::new();
    for cycle in 1..=6 {
        let mut generator = Generator::open(&model, &GeneratorOptions::default())?;
        let mut request = Request::new("You answer briefly.", "Name a colour.");
        request.max_tokens = 8;
        generator.generate(&request)?;
        let held = common::footprint::current().ok_or("no reading")?;
        drop(generator);
        let gone = common::footprint::current().ok_or("no reading")?;
        common::say(&format!(
            "cycle {cycle}: held {:.1} MB, after drop {:.1} MB",
            held as f64 / 1e6,
            gone as f64 / 1e6
        ));
        after_drop.push(gone);
    }
    let baseline = after_drop[2];
    let worst = after_drop[2..].iter().copied().max().ok_or("no cycles")?;
    assert!(
        worst <= baseline + ALLOWED_GROWTH,
        "footprint after drop climbed from {baseline} to {worst} bytes over cycles 3 to 6"
    );
    Ok(())
}
