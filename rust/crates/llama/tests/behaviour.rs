//! What the encoder does with awkward input and how it batches. Needs the model (see `common::model_path`).
mod common;

use llama::{Device, Error, Options, TextEncoder};
use std::error::Error as StdError;
use std::num::NonZeroU32;

type Test = Result<(), Box<dyn StdError>>;

fn open(model: &std::path::Path, options: Options) -> Result<TextEncoder, Error> {
    TextEncoder::open(model, &options)
}

#[test]
fn text_after_a_nul_is_not_lost() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let with_nul = "alpha\0the rest of a long sentence about invoices and rent";
    assert!(encoder.token_count(with_nul)? > encoder.token_count("alpha")?);
    let v = encoder.embed(&[with_nul, "alpha"])?;
    assert!(common::cosine(v[0].as_slice(), v[1].as_slice()) < 0.99);
    Ok(())
}

#[test]
fn empty_text_has_a_vector() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    assert_eq!(encoder.embed(&[""])?.len(), 1);
    Ok(())
}

#[test]
fn no_texts_give_no_vectors_and_no_work() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    assert!(encoder.embed(&[])?.is_empty());
    assert!(encoder.embed_batches(&[]).next().is_none());
    Ok(())
}

#[test]
fn forty_short_texts_make_three_batches_of_16_16_8() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let owned: Vec<String> = (0..40)
        .map(|i| format!("task: search result | query: invoice number {i}"))
        .collect();
    let texts: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut sizes = Vec::new();
    let mut next = 0;
    for batch in encoder.embed_batches(&texts) {
        let batch = batch?;
        assert_eq!(batch.range.start, next);
        assert_eq!(batch.vectors.len(), batch.range.len());
        assert!(batch.tokens > 0 && !batch.process_time.is_zero());
        next = batch.range.end;
        sizes.push(batch.vectors.len());
    }
    assert_eq!((sizes, next), (vec![16, 16, 8], 40));
    Ok(())
}

#[test]
fn a_text_that_does_not_fit_starts_the_next_batch() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    // 64 tokens of context: two texts of ~40 tokens cannot share a batch.
    let mut encoder = open(
        &model,
        Options {
            context_tokens: 64,
            ..Options::default()
        },
    )?;
    let base = "the quarterly report describes revenue growth across three regions with notes on supply chain delays";
    let long = format!("{base} {base} {base}");
    let texts = [long.as_str(), long.as_str(), "short"];
    let tokens = encoder.token_count(&long)?;
    assert!(
        (33..=64).contains(&tokens),
        "the text should take 33 to 64 tokens, not {tokens}"
    );
    let ranges: Vec<_> = encoder
        .embed_batches(&texts)
        .map(|b| b.map(|b| b.range))
        .collect::<Result<_, _>>()?;
    assert_eq!(ranges, vec![0..1, 1..3]);
    Ok(())
}

#[test]
fn a_long_text_is_cut_to_the_context_size() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(
        &model,
        Options {
            context_tokens: 64,
            ..Options::default()
        },
    )?;
    let long = "word ".repeat(500);
    assert_eq!(encoder.token_count(&long)?, 64);
    assert_eq!(encoder.embed(&[long.as_str()])?.len(), 1);
    Ok(())
}

#[test]
fn a_text_alone_and_in_a_batch_give_the_same_vector() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let cases = common::fixture()?;
    let texts: Vec<&str> = cases.iter().map(|c| c.text.as_str()).collect();
    let together = encoder.embed(&texts)?;
    for (text, in_batch) in texts.iter().zip(&together) {
        let alone = encoder.embed(&[text])?;
        assert!(common::cosine(alone[0].as_slice(), in_batch.as_slice()) >= 0.9999);
    }
    Ok(())
}

#[test]
fn threads_can_be_set_at_open_and_later_on_the_processor() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let two = NonZeroU32::new(2).ok_or("2")?;
    let mut encoder = open(
        &model,
        Options {
            device: Device::Processor,
            threads: Some(two),
            ..Options::default()
        },
    )?;
    let before = encoder.embed(&["task: search result | query: rent receipt"])?;
    encoder.set_threads(NonZeroU32::new(1).ok_or("1")?)?;
    let after = encoder.embed(&["task: search result | query: rent receipt"])?;
    assert!(common::cosine(before[0].as_slice(), after[0].as_slice()) >= 0.9999);
    Ok(())
}

#[test]
fn the_vectors_are_unit_length_and_finite() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let v = encoder.embed(&["task: search result | query: x"])?;
    let norm: f64 = v[0]
        .as_slice()
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    assert!((norm - 1.0).abs() < 1e-5);
    Ok(())
}

#[test]
fn the_stored_bytes_are_the_half_floats_in_little_endian() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let v = &encoder.embed(&["task: search result | query: x"])?[0];
    let bytes = v.to_f16_le_bytes();
    let back: Vec<f32> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| half::f16::from_bits(u16::from_le_bytes(*c)).to_f32())
        .collect();
    assert!(common::cosine(&back, v.as_slice()) >= 0.99999);
    Ok(())
}

#[test]
fn the_picture_and_sound_file_is_not_a_text_model() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let other = model.with_file_name("mmproj-embeddinggemma-2-Q8_0.gguf");
    if !other.is_file() {
        common::skip("the mmproj file is not next to the model");
        return Ok(());
    }
    let result = TextEncoder::open(&other, &Options::default());
    common::say(&format!(
        "mmproj opened as text model: {:?}",
        result.as_ref().err().map(ToString::to_string)
    ));
    assert!(result.is_err());
    Ok(())
}

/// Texts for the token tests: short, non-ASCII, empty, and one far longer than the context, which gets cut.
fn token_test_texts() -> Vec<String> {
    vec![
        "title: invoices | text: the rent is due on the first".to_owned(),
        "title: größe | text: Überprüfung der Rechnung für 日本語のテキスト and emoji 🦀"
            .to_owned(),
        String::new(),
        "word ".repeat(6_000),
        "title: last | text: a short one after the long one".to_owned(),
    ]
}

#[test]
fn tokens_given_to_embed_tokens_are_what_embed_would_tokenise() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let owned = token_test_texts();
    let texts: Vec<&str> = owned.iter().map(String::as_str).collect();
    let tokens: Vec<Vec<i32>> = texts
        .iter()
        .map(|t| encoder.tokens(t))
        .collect::<Result<_, _>>()?;
    // The long text is cut to exactly the context size, as `token_count` says.
    assert_eq!(tokens[3].len(), encoder.max_tokens());
    for (text, t) in texts.iter().zip(&tokens) {
        assert_eq!(encoder.token_count(text)?, t.len());
    }
    let slices: Vec<&[i32]> = tokens.iter().map(Vec::as_slice).collect();
    let by_text: Vec<_> = encoder.embed_batches(&texts).collect::<Result<_, _>>()?;
    let by_tokens: Vec<_> = encoder.embed_tokens(&slices).collect::<Result<_, _>>()?;
    assert_eq!(by_text.len(), by_tokens.len());
    for (a, b) in by_text.iter().zip(&by_tokens) {
        assert_eq!((a.range.clone(), a.tokens), (b.range.clone(), b.tokens));
        assert_eq!(a.vectors.len(), b.vectors.len());
        for (x, y) in a.vectors.iter().zip(&b.vectors) {
            assert_eq!(x.as_slice(), y.as_slice(), "vectors must be identical");
        }
    }
    Ok(())
}

#[test]
fn embed_tokens_names_the_sequence_it_refuses() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut encoder = open(&model, Options::default())?;
    let good = encoder.tokens("title: a | text: b")?;
    let empty: Vec<i32> = Vec::new();
    let unknown = vec![i32::MAX];
    let too_long = vec![good[0]; encoder.max_tokens() + 1];
    for (bad, what) in [
        (&empty, "empty"),
        (&unknown, "unknown"),
        (&too_long, "long"),
    ] {
        let slices: Vec<&[i32]> = vec![good.as_slice(), good.as_slice(), bad.as_slice()];
        let failure = encoder
            .embed_tokens(&slices)
            .find_map(Result::err)
            .ok_or_else(|| format!("{what}: no error"))?;
        assert_eq!(failure.text_index(), Some(2), "{what}");
    }
    Ok(())
}

/// The encoder as the search service opens it: one query at a time, 512 tokens.
fn query_options() -> Options {
    Options {
        context_tokens: 512,
        max_sequences: 1,
        ..Options::default()
    }
}

#[test]
fn a_query_of_512_tokens_or_fewer_has_the_same_vector_at_512_and_at_2048() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let mut documents = open(&model, Options::default())?;
    let mut queries = open(&model, query_options())?;
    let long_but_fits = format!("task: search result | query: {}", "invoice ".repeat(400));
    let owned = [
        "task: search result | query: rent".to_owned(),
        "task: search result | query: größe der Rechnung für 日本語のテキスト 🦀".to_owned(),
        "task: code retrieval | query: retry a failed call with backoff".to_owned(),
        long_but_fits,
    ];
    for text in &owned {
        let n = documents.token_count(text)?;
        assert!(n <= 512, "the test text must fit: {n} tokens");
        let a = documents.embed(&[text.as_str()])?;
        let b = queries.embed(&[text.as_str()])?;
        assert_eq!(a[0].as_slice(), b[0].as_slice(), "{text}");
    }
    // The longest of them is near the limit, so the test would notice a context that is a little too small.
    assert!(documents.token_count(&owned[3])? > 400);
    Ok(())
}

#[test]
fn a_query_over_512_tokens_is_cut_to_512_with_the_end_token() -> Test {
    let Some(model) = common::model_path() else {
        return Ok(());
    };
    let _one = common::serial();
    let documents = open(&model, Options::default())?;
    let mut queries = open(&model, query_options())?;
    let long = format!("task: search result | query: {}", "word ".repeat(4000));
    let cut = queries.tokens(&long)?;
    let uncut = documents.tokens(&long)?;
    let end = *documents
        .tokens("")?
        .last()
        .ok_or("an empty text has no tokens")?;
    assert_eq!(cut.len(), 512);
    assert_eq!(cut[..511], uncut[..511]);
    assert_eq!(cut[511], end);
    // And it embeds: the cut text is accepted by the 512 context, and gives the vector of its own 512 tokens.
    let by_text = queries.embed(&[long.as_str()])?;
    let by_tokens = queries
        .embed_tokens(&[cut.as_slice()])
        .next()
        .ok_or("no batch")??;
    assert_eq!(by_text[0].as_slice(), by_tokens.vectors[0].as_slice());
    Ok(())
}
