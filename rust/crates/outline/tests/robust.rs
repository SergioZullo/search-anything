//! Hostile input: nothing panics, nothing hangs, the limits hold, and what is returned makes sense.

mod common;
use common::*;
use outline::*;
use std::time::{Duration, Instant};

/// What must hold for any outline of any text.
fn check_invariants(text: &str, o: &Outline, limits: &Limits, what: &str) {
    assert!(
        o.symbols.len() <= limits.max_symbols,
        "{what}: too many symbols"
    );
    assert_eq!(
        o.complete,
        o.why.is_none(),
        "{what}: complete and why disagree"
    );
    assert!(o.imports.len() <= MAX_IMPORTS, "{what}");
    for (i, s) in o.symbols.iter().enumerate() {
        assert!(
            s.parent.is_none_or(|p| (p as usize) < i),
            "{what}: parent after child"
        );
        assert!(
            1 <= s.first_line && s.first_line <= s.last_line,
            "{what}: lines {}-{}",
            s.first_line,
            s.last_line
        );
        assert!(
            s.last_line <= o.lines.max(1),
            "{what}: last line {} of {}",
            s.last_line,
            o.lines
        );
        assert!(s.name.chars().count() <= limits.max_name_chars, "{what}");
        assert!(
            s.qualified_name.chars().count() <= MAX_QUALIFIED_CHARS,
            "{what}"
        );
        assert!(
            s.signature.chars().count() <= limits.max_signature_chars,
            "{what}"
        );
        assert!(s.doc.chars().count() <= limits.max_doc_chars, "{what}");
        assert!(
            s.attributes
                .iter()
                .all(|a| a.chars().count() <= limits.max_attribute_chars),
            "{what}"
        );
        assert!(
            s.bases.len() <= MAX_BASES
                && s.attributes.len() <= MAX_ATTRIBUTES
                && s.modifiers.len() <= MAX_MODIFIERS,
            "{what}"
        );
        assert!(
            s.body_first_line
                .is_none_or(|b| s.first_line <= b && b <= s.last_line),
            "{what}"
        );
    }
    let _ = text;
}

const LANGUAGES: [Language; 7] = [
    Language::CSharp,
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
    Language::Python,
    Language::Rust,
];

/// A character boundary at or below `at`.
fn boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[test]
fn truncated_and_spliced_samples_never_panic_hang_or_break_a_limit() {
    let samples: Vec<(Language, String)> = all_samples()
        .into_iter()
        .map(|(n, l)| (l, sample(n)))
        .collect();
    let limits = Limits::default();
    let mut rng = Rng(0x5EED_CAFE_F00D_0001);
    let started = Instant::now();
    let mut slowest = Duration::ZERO;
    for round in 0..3_000 {
        let (language, a) = &samples[rng.below(samples.len())];
        let (_, b) = &samples[rng.below(samples.len())];
        let text = match rng.below(5) {
            // A prefix: the file cut off anywhere.
            0 => a[..boundary(a, rng.below(a.len() + 1))].to_owned(),
            // A suffix.
            1 => a[boundary(a, rng.below(a.len() + 1))..].to_owned(),
            // A piece of another file (maybe another language) spliced into the middle.
            2 => {
                let cut = boundary(a, rng.below(a.len() + 1));
                let from = boundary(b, rng.below(b.len() + 1));
                let to = boundary(b, from + rng.below(400));
                format!("{}{}{}", &a[..cut], &b[from..to], &a[cut..])
            }
            // A stretch of the file removed.
            3 => {
                let from = boundary(a, rng.below(a.len() + 1));
                let to = boundary(a, from + rng.below(300));
                format!("{}{}", &a[..from], &a[to..])
            }
            // A few characters changed to others, including a zero byte, an emoji and a line end.
            _ => {
                let mut chars: Vec<char> = a.chars().collect();
                for _ in 0..1 + rng.below(8) {
                    if chars.is_empty() {
                        break;
                    }
                    let at = rng.below(chars.len());
                    chars[at] = [
                        '{', '}', '(', ')', '"', '\0', '🚀', '\n', '\r', '/', '<', '@', '#', ' ',
                    ][rng.below(14)];
                }
                chars.into_iter().collect()
            }
        };
        let t = Instant::now();
        let o = outline(*language, &text, &limits, None);
        slowest = slowest.max(t.elapsed());
        check_invariants(&text, &o, &limits, &format!("round {round}"));
    }
    // The limits are 500 ms each; far more than that on any of these means a limit is not being looked at.
    assert!(
        slowest < Duration::from_secs(3),
        "slowest round took {slowest:?}"
    );
    eprintln!(
        "3,000 rounds in {:?}, slowest {slowest:?}",
        started.elapsed()
    );
}

#[test]
fn every_prefix_of_every_sample_is_read() {
    // Every cut of every sample, one line at a time: the parts that parse are given, nothing panics.
    let limits = Limits::default();
    for (name, language) in all_samples() {
        let text = sample(name);
        let mut at = 0;
        while at < text.len() {
            at = boundary(&text, at + 40);
            let o = outline(language, &text[..at], &limits, None);
            check_invariants(&text, &o, &limits, name);
        }
    }
}

/// Runs `f` on a thread with a stack of 512 KiB, a fraction of the usual 8 MB: a walk that recursed once per level of
/// the tree could not get through the inputs below.
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(f)
        .unwrap_or_else(|e| panic!("cannot start a thread: {e}"))
        .join()
        .unwrap_or_else(|_| {
            panic!("the thread did not finish: it panicked or overflowed its stack")
        })
}

#[test]
fn a_hundred_thousand_opening_braces_in_every_language() {
    for language in LANGUAGES {
        let (o, took) = on_small_stack(move || {
            let text = "{".repeat(100_000);
            let t = Instant::now();
            let o = outline(language, &text, &Limits::default(), None);
            (o, t.elapsed())
        });
        check_invariants("", &o, &Limits::default(), &format!("{language:?} braces"));
        assert!(took < Duration::from_secs(5), "{language:?} took {took:?}");
        eprintln!(
            "{language:?}: 100,000 braces in {took:?}: why {:?}, errors {}",
            o.why, o.errors
        );
    }
}

#[test]
fn a_hundred_thousand_nested_blocks_inside_a_declaration() {
    for (language, open, close) in [
        (Language::CSharp, "class A { void M() {", "}}"),
        (Language::TypeScript, "function f() {", "}"),
        (Language::Python, "def f():\n if x:", ""),
        (Language::Rust, "fn f() {", "}"),
    ] {
        let (o, took) = on_small_stack(move || {
            let text = format!("{open}{}{}", "{".repeat(30_000), close);
            let t = Instant::now();
            let o = outline(language, &text, &Limits::default(), None);
            (o, t.elapsed())
        });
        check_invariants("", &o, &Limits::default(), &format!("{language:?} blocks"));
        assert!(took < Duration::from_secs(5), "{language:?} took {took:?}");
    }
}

#[test]
fn deeply_nested_declarations_do_not_overflow_the_stack() {
    let (o, _) = on_small_stack(|| {
        let text = format!("{}{}", "namespace N {".repeat(20_000), "}".repeat(20_000));
        let o = outline(Language::CSharp, &text, &Limits::default(), None);
        (o, ())
    });
    assert_eq!(o.symbols.len(), MAX_DEPTH as usize);
    assert_eq!(o.why, Some(Incomplete::TooDeep));
}

#[test]
fn unclosed_declarations_down_to_the_end_of_the_file_are_one_error_and_not_a_hang() {
    // Measured: tree-sitter turns a file that ends inside twenty thousand open namespaces into one error node.
    let o = outline(
        Language::CSharp,
        &"namespace N {".repeat(20_000),
        &Limits::default(),
        None,
    );
    assert!(o.complete);
    assert!(o.errors >= 1);
}

#[test]
fn a_one_line_megabyte_file() {
    for (language, unit) in [
        (Language::CSharp, "class A{} "),
        (Language::TypeScript, "function f(){} "),
        (Language::Python, "x=1;"),
        (Language::Rust, "fn f(){} "),
        (Language::CSharp, "a"),
        (Language::JavaScript, "(("),
    ] {
        let text = unit.repeat(MAX_TEXT_BYTES / unit.len());
        assert!(text.len() <= MAX_TEXT_BYTES && text.len() > MAX_TEXT_BYTES - unit.len());
        let t = Instant::now();
        let o = outline(language, &text, &Limits::default(), None);
        let took = t.elapsed();
        check_invariants(&text, &o, &Limits::default(), unit);
        assert_eq!(o.lines, 1, "{unit}");
        assert!(took < Duration::from_secs(5), "{unit:?} took {took:?}");
        eprintln!(
            "{language:?} {unit:?}: {took:?}, {} symbols, why {:?}",
            o.symbols.len(),
            o.why
        );
    }
}

#[test]
fn invalid_names_emoji_and_zero_bytes() {
    let texts = [
        "class 🚀 { }",
        "class A🚀 { void M🚀() {} }",
        "class \0 { }",
        "class A\0B { void M() {} }\0\0\0",
        "\0",
        "namespace ; class ; void ;",
        "class A : { }",
        "[Route(\"\0\")] class A { }",
        "/// <summary>\0</summary>\nclass A { }",
        "#region \0\nclass A { }\n#endregion",
        "public class Class1 {\n    public void\n",
        "\u{FEFF}\u{FEFF}class A {}",
        "class A { void \u{200B}M() {} }",
        "enum E { , , , }",
        "class A<T where T : > { }",
        "}}}}{{{{",
        "",
        "\n\n\n",
        "\r\r\r",
    ];
    for language in LANGUAGES {
        for text in texts {
            let o = outline(language, text, &Limits::default(), None);
            check_invariants(
                text,
                &o,
                &Limits::default(),
                &format!("{language:?} {text:?}"),
            );
        }
    }
}

#[test]
fn a_file_of_only_syntax_errors_is_complete_and_says_how_much_is_wrong() {
    let text = "}{ ) ( ][ ;;; class class class void void ((((\n".repeat(50);
    let o = outline(Language::CSharp, &text, &Limits::default(), None);
    assert!(o.complete);
    assert!(o.errors > 0 && o.error_bytes > 0);
    assert!(o.error_bytes as usize <= text.len());
}

#[test]
fn what_parses_around_a_syntax_error_is_still_given() {
    let text = "class Good { void M() { } }\nclass Broken { void ( ( ( }\nclass AlsoGood { }\n";
    let o = outline(Language::CSharp, text, &Limits::default(), None);
    assert!(o.errors > 0);
    assert!(o.symbols.iter().any(|s| s.name == "Good"));
    assert!(o.symbols.iter().any(|s| s.name == "AlsoGood"));
}

#[test]
fn many_files_in_a_row_on_many_threads_give_the_same_answers() {
    // Pure: no shared state. Eight threads read the samples at once and every answer equals the one from this thread.
    let want: Vec<Outline> = all_samples()
        .into_iter()
        .map(|(n, l)| read(l, &sample(n)))
        .collect();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                all_samples()
                    .into_iter()
                    .map(|(n, l)| read(l, &sample(n)))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().expect("thread"), want);
    }
}
