//! Shared by the test files: sample loading, a readable text form of an outline, the engine's way of counting lines
//! and a small fixed-seed generator (the crate has no random number dependency, and the tests want the same rounds
//! every time).
#![allow(dead_code)]

use outline::{Language, Limits, Outline, Symbol, outline};
use std::fmt::Write as _;
use std::path::PathBuf;

pub fn samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/samples")
}

pub fn sample(name: &str) -> String {
    let path = samples_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read sample {name}: {e}"))
}

/// Every sample with its language.
pub fn all_samples() -> Vec<(&'static str, Language)> {
    vec![
        ("orders.cs", Language::CSharp),
        ("legacy.cs", Language::CSharp),
        ("Program.cs", Language::CSharp),
        ("service.ts", Language::TypeScript),
        ("component.tsx", Language::Tsx),
        ("script.js", Language::JavaScript),
        ("view.jsx", Language::Jsx),
        ("service.py", Language::Python),
        ("orders.rs", Language::Rust),
    ]
}

pub fn read(language: Language, text: &str) -> Outline {
    outline(language, text, &Limits::default(), None)
}

pub fn find<'a>(o: &'a Outline, qualified: &str) -> &'a Symbol {
    o.symbols
        .iter()
        .find(|s| s.qualified_name == qualified)
        .unwrap_or_else(|| {
            let names: Vec<&str> = o
                .symbols
                .iter()
                .map(|s| s.qualified_name.as_str())
                .collect();
            panic!("no symbol {qualified}; there are {names:?}")
        })
}

pub fn index_of(o: &Outline, qualified: &str) -> u32 {
    o.symbols
        .iter()
        .position(|s| s.qualified_name == qualified)
        .unwrap_or_else(|| panic!("no symbol {qualified}")) as u32
}

/// Lines as the engine splits them: at `\n`, a `\r` before it goes with it, a lone `\r` is not a break, and the final
/// empty piece after a trailing line feed is not a line. A leading BOM is not text.
pub fn engine_lines(text: &str) -> Vec<&str> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut lines = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices('\n') {
        let end = if at > start && text.as_bytes()[at - 1] == b'\r' {
            at - 1
        } else {
            at
        };
        lines.push(&text[start..end]);
        start = at + 1;
    }
    lines.push(&text[start..]);
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// The outline as text a person can check against the file.
pub fn render(o: &Outline) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "complete: {}  why: {:?}  errors: {}  lines: {}",
        o.complete, o.why, o.errors, o.lines
    );
    for i in &o.imports {
        let _ = writeln!(s, "import {i}");
    }
    for (n, sym) in o.symbols.iter().enumerate() {
        let parent = sym.parent.map_or(String::from("-"), |p| p.to_string());
        let body = sym
            .body_first_line
            .map_or(String::from("-"), |b| b.to_string());
        let _ = writeln!(
            s,
            "#{n} {} {}  parent {parent}  lines {}-{}  body {body}",
            sym.kind.name(),
            sym.name,
            sym.first_line,
            sym.last_line
        );
        let _ = writeln!(s, "    qualified: {}", sym.qualified_name);
        let _ = writeln!(s, "    signature: {}", sym.signature);
        if !sym.modifiers.is_empty() {
            let _ = writeln!(s, "    modifiers: {}", sym.modifiers.join(" "));
        }
        if !sym.bases.is_empty() {
            let _ = writeln!(s, "    bases: {}", sym.bases.join(" | "));
        }
        for a in &sym.attributes {
            let _ = writeln!(s, "    attribute: {a}");
        }
        for (k, line) in sym.doc.lines().enumerate() {
            let _ = writeln!(s, "    {}{line}", if k == 0 { "doc: " } else { "     " });
        }
    }
    s
}

/// A small generator, xorshift64*, from a fixed seed.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `n` (`n` above 0).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
