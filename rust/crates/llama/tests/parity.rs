//! The vectors against those of the Swift engine (full model, context 2048, Metal) for nine texts, the two longest
//! among them. Need the model: skipped, with the reason printed, when `DIGUP_MODELS` is not set.
mod common;

use llama::{Device, Options, TextEncoder};
use std::error::Error;

fn parity(device: Device, minimum: f64) -> Result<(), Box<dyn Error>> {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one_at_a_time = common::serial();
    let cases = common::fixture()?;
    let mut encoder = TextEncoder::open(
        &model,
        &Options {
            device,
            ..Options::default()
        },
    )?;
    let texts: Vec<&str> = cases.iter().map(|c| c.text.as_str()).collect();
    let vectors = encoder.embed(&texts)?;
    assert_eq!(vectors.len(), cases.len());
    let mut worst = (f64::MAX, "");
    for (case, vector) in cases.iter().zip(&vectors) {
        let cosine = common::cosine(vector.as_slice(), &case.vector);
        common::say(&format!("{device:?} {} cosine {cosine:.9}", case.name));
        if cosine < worst.0 {
            worst = (cosine, &case.name);
        }
    }
    assert!(
        worst.0 >= minimum,
        "{device:?}: {} has cosine {} against Swift, below {minimum}",
        worst.1,
        worst.0
    );
    Ok(())
}

#[test]
fn metal_matches_swift_to_0_99999() -> Result<(), Box<dyn Error>> {
    parity(Device::Metal, 0.99999)
}

#[test]
fn processor_matches_swift_to_0_999() -> Result<(), Box<dyn Error>> {
    parity(Device::Processor, 0.999)
}

#[test]
fn the_fixture_has_the_two_longest_strings() -> Result<(), Box<dyn Error>> {
    let cases = common::fixture()?;
    let mut sizes: Vec<usize> = cases.iter().map(|c| c.text.len()).collect();
    sizes.sort_unstable();
    assert!(sizes[sizes.len() - 1] > 25_000 && sizes[sizes.len() - 2] > 5_000);
    Ok(())
}
