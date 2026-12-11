//! The samples in `tests/samples`, each read and compared with the outline written next to it
//! (`NAME.outline.txt`, checked by hand against the sample), then checked against the text itself.
//!
//! To write the expected files after a deliberate change: `BLESS_OUTLINES=1 cargo test -p outline --test samples`, then
//! read the changed files against their samples before keeping them.

mod common;
use common::*;
use outline::{Kind, Language, Outline};

fn expected_path(name: &str) -> std::path::PathBuf {
    samples_dir().join(format!("{name}.outline.txt"))
}

#[test]
fn every_sample_gives_the_outline_written_for_it() {
    let bless = std::env::var_os("BLESS_OUTLINES").is_some();
    let mut wrong = Vec::new();
    for (name, language) in all_samples() {
        let got = render(&read(language, &sample(name)));
        let path = expected_path(name);
        if bless {
            std::fs::write(&path, &got).expect("write expected outline");
            continue;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("no expected outline for {name}"));
        if got != want {
            wrong.push(name);
            eprintln!("--- {name}: got\n{got}\n--- expected\n{want}");
        }
    }
    assert!(wrong.is_empty(), "outlines differ for {wrong:?}");
}

#[test]
fn language_comes_from_the_file_name() {
    for (name, language) in all_samples() {
        assert_eq!(Language::of(name), Some(language), "{name}");
    }
    assert_eq!(Language::of("A.CS"), Some(Language::CSharp));
    assert_eq!(Language::of("page.cshtml"), None);
    assert_eq!(Language::of("page.razor"), None);
    assert_eq!(Language::of("Makefile"), None);
    assert_eq!(Language::of("noext."), None);
    assert_eq!(Language::of("x.d.ts"), Some(Language::TypeScript));
}

/// Every symbol's first line has its name or one of its attributes in it, and the lines make sense.
fn check_lines(name: &str, text: &str, o: &Outline) {
    let lines = engine_lines(text);
    assert_eq!(o.lines as usize, lines.len(), "{name}: line count");
    for (i, s) in o.symbols.iter().enumerate() {
        let who = format!("{name}: #{i} {} {}", s.kind.name(), s.qualified_name);
        assert!(
            s.first_line >= 1 && s.first_line <= s.last_line,
            "{who}: lines {}-{}",
            s.first_line,
            s.last_line
        );
        assert!(
            s.last_line as usize <= lines.len(),
            "{who}: last line {} of {}",
            s.last_line,
            lines.len()
        );
        let first = lines[s.first_line as usize - 1];
        let shown = match s.kind {
            Kind::TopLevel => true,
            Kind::Indexer => first.contains("this"),
            _ => first.contains(&s.name) || s.attributes.iter().any(|a| first.contains(a.as_str())),
        };
        assert!(shown, "{who}: line {} is {first:?}", s.first_line);
        if let Some(b) = s.body_first_line {
            assert!(
                b >= s.first_line && b <= s.last_line,
                "{who}: body line {b}"
            );
        }
        if let Some(p) = s.parent {
            assert!((p as usize) < i, "{who}: parent {p} comes after it");
            let parent = &o.symbols[p as usize];
            if s.kind != Kind::Region {
                assert!(
                    parent.first_line <= s.first_line && s.last_line <= parent.last_line,
                    "{who}: lines {}-{} are not inside parent {} {}-{}",
                    s.first_line,
                    s.last_line,
                    parent.qualified_name,
                    parent.first_line,
                    parent.last_line
                );
            }
        }
    }
}

#[test]
fn lines_match_the_text_in_every_sample() {
    for (name, language) in all_samples() {
        let text = sample(name);
        check_lines(name, &text, &read(language, &text));
    }
}

#[test]
fn samples_have_no_syntax_errors_except_the_ones_written_in() {
    for (name, language) in all_samples() {
        let o = read(language, &sample(name));
        assert_eq!(o.errors, 0, "{name}");
        assert!(o.complete, "{name}");
    }
}

#[test]
fn the_same_text_gives_the_same_outline_every_time() {
    for (name, language) in all_samples() {
        let text = sample(name);
        let a = read(language, &text);
        let b = read(language, &text);
        assert_eq!(a, b, "{name}");
        assert_eq!(format!("{a:?}"), format!("{b:?}"), "{name}");
    }
}

fn with_crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

#[test]
fn crlf_gives_the_same_outline_as_lf() {
    for (name, language) in all_samples() {
        let text = sample(name);
        assert_eq!(
            read(language, &text),
            read(language, &with_crlf(&text)),
            "{name}"
        );
    }
}

#[test]
fn a_byte_order_mark_is_not_text() {
    for (name, language) in all_samples() {
        let text = sample(name);
        let with_bom = format!("\u{FEFF}{text}");
        assert_eq!(read(language, &text), read(language, &with_bom), "{name}");
    }
}

#[test]
fn a_lone_carriage_return_is_not_a_line_end() {
    // The engine splits lines at line feeds only, so a file with old Mac line ends is one line to it.
    let text = "class A {\r  void M() {\r  }\r}\r";
    let o = read(Language::CSharp, text);
    assert_eq!(o.lines, 1);
    let a = o
        .symbols
        .iter()
        .find(|s| s.name == "A")
        .expect("class A is still found");
    assert_eq!((a.first_line, a.last_line), (1, 1));
    // And with line feeds in between, the lines count from them.
    let mixed = "class A {\r\n  void M() {\r  }\r\n}\r\n";
    let o = read(Language::CSharp, mixed);
    assert_eq!(o.lines, 3);
    assert_eq!(
        o.symbols
            .iter()
            .find(|s| s.name == "A")
            .map(|s| (s.first_line, s.last_line)),
        Some((1, 3))
    );
}

#[test]
fn crlf_text_of_doc_and_signature_has_no_carriage_returns() {
    let text = with_crlf(&sample("orders.cs"));
    let o = read(Language::CSharp, &text);
    for s in &o.symbols {
        for field in [&s.doc, &s.signature, &s.name, &s.qualified_name] {
            assert!(!field.contains('\r'), "{}", s.qualified_name);
        }
    }
}

#[test]
fn letters_beyond_ascii_are_kept_as_written() {
    let text = "namespace Ünï;\npublic class Cläss { public void Méthode() { } }\n";
    let o = read(Language::CSharp, text);
    assert_eq!(
        o.symbols
            .iter()
            .find(|s| s.kind == Kind::Class)
            .map(|s| s.qualified_name.as_str()),
        Some("Ünï.Cläss")
    );
    assert_eq!(o.errors, 0);
}
