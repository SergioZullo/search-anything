//! Proof, on the real vocabulary, that cutting a text to a byte budget before tokenising does not change the tokens
//! that are kept. Needs the model: skipped (or failed, with `LLAMA_TESTS_REQUIRE_MODEL=1`) without it.
use crate::encoder::{Device, Options, TextEncoder};
use crate::plan::{byte_budget, truncate};
use std::io::Write;
use std::time::Instant;

fn model() -> Option<std::path::PathBuf> {
    match std::env::var_os("DIGUP_MODELS") {
        Some(dir) => Some(std::path::PathBuf::from(dir).join("embeddinggemma-2-Q8_0.gguf")),
        None => {
            assert!(
                std::env::var_os("LLAMA_TESTS_REQUIRE_MODEL").is_none(),
                "LLAMA_TESTS_REQUIRE_MODEL is set but DIGUP_MODELS is not"
            );
            let _ = writeln!(
                std::io::stderr(),
                "SKIPPED (needs the model): set DIGUP_MODELS"
            );
            None
        }
    }
}

fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// A deterministic mix of words, digits and punctuation.
fn ordinary(bytes: usize) -> String {
    let words = [
        "the",
        "quarterly",
        "report",
        "describes",
        "revenue",
        "growth",
        "across",
        "regions",
        "fn",
        "main()",
        "{",
        "}",
        "x1",
        "2025-03-14",
        "invoice",
        "naïve",
        "Straße",
        "café",
        "\n",
        "\t",
        ",",
        ".",
        ";",
        "return",
        "async",
    ];
    let mut state = 12345u64;
    let mut s = String::new();
    while s.len() < bytes {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        s.push_str(words[(state >> 33) as usize % words.len()]);
        s.push(' ');
    }
    s
}

fn cases() -> Vec<(&'static str, String)> {
    vec![
        ("ordinary", ordinary(1_500_000)),
        ("no spaces", "abcdefghij".repeat(30_000)),
        ("one letter", "a".repeat(200_000)),
        (
            "runs of spaces",
            format!("x{}y{}z", " ".repeat(500_000), " ".repeat(500_000)),
        ),
        ("newlines", "line\n\n\n\n\n\n\n\n\n\n".repeat(60_000)),
        ("emoji", "😀🎉🔥👍🏽".repeat(60_000)),
        ("arabic", "مرحبا بالعالم هذا نص عربي طويل ".repeat(30_000)),
        ("japanese", "東京タワーは高い塔です。".repeat(50_000)),
        ("eos repeats", "<eos>".repeat(20_000)),
        (
            "special mix",
            "<start_of_turn>user\nhi<end_of_turn>\n<eos><bos>".repeat(10_000),
        ),
        ("byte tokens", "<0x41><0x0A>".repeat(40_000)),
        ("nul runs", "\0\0\0 a \0".repeat(60_000)),
        ("digits", "1234567890".repeat(50_000)),
        (
            "urls and code",
            "https://example.com/a/b?c=d&e=f fn x<T>(a: &[T]) -> Option<&T> { a.first() }\n"
                .repeat(20_000),
        ),
    ]
}

fn open(max_tokens: u32) -> Option<TextEncoder> {
    let path = model()?;
    let options = Options {
        context_tokens: max_tokens,
        device: Device::Processor,
        warm_up: false,
        ..Options::default()
    };
    TextEncoder::open(path, &options).ok()
}

#[test]
fn the_cut_does_not_change_the_kept_tokens() {
    for max_tokens in [64u32, 2048] {
        let Some(encoder) = open(max_tokens) else {
            return;
        };
        let budget = byte_budget(encoder.model.max_piece_bytes(), max_tokens as usize);
        say(&format!(
            "context {max_tokens}: longest piece {} bytes, budget {budget} bytes",
            encoder.model.max_piece_bytes()
        ));
        for (name, text) in cases() {
            let cut = encoder.tokens(&text);
            let mut whole = encoder.model.tokenize(&text);
            if let Ok(w) = whole.as_mut() {
                truncate(w, max_tokens as usize, encoder.model.eos());
            }
            let cut_len = text.len().min(budget);
            say(&format!(
                "  {name}: {} bytes, tokenised {cut_len}",
                text.len()
            ));
            assert_eq!(cut.ok(), whole.ok(), "{name} at context {max_tokens}");
        }
    }
}

#[test]
fn a_million_eos_markers_are_tokenised_quickly() {
    let Some(encoder) = open(2048) else { return };
    let text = "<eos>".repeat(1_000_000);
    // For comparison, what tokenising the text without the cut costs (a quarter of a million bytes is as much as is
    // worth waiting for: the time grows faster than the text).
    let before = Instant::now();
    let whole = encoder.model.tokenize(&"<eos>".repeat(50_000));
    say(&format!(
        "no cut, 50,000 x <eos>: {:?} tokens in {:?}",
        whole.map(|t| t.len()),
        before.elapsed()
    ));
    let started = Instant::now();
    let count = encoder.token_count(&text);
    let took = started.elapsed();
    say(&format!("1,000,000 x <eos>: {count:?} tokens in {took:?}"));
    assert_eq!(count.ok(), Some(2048));
    assert!(took.as_secs_f64() < 1.0, "took {took:?}");
}
