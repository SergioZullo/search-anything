//! Options that used to abort the whole process inside llama.cpp now come back as errors. Each test opens the real
//! model, since the aborts were in llama.cpp's own checks, after the model is loaded.
mod common;

use llama::{Device, Error, Options, TextEncoder};
use std::error::Error as StdError;
use std::num::NonZeroU32;

type Test = Result<(), Box<dyn StdError>>;

#[test]
fn a_context_with_fewer_tokens_than_sequences_is_an_error_not_an_abort() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let options = Options {
        context_tokens: 8,
        max_sequences: 16,
        ..Options::default()
    };
    assert!(matches!(
        TextEncoder::open(&model, &options),
        Err(Error::InvalidOptions(_))
    ));
    Ok(())
}

#[test]
fn twenty_thousand_threads_is_an_error_not_an_abort() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let options = Options {
        device: Device::Processor,
        threads: NonZeroU32::new(20_000),
        ..Options::default()
    };
    assert!(matches!(
        TextEncoder::open(&model, &options),
        Err(Error::InvalidOptions(_))
    ));
    Ok(())
}

#[test]
fn set_threads_refuses_twenty_thousand_and_keeps_working() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = TextEncoder::open(
        &model,
        &Options {
            device: Device::Processor,
            ..Options::default()
        },
    )?;
    assert!(matches!(
        encoder.set_threads(NonZeroU32::new(20_000).ok_or("n")?),
        Err(Error::InvalidOptions(_))
    ));
    assert_eq!(
        encoder
            .embed(&["task: search result | query: still works"])?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn a_context_longer_than_the_model_was_trained_for_is_an_error() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    for tokens in [100_000_000u32, 2_147_483_632, 1_000_000] {
        let options = Options {
            context_tokens: tokens,
            ..Options::default()
        };
        let result = TextEncoder::open(&model, &options);
        common::say(&format!(
            "context {tokens}: {:?}",
            result.as_ref().err().map(ToString::to_string)
        ));
        assert!(
            matches!(result, Err(Error::ContextTooLarge { requested, .. }) if requested == tokens)
        );
    }
    Ok(())
}

#[test]
fn a_context_that_is_not_a_multiple_of_the_sequences_is_an_error_not_an_abort() -> Test {
    // Found while testing: llama.cpp asserts in its pooling graph for 2049 tokens with 16 sequences.
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    for (tokens, sequences) in [(2049u32, 16u32), (1000, 16), (2048, 3)] {
        let options = Options {
            context_tokens: tokens,
            max_sequences: sequences,
            ..Options::default()
        };
        assert!(
            matches!(
                TextEncoder::open(&model, &options),
                Err(Error::InvalidOptions(_))
            ),
            "{tokens} / {sequences}"
        );
    }
    Ok(())
}

#[test]
fn the_defaults_open_without_a_warm_up() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    TextEncoder::open(
        &model,
        &Options {
            warm_up: false,
            ..Options::default()
        },
    )?;
    Ok(())
}
