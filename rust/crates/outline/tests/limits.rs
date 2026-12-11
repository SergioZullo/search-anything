//! Each limit: its default is the number written next to it, and going past it gives what was found so far,
//! `complete: false` and the reason.

mod common;
use common::*;
use outline::*;
use std::time::Duration;

fn run(language: Language, text: &str, limits: &Limits) -> Outline {
    outline(language, text, limits, None)
}

#[test]
fn defaults_are_the_numbers_written_in_the_constants() {
    let l = Limits::default();
    assert_eq!(l.max_text_bytes, MAX_TEXT_BYTES);
    assert_eq!(l.max_symbols, MAX_SYMBOLS);
    assert_eq!(l.max_depth, MAX_DEPTH);
    assert_eq!(l.max_doc_chars, MAX_DOC_CHARS);
    assert_eq!(l.max_signature_chars, MAX_SIGNATURE_CHARS);
    assert_eq!(l.max_attribute_chars, MAX_ATTRIBUTE_CHARS);
    assert_eq!(l.max_name_chars, MAX_NAME_CHARS);
    assert_eq!(l.parse_time, PARSE_TIME);
    assert_eq!(l.walk_time, WALK_TIME);
    assert_eq!(
        (
            MAX_TEXT_BYTES,
            MAX_SYMBOLS,
            MAX_DEPTH,
            MAX_DOC_CHARS,
            MAX_SIGNATURE_CHARS,
            MAX_ATTRIBUTE_CHARS,
            MAX_NAME_CHARS
        ),
        (1_048_576, 5_000, 64, 2_000, 400, 300, 200)
    );
    assert_eq!(
        (PARSE_TIME, WALK_TIME),
        (Duration::from_millis(500), Duration::from_millis(500))
    );
}

// MARK: Text

#[test]
fn text_over_the_limit_is_read_as_far_as_the_last_line_end_before_it() {
    let line = "class A { }\n";
    let text = line.repeat(100);
    let limits = Limits {
        max_text_bytes: 5 * line.len() + 3,
        ..Limits::default()
    };
    let o = run(Language::CSharp, &text, &limits);
    assert_eq!(o.why, Some(Incomplete::TextTooLong));
    assert!(!o.complete);
    assert_eq!(o.symbols.len(), 5);
    assert_eq!(o.lines, 5);
}

#[test]
fn text_at_the_limit_is_read_whole() {
    let line = "class A { }\n";
    let limits = Limits {
        max_text_bytes: 5 * line.len(),
        ..Limits::default()
    };
    let o = run(Language::CSharp, &line.repeat(5), &limits);
    assert!(o.complete);
    assert_eq!(o.symbols.len(), 5);
}

#[test]
fn one_megabyte_text_over_the_default_limit_is_cut() {
    let text = "// a comment line\n".repeat(MAX_TEXT_BYTES / 18 + 10);
    assert!(text.len() > MAX_TEXT_BYTES);
    let o = run(Language::CSharp, &text, &Limits::default());
    assert_eq!(o.why, Some(Incomplete::TextTooLong));
    assert!(o.lines as usize <= MAX_TEXT_BYTES / 18);
}

#[test]
fn a_line_longer_than_the_limit_leaves_nothing_to_read() {
    let o = run(
        Language::CSharp,
        &"x".repeat(MAX_TEXT_BYTES + 1),
        &Limits::default(),
    );
    assert_eq!(o.why, Some(Incomplete::TextTooLong));
    assert!(o.symbols.is_empty());
}

// MARK: Symbols and nesting

#[test]
fn more_symbols_than_the_limit_stop_the_walk() {
    let mut text = String::from("class C {\n");
    for i in 0..(MAX_SYMBOLS + 10) {
        text.push_str(&format!("void M{i}() {{}}\n"));
    }
    text.push_str("}\n");
    let o = run(Language::CSharp, &text, &Limits::default());
    assert_eq!(o.symbols.len(), MAX_SYMBOLS);
    assert_eq!(o.why, Some(Incomplete::TooManySymbols));
    assert!(!o.complete);
}

#[test]
fn exactly_the_limit_of_symbols_is_complete() {
    let mut text = String::from("class C {\n");
    for i in 0..(MAX_SYMBOLS - 1) {
        text.push_str(&format!("void M{i}() {{}}\n"));
    }
    text.push_str("}\n");
    let o = run(Language::CSharp, &text, &Limits::default());
    assert_eq!(o.symbols.len(), MAX_SYMBOLS);
    assert!(o.complete);
}

fn nested_classes(depth: usize) -> String {
    let mut text = String::new();
    for i in 0..depth {
        text.push_str(&format!("class N{i} {{\n"));
    }
    text.push_str(&"}\n".repeat(depth));
    text
}

#[test]
fn nesting_at_the_limit_is_complete() {
    let o = run(
        Language::CSharp,
        &nested_classes(MAX_DEPTH as usize),
        &Limits::default(),
    );
    assert_eq!(o.symbols.len(), MAX_DEPTH as usize);
    assert!(o.complete);
}

#[test]
fn nesting_over_the_limit_leaves_out_what_is_inside() {
    let o = run(
        Language::CSharp,
        &nested_classes(MAX_DEPTH as usize + 1),
        &Limits::default(),
    );
    assert_eq!(o.symbols.len(), MAX_DEPTH as usize);
    assert_eq!(o.why, Some(Incomplete::TooDeep));
}

#[test]
fn a_long_chain_of_expressions_is_not_nesting() {
    // Deep in the syntax tree, flat in the file: `a + a + a ...` nests 500 levels of binary expressions.
    let text = format!(
        "class C {{ int M() {{ return {}; }} }}\n",
        vec!["a"; 500].join(" + ")
    );
    let o = run(Language::CSharp, &text, &Limits::default());
    assert!(o.complete);
    assert_eq!(o.symbols.len(), 2);
}

// MARK: Strings

#[test]
fn a_doc_comment_is_cut_at_its_limit() {
    let text = format!("/// {}\nclass A {{ }}\n", "word ".repeat(1_000));
    let o = run(Language::CSharp, &text, &Limits::default());
    let doc = &o.symbols[0].doc;
    assert_eq!(doc.chars().count(), MAX_DOC_CHARS);
    assert!(doc.ends_with('…'));
}

#[test]
fn a_signature_is_cut_at_its_limit() {
    let text = format!("class A {{ void M({}) {{ }} }}\n", "int a, ".repeat(200));
    let o = run(Language::CSharp, &text, &Limits::default());
    let signature = &o.symbols[1].signature;
    assert_eq!(signature.chars().count(), MAX_SIGNATURE_CHARS);
    assert!(signature.ends_with('…'));
}

#[test]
fn an_attribute_is_cut_at_its_limit() {
    let text = format!("[Route(\"{}\")]\nclass A {{ }}\n", "x".repeat(1_000));
    let o = run(Language::CSharp, &text, &Limits::default());
    let attribute = &o.symbols[0].attributes[0];
    assert_eq!(attribute.chars().count(), MAX_ATTRIBUTE_CHARS);
    assert!(attribute.starts_with("Route(\"xxx"));
}

#[test]
fn a_name_is_cut_at_its_limit() {
    let text = format!("class {} {{ }}\n", "N".repeat(1_000));
    let o = run(Language::CSharp, &text, &Limits::default());
    assert_eq!(o.symbols[0].name.chars().count(), MAX_NAME_CHARS);
}

#[test]
fn a_qualified_name_is_cut_at_its_limit() {
    let mut text = String::new();
    for i in 0..30 {
        text.push_str(&format!("class {}{i} {{\n", "N".repeat(100)));
    }
    text.push_str(&"}\n".repeat(30));
    let o = run(Language::CSharp, &text, &Limits::default());
    assert!(
        o.symbols
            .iter()
            .all(|s| s.qualified_name.chars().count() <= MAX_QUALIFIED_CHARS)
    );
    assert_eq!(o.symbols.len(), 30);
}

#[test]
fn bases_attributes_modifiers_and_imports_are_capped() {
    let bases = (0..100)
        .map(|i| format!("I{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let attrs = (0..100).map(|i| format!("[A{i}]")).collect::<String>();
    let text = format!("{attrs}\nclass C : {bases} {{ }}\n");
    let o = run(Language::CSharp, &text, &Limits::default());
    assert_eq!(o.symbols[0].bases.len(), MAX_BASES);
    assert_eq!(o.symbols[0].attributes.len(), MAX_ATTRIBUTES);
    let usings: String = (0..MAX_IMPORTS + 50)
        .map(|i| format!("using N{i};\n"))
        .collect();
    let o = run(Language::CSharp, &usings, &Limits::default());
    assert_eq!(o.imports.len(), MAX_IMPORTS);
}

#[test]
fn the_limits_can_be_lowered_and_are_kept() {
    let limits = Limits {
        max_doc_chars: 10,
        max_signature_chars: 12,
        max_attribute_chars: 8,
        max_name_chars: 6,
        ..Limits::default()
    };
    let text = sample("orders.cs");
    let o = run(Language::CSharp, &text, &limits);
    for s in &o.symbols {
        assert!(
            s.doc.chars().count() <= 10 && s.signature.chars().count() <= 12,
            "{}",
            s.qualified_name
        );
        assert!(s.name.chars().count() <= 6);
        assert!(s.attributes.iter().all(|a| a.chars().count() <= 8));
    }
}

// MARK: Time and cancel

#[test]
fn a_parse_that_takes_too_long_gives_nothing_and_says_so() {
    let limits = Limits {
        parse_time: Duration::ZERO,
        ..Limits::default()
    };
    let text = "class A { void M() { } }\n".repeat(20_000);
    let o = run(Language::CSharp, &text, &limits);
    assert_eq!(o.why, Some(Incomplete::ParseTimeout));
    assert!(o.symbols.is_empty() && !o.complete);
}

#[test]
fn a_walk_that_takes_too_long_gives_what_it_found_and_says_so() {
    let limits = Limits {
        walk_time: Duration::ZERO,
        ..Limits::default()
    };
    let o = run(Language::CSharp, &sample("orders.cs"), &limits);
    assert_eq!(o.why, Some(Incomplete::WalkTimeout));
    assert!(!o.complete);
}

#[test]
fn cancelling_before_the_start_gives_nothing() {
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let o = outline(
        Language::CSharp,
        &sample("orders.cs"),
        &Limits::default(),
        Some(&cancel),
    );
    assert_eq!(o.why, Some(Incomplete::Cancelled));
    assert!(o.symbols.is_empty());
}

#[test]
fn a_flag_that_is_never_set_changes_nothing() {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let text = sample("orders.cs");
    assert_eq!(
        outline(Language::CSharp, &text, &Limits::default(), Some(&cancel)),
        read(Language::CSharp, &text)
    );
}
