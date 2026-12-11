//! Opening, embedding and dropping the encoder ten times in one process must not make the process grow.
//! Needs the model. Alone in its file so no other test shares the process and its memory.
mod common;

use llama::{Options, TextEncoder};
use std::error::Error;

/// Most the footprint after any cycle from the third on may exceed the third's, in bytes.
/// Measured 2026-12-11 (M-series Mac, release, Metal, context 2048): after drop 108.5 MB at cycle 3 and 113.1 MB at
/// cycle 10 (+4.6 MB); 40 cycles of the example: 116.4 MB at cycle 3, 124.8 MB at cycle 40 (about 0.2 MB a cycle). The
/// same slow creep shows on the processor device (0.09 MB a cycle), and `leaks` finds no leaked block, so it is not a
/// handle left open. 20 MB is four times what ten cycles showed. It is not to be raised to make a failure pass.
const ALLOWED_GROWTH: u64 = 20_000_000;

#[test]
fn ten_open_embed_drop_cycles_do_not_climb() -> Result<(), Box<dyn Error>> {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    if common::footprint::current().is_none() {
        common::skip("no footprint reading on this system");
        return Ok(());
    }
    let cases = common::fixture()?;
    let texts: Vec<&str> = cases.iter().map(|c| c.text.as_str()).collect();
    let mut after_drop = Vec::new();
    for cycle in 1..=10 {
        let mut encoder = TextEncoder::open(&model, &Options::default())?;
        encoder.embed(&texts)?;
        let held = common::footprint::current().ok_or("no reading")?;
        drop(encoder);
        let gone = common::footprint::current().ok_or("no reading")?;
        common::say(&format!(
            "cycle {cycle:2}: held {:.1} MB, after drop {:.1} MB",
            held as f64 / 1e6,
            gone as f64 / 1e6
        ));
        after_drop.push(gone);
    }
    let baseline = after_drop[2];
    let worst = after_drop[2..].iter().copied().max().ok_or("no cycles")?;
    assert!(
        worst <= baseline + ALLOWED_GROWTH,
        "footprint after drop climbed from {baseline} to {worst} bytes over cycles 3 to 10"
    );
    Ok(())
}
