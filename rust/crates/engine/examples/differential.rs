//! The differential test against the live Swift engine (DECISIONS #8, "C").
//!
//! ```text
//! cargo run --release -p engine --example differential -- gen <seed> <cases-file>
//! (cd .dev/difftest && swift run difftest <cases-file> > <swift-answers>)
//! cargo run --release -p engine --example differential -- compare <cases-file> <swift-answers>
//! ```
//!
//! `gen` writes about 2,000 texts made from a seed (ASCII code, CRLF, CR, emoji, Italian, Arabic, Bengali, combining
//! marks, odd spaces, long lines) and the calls to make on them. Both programs answer every call with the same encoding
//! (strings are hex of their UTF-8, doubles are hex of their bits); `compare` runs the Rust side and lists where they
//! differ, with the shortest input of each kind of call first.

use engine::{cut, kinds, lookup, query, swift, text};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0))
        .collect()
}

fn s(x: &str) -> String {
    hex(x.as_bytes())
}
fn string(x: &str) -> String {
    String::from_utf8_lossy(&unhex(x)).into_owned()
}
fn list(x: &str) -> Vec<String> {
    if x.is_empty() {
        Vec::new()
    } else {
        x.split(',').map(string).collect()
    }
}
fn l(items: Vec<String>) -> String {
    format!("[{}]", items.join(","))
}
fn opt<T>(x: Option<T>, f: impl FnOnce(T) -> String) -> String {
    x.map_or_else(|| "nil".to_owned(), f)
}
fn err(e: &cut::ExtractError) -> String {
    format!("err:{}", s(&e.to_string()))
}
fn piece(p: &cut::Piece) -> String {
    l(vec![s(&p.text), p.first.to_string(), p.last.to_string()])
}
fn utf16(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

/// What Swift's harness prints for one call, from the Rust port.
fn run(function: &str, a: &[&str]) -> String {
    let int = |i: usize| a[i].parse::<usize>().unwrap_or(0);
    match function {
        "decode" => match cut::decode(&unhex(a[0])) {
            Ok(text) => s(&text),
            Err(e) => err(&e),
        },
        "check" => match cut::check(&string(a[0]), a[1] == "1") {
            Ok(()) => "ok".into(),
            Err(e) => err(&e),
        },
        "lineCount" => cut::line_count(&string(a[0])).to_string(),
        "lines" => l(cut::lines(&string(a[0]), int(1))
            .iter()
            .map(piece)
            .collect()),
        "summary" => s(&cut::summary(&string(a[0]))),
        "cells" => l(cut::cells(&list(a[0]), int(1)).iter().map(piece).collect()),
        "notebookCells" => match cut::notebook_cells(&unhex(a[0])) {
            Ok(cells) => l(cells.iter().map(|c| s(c)).collect()),
            Err(e) => err(&e),
        },
        "language" => s(&cut::language_of(&string(a[0]))),
        "paths" => {
            let p = string(a[0]);
            use engine::swift::path;
            l(vec![
                s(path::last_component(&p)),
                s(&path::deleting_last_component(&p)),
                l(path::components(&p).into_iter().map(s).collect()),
                s(path::extension(&p)),
            ])
        }
        "identifier" => opt(lookup::identifier(&string(a[0])), |w| {
            l(w.iter().map(|x| s(x)).collect())
        }),
        "definition" => opt(
            lookup::definition(&string(a[0]), &string(a[1]), int(2)),
            |(line, strength)| l(vec![line.to_string(), strength.to_string()]),
        ),
        "firstLine" => opt(
            lookup::first_line(&list(a[0]), &string(a[1]), int(2)),
            |n| n.to_string(),
        ),
        "definesSomething" => lookup::defines_something(&string(a[0])).to_string(),
        "normalized" => s(&text::normalized(&string(a[0]))),
        "inflects" => text::inflects(&string(a[0])).to_string(),
        "hasWords" => text::has_words(&string(a[0])).to_string(),
        "hasProse" => text::has_prose(&string(a[0])).to_string(),
        "matches" => {
            let t = string(a[1]);
            l(text::matches(&string(a[0]), &t)
                .into_iter()
                .map(|(from, to)| {
                    l(vec![
                        format!("{}-{}", utf16(&t, from), utf16(&t, to)),
                        s(&t[from..to]),
                    ])
                })
                .collect())
        }
        "snippet" => opt(text::snippet(&string(a[0]), &list(a[1]), int(2)), |x| s(&x)),
        "pageTextProblem" => opt(text::PageTextProblem::check(&string(a[0])), |p| {
            match p {
                text::PageTextProblem::GlyphOrder => "glyphOrder",
                text::PageTextProblem::LostLetters => "lostLetters",
            }
            .to_owned()
        }),
        "landmark" => opt(text::landmark_find(int(0), &list(a[1]), &list(a[2])), |x| {
            s(&x)
        }),
        "terms" => l(query::terms(&string(a[0])).iter().map(|x| s(x)).collect()),
        "patterns" => l(query::patterns(&list(a[0]), a[1] == "1")
            .iter()
            .map(|x| s(x))
            .collect()),
        "ftsQuery" => opt(query::fts_query(&string(a[0]), a[1] == "1"), |x| s(&x)),
        "isLookup" => query::is_lookup(&list(a[0])).to_string(),
        "kindHints" => {
            let mut kinds: Vec<String> = query::kind_hints(&string(a[0]))
                .iter()
                .map(|k| s(k.as_str()))
                .collect();
            kinds.sort();
            l(kinds)
        }
        "codeQuery" => opt(query::code_query::text_of(&string(a[0])), |x| s(&x)),
        "prompts" => {
            let t = string(a[0]);
            let title = (a[1] != "-").then(|| string(a[1]));
            l(vec![
                s(&query::prompts::query(&t)),
                s(&query::prompts::code_query(&t)),
                s(&query::prompts::document(title.as_deref(), &t)),
            ])
        }
        "meaning" => {
            let scores: Vec<f32> = if a[0].is_empty() {
                vec![]
            } else {
                a[0].split(',')
                    .map(|x| f32::from_bits(u32::from_str_radix(x, 16).unwrap_or(0)))
                    .collect()
            };
            let mods: Vec<query::Modality> = if a[1].is_empty() {
                vec![]
            } else {
                a[1].split(',')
                    .map(|x| query::Modality::ALL[x.parse::<usize>().unwrap_or(0)])
                    .collect()
            };
            let sets: Option<Vec<bool>> =
                (a[2] != "-").then(|| a[2].split(',').map(|x| x == "1").collect());
            let means = query::modality_means(&scores, &mods, sets.as_deref());
            let z = query::meaning(&scores, &mods, sets.as_deref());
            l(vec![
                l(means.iter().map(|m| format!("{:x}", m.to_bits())).collect()),
                l(z.iter().map(|m| format!("{:x}", m.to_bits())).collect()),
            ])
        }
        "strongCount" => {
            let scores: Vec<f64> = if a[0].is_empty() {
                vec![]
            } else {
                a[0].split(',')
                    .map(|x| f64::from_bits(u64::from_str_radix(x, 16).unwrap_or(0)))
                    .collect()
            };
            query::strong_count(&scores, query::STRONG_RATIO).to_string()
        }
        "classifyCode" => {
            let excluded = list(a[1]);
            let excluded: Vec<&str> = excluded.iter().map(String::as_str).collect();
            classification(kinds::classify_code(&string(a[0]), &excluded, || false))
        }
        "isSecret" => kinds::is_secret(&string(a[0])).to_string(),
        "skipReason" => opt(
            kinds::skip_reason_by_name(swift::path::last_component(&string(a[0]))),
            s,
        ),
        "codeSkipName" => opt(kinds::code_skip_reason_by_name(&string(a[0])), s),
        "classifyMain" => {
            let excluded = list(a[2]);
            let excluded: Vec<&str> = excluded.iter().map(String::as_str).collect();
            classification(kinds::classify(
                &string(a[0]),
                &excluded,
                a[1] == "1",
                || false,
            ))
        }
        other => format!("unknown:{other}"),
    }
}

fn classification(c: kinds::Classification) -> String {
    match c {
        kinds::Classification::Index(k) => format!("index:{}", k.as_str()),
        kinds::Classification::Skip(why) => format!("skip:{why}"),
        kinds::Classification::Ignore => "ignore".to_owned(),
    }
}

// MARK: the cases

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const CODE_LINES: &[&str] = &[
    "def retry_with_backoff(attempts=5):",
    "    return retry_with_backoff(f)",
    "import os",
    "from x import y",
    "# a comment about retrying",
    "// header",
    "/* block */",
    " * doc line",
    "class Foo:",
    "func a() {",
    "}",
    "})",
    "end",
    "fi",
    "done",
    "#endif",
    "#include <stdio.h>",
    "    let total = items.reduce(0, +)",
    "static void gguf_init_from_reader(const struct r & gr) {",
    "struct gguf_context * result = gguf_init_from_reader(gr, params);",
    "GGML_API void quantize_row_q8_0_ref(const float * x, block_q8_0 * y, int64_t k);",
    "@implementation SUStandardVersionComparator",
    "- (void)foo:(int)x {",
    "func (s *Server) Name() string {",
    "export async function refreshAccessToken() {",
    "  token = await refreshAccessToken();",
    "const A = 1;",
    "pub fn parse(s: &str) -> Result<()> {",
    "    x = retryWithBackoff(1)",
    "\t\tindented with tabs",
    "   ",
    "",
    "",
    "\"\"\"docstring about retry\"\"\"",
    "package main",
    "using System;",
    "-- sql comment",
    "end;",
    "@end",
];

const UNICODE_LINES: &[&str] = &[
    "perché città è così già più",
    "الْمَكْتَبَةَ تُغْلَقُ في الساعة الثامنة",
    "إلى الأردن مدرسة الأطفال",
    "কুমির ছবি ক্ষ র\u{200D}্যাব বাড়ি ভাড়ার চুক্তিপত্র",
    "e\u{301}\u{301} café cafe\u{301} Å Å",
    "👩‍👩‍👧 😀 🇺🇸🇬🇧 family",
    "\u{A0}nbsp\u{2003}em\u{3000}ideographic\u{85}nel",
    "ﬁne ﬂow ＡＢＣ ½ ² ⅷ 一二三",
    "Σίσυφος ΑΣ ΑΣ.",
    "İstanbul ǅ ß straße STRASSE ſ \u{212A}elvin",
    "\u{200B}zero width\u{200B}space",
    "tab\there\tand\u{0B}vt\u{0C}ff",
    "\u{FEFF}bom inside",
    "def función_ñandú(naïve):",
    "// \u{0600}\u{627} prepend",
    "end\u{37E}",
    "}\u{301}",
    "x\u{301}",
    "한글 ᄀᆞ 漢字",
    "\u{301}leading combining",
    "\r",
];

fn make_line(rng: &mut Rng) -> String {
    let roll = rng.below(100);
    if roll < 55 {
        (*rng.pick(CODE_LINES)).to_owned()
    } else if roll < 85 {
        (*rng.pick(UNICODE_LINES)).to_owned()
    } else if roll < 86 {
        let n = [40, 100, 300, 1700, 1800, 1801, 3500, 4000, 4001, 5000][rng.below(10)];
        let unit = rng.pick(&["x", "é", "x ", "e\u{301}", "👩‍👩‍👧", "ক্ষ", "ab\r"]);
        unit.repeat(if unit.len() > 2 { n / 8 } else { n })
    } else {
        let n = 1 + rng.below(6);
        (0..n)
            .map(|_| rng.pick(CODE_LINES).trim().to_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn make_text(rng: &mut Rng) -> String {
    let lines = match rng.below(10) {
        0 => 0,
        1 => 1,
        2..=7 => 2 + rng.below(30),
        _ => 40 + rng.below(80),
    };
    let separator = match rng.below(100) {
        0..=59 => "\n",
        60..=79 => "\r\n",
        80..=84 => "\r",
        _ => "mixed",
    };
    let mut text = String::new();
    if rng.chance(8) {
        text.push_str(rng.pick(&[
            "// Code generated by protoc. DO NOT EDIT.\n",
            "# @generated by tool\n",
            "/* Autogenerated by x */\n",
            "# Generated by the protocol buffer compiler.  DO NOT EDIT!\n",
        ]));
    }
    for index in 0..lines {
        if index > 0 {
            text.push_str(match separator {
                "mixed" => rng.pick(&["\n", "\r\n", "\r", "\n", "\n"]),
                other => other,
            });
        }
        let line = make_line(rng);
        if rng.chance(3) {
            text.push_str("KEY = \"-----BEGIN RSA PRIVATE KEY-----\"");
        }
        text.push_str(&line);
    }
    if lines > 0 && rng.chance(70) {
        text.push_str(match separator {
            "mixed" => "\n",
            other => other,
        });
    }
    text
}

fn short_tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty() && t.len() < 40)
        .take(60)
        .collect()
}

fn make_cases(seed: u64) -> Vec<String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut cases: Vec<String> = Vec::new();
    let add = |cases: &mut Vec<String>, function: &str, args: &[String]| {
        cases.push(format!("{function}\t{}", args.join("\t")));
    };
    let identifiers = [
        "quantize_row_q8_0_ref",
        "refreshAccessToken",
        "DuplicateFinder",
        "os.path.join",
        "llama_sampler_top_k_impl()",
        "retry",
        "Renamer",
        "retry with backoff",
        "a::b->c#d",
        "$x_1",
        "a_b\u{301}",
        "a_b()\u{301}",
        "()",
        "",
        "  x_y \n",
        "ABC",
        "aB",
        "a1",
        "x.",
        "1a_b",
        "a_b\r\n",
        "_",
        "$",
        "foo bar_baz",
        "retry_with_backoff",
        "isMPEGTransportStream",
        "SUStandardVersionComparator",
        "Name",
        "gguf_init_from_reader",
        "retryWithBackoff",
        "K7Q2LM",
    ];
    for _ in 0..2000 {
        let text = make_text(&mut rng);
        let t = s(&text);
        add(&mut cases, "check", &[t.clone(), "1".into()]);
        add(&mut cases, "check", &[t.clone(), "0".into()]);
        add(&mut cases, "lineCount", std::slice::from_ref(&t));
        for size in [1800, 120 + rng.below(900), 10 + rng.below(60)] {
            add(&mut cases, "lines", &[t.clone(), size.to_string()]);
        }
        add(&mut cases, "summary", std::slice::from_ref(&t));
        add(&mut cases, "hasWords", std::slice::from_ref(&t));
        add(&mut cases, "hasProse", std::slice::from_ref(&t));
        add(&mut cases, "pageTextProblem", std::slice::from_ref(&t));
        // The same text as bytes a file could hold.
        let mut bytes = text.clone().into_bytes();
        match rng.below(12) {
            0 => bytes.splice(0..0, [0xEF, 0xBB, 0xBF]).for_each(drop),
            1 => {
                bytes = text
                    .chars()
                    .map(|c| {
                        if (c as u32) < 256 {
                            c as u32 as u8
                        } else {
                            b'?'
                        }
                    })
                    .collect()
            }
            2 => bytes.push(0xFF),
            3 if !bytes.is_empty() => {
                let at = rng.below(bytes.len());
                bytes[at] = 0;
            }
            4 => bytes
                .splice(0..0, [0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF])
                .for_each(drop),
            _ => {}
        }
        add(&mut cases, "decode", &[hex(&bytes)]);
        // Notes the size of a few lines, for the functions that read words.
        let small: String = swift::split_lines(&text)
            .into_iter()
            .take(8)
            .collect::<Vec<_>>()
            .join("\n");
        let tokens = short_tokens(&small);
        let words: Vec<String> = (0..1 + rng.below(3))
            .map(|_| {
                (*rng.pick(
                    &tokens
                        .clone()
                        .into_iter()
                        .chain(["retry", "ab", "x"])
                        .collect::<Vec<_>>(),
                ))
                .to_owned()
            })
            .collect();
        let hexwords = words.iter().map(|w| s(w)).collect::<Vec<_>>().join(",");
        add(&mut cases, "normalized", &[s(&small)]);
        add(
            &mut cases,
            "firstLine",
            &[hexwords.clone(), s(&small), "7".into()],
        );
        for w in words.iter().take(2) {
            add(&mut cases, "definition", &[s(w), s(&small), "10".into()]);
            add(&mut cases, "matches", &[s(w), s(&small)]);
        }
        add(
            &mut cases,
            "snippet",
            &[s(&small), hexwords.clone(), "12".into()],
        );
        add(
            &mut cases,
            "snippet",
            &[s(&small), hexwords.clone(), (3 + rng.below(8)).to_string()],
        );
        add(
            &mut cases,
            "landmark",
            &["2".into(), format!("{},{}", s(&small), s(&small)), hexwords],
        );
        add(&mut cases, "terms", &[s(&small)]);
        add(&mut cases, "kindHints", &[s(&small)]);
        add(
            &mut cases,
            "ftsQuery",
            &[s(&small), rng.below(2).to_string()],
        );
        add(&mut cases, "codeQuery", &[s(&small)]);
        add(
            &mut cases,
            "prompts",
            &[
                s(&small),
                if rng.chance(30) {
                    "-".into()
                } else {
                    s(rng.pick(&["", "a/b.py", "é"]))
                },
            ],
        );
        // Cells: pieces of the text.
        let cells: Vec<String> = swift::split_lines(&text)
            .chunks(1 + rng.below(6))
            .take(30)
            .map(|c| c.join("\n"))
            .collect();
        add(
            &mut cases,
            "cells",
            &[
                cells.iter().map(|c| s(c)).collect::<Vec<_>>().join(","),
                [1800, 300, 60][rng.below(3)].to_string(),
            ],
        );
    }
    // Names, queries and paths.
    for q in identifiers {
        add(&mut cases, "identifier", &[s(q)]);
        add(&mut cases, "terms", &[s(q)]);
        add(&mut cases, "codeQuery", &[s(q)]);
    }
    for q in UNICODE_LINES.iter().chain(CODE_LINES) {
        add(&mut cases, "identifier", &[s(q)]);
        add(&mut cases, "terms", &[s(q)]);
        add(&mut cases, "inflects", &[s(q)]);
        add(&mut cases, "normalized", &[s(q)]);
        for flag in ["0", "1"] {
            add(&mut cases, "ftsQuery", &[s(q), flag.into()]);
        }
    }
    for q in [
        "code:",
        "  Code:useDebounce",
        "code: retry with backoff",
        "code review notes",
        "the code: 1234",
        "CODE:x",
        "co\u{301}de:x",
        "code:\u{301}x",
        "\u{A0}code:x",
        "\u{212A}ode:x",
        "code:\n x \n",
    ] {
        add(&mut cases, "codeQuery", &[s(q)]);
    }
    let phrases = [
        "the screenshot of my payment error",
        "a screenshot",
        "জেব্রার ভিডিওতে",
        "صورة حمار وحشي",
        "video of cat",
        "photos pictures images",
        "ভিডিও",
        "ভিডিওর ছবিতে",
        "k7q2lm trx50",
        "4815162342",
        "inv 2041",
        "417",
        "ﬁle ＡＢＣ",
        "Café cafe\u{301} CAFÉ",
        "x y zz",
        "pdf PDF Pdfs papers",
        "مدرسة الأطفال",
        "কুমির",
        "মা",
        "audio song podcast",
        "note notes document documents",
    ];
    for q in phrases {
        add(&mut cases, "terms", &[s(q)]);
        add(&mut cases, "kindHints", &[s(q)]);
        add(&mut cases, "ftsQuery", &[s(q), "0".into()]);
        add(&mut cases, "ftsQuery", &[s(q), "1".into()]);
        let terms = query::terms(q);
        add(
            &mut cases,
            "isLookup",
            &[terms.iter().map(|t| s(t)).collect::<Vec<_>>().join(",")],
        );
        add(
            &mut cases,
            "patterns",
            &[
                terms.iter().map(|t| s(t)).collect::<Vec<_>>().join(","),
                "1".into(),
            ],
        );
    }
    for _ in 0..300 {
        let words: Vec<String> = (0..rng.below(4))
            .map(|_| {
                let n = 1 + rng.below(12);
                (0..n)
                    .map(|_| *rng.pick(&["a", "b", "1", "7", "x", "é", "٣", "一", "²", "_", "k"]))
                    .collect::<String>()
            })
            .collect();
        add(
            &mut cases,
            "isLookup",
            &[words.iter().map(|w| s(w)).collect::<Vec<_>>().join(",")],
        );
    }
    // Names of files and folders.
    let stems = [
        "a",
        "retry",
        "README",
        "LICENSE",
        "license",
        "Dockerfile",
        "Dockerfile.dev",
        "Makefile",
        "id_rsa",
        ".env",
        ".envrc",
        "secret",
        "credentials",
        "app",
        "x.min",
        "bundle.min",
        "notice",
        "COPYING",
        "K",
        "é",
        "ǅ",
        ".",
        "..",
        "...",
        "....",
        " ",
        "a b",
        "node_modules",
        "vendor",
        "build",
        "src",
        "Exports.noindex",
    ];
    let exts = [
        "",
        ".py",
        ".PY",
        ".ts",
        ".mts",
        ".tsx",
        ".js",
        ".min.js",
        ".min.css",
        ".md",
        ".ipynb",
        ".json",
        ".pem",
        ".key",
        ".csv",
        ".lock",
        ".jpg",
        ".png",
        ".pdf",
        ".mp4",
        ".m4p",
        ".txt",
        ".yaml",
        ".\u{212A}",
        ".p\u{79}",
        ".",
        "..",
        ". ",
        ".a b",
        ".\u{A0}x",
        ".\t",
        ".é",
        ".swift",
        ".h",
        ".s",
        ".typ",
        ".docx",
        ".mp3",
        ".m2ts",
        ".cmake",
        ".ino",
    ];
    for _ in 0..600 {
        let name = format!("{}{}", rng.pick(&stems), rng.pick(&exts));
        let name = if rng.chance(10) {
            format!("{name}\u{301}")
        } else {
            name
        };
        let excluded = if rng.chance(20) {
            s(rng.pick(&["py", "ts", "md", "pdf"]))
        } else {
            String::new()
        };
        add(&mut cases, "classifyCode", &[s(&name), excluded.clone()]);
        add(
            &mut cases,
            "classifyMain",
            &[s(&name), rng.below(2).to_string(), excluded],
        );
        add(&mut cases, "isSecret", &[s(&name)]);
        add(&mut cases, "language", &[s(&format!("/p/{name}"))]);
        add(&mut cases, "codeSkipName", &[s(&name)]);
        add(&mut cases, "skipReason", &[s(&name)]);
        add(&mut cases, "paths", &[s(&format!("/p/{name}"))]);
        add(&mut cases, "paths", &[s(&name)]);
    }
    for _ in 0..800 {
        let n = rng.below(8);
        let path: String = (0..n)
            .map(|_| {
                *rng.pick(&[
                    ".", ".", "a", "b", " ", "é", "/", "/", "-", "\u{301}", "ab", "\t", "\u{A0}",
                    "py",
                ])
            })
            .collect();
        add(&mut cases, "paths", &[s(&path)]);
        add(&mut cases, "paths", &[s(&format!("/{path}"))]);
        add(&mut cases, "language", &[s(&format!("/d/{path}"))]);
    }
    for word in [
        "def",
        "let",
        "var",
        "const",
        "val",
        "func",
        "@interface",
        "function*",
        "end",
        "\u{37E}",
        "cla\u{73}s",
        "class\u{301}",
    ] {
        add(&mut cases, "definesSomething", &[s(word)]);
    }
    for _ in 0..200 {
        add(&mut cases, "inflects", &[s(&make_line(&mut rng))]);
        let q = make_line(&mut rng);
        add(&mut cases, "normalized", &[s(&q)]);
    }
    // Notebooks.
    let nb = [
        r##"{"cells":[{"cell_type":"markdown","source":["# T\n","x"]},{"cell_type":"code","source":"a = 1","outputs":[{"data":{"image/png":"AAAA"}}]},{"source":null},{"source":[]},{"source":[1,"a"]},{"input":"in"},{"source":"é","input":"no"}]}"##,
        r##"{"worksheets":[{"cells":[{"input":["a","b"]},{"source":"s"}]}]}"##,
        r##"{"cells":[1,{"source":"a"}],"worksheets":[{"cells":[{"input":"w"}]}]}"##,
        r##"{"cells":"no"}"##,
        r##"{"cells":[]}"##,
        r##"{}"##,
        r##"[1,2]"##,
        r##""str""##,
        r##"{"cells":[{"source":"a"}"##,
        r##""##,
        r##"{"cells":[{"source":["a\u0000b"]}]}"##,
        r##"{"cells":[{"source":"😀 é \r\n x"}]}"##,
        r##"{"worksheets":[{"cells":"x"}]}"##,
        r##"{"worksheets":[]}"##,
        r##"{"worksheets":[{"cells":[{"input":null,"source":"s"}]}]}"##,
        r##"{"cells":[{"source":3}]}"##,
        r##"{"cells":[{"source":{"a":1}}]}"##,
        r##"{"cells":[{"source":"a"}], "cells2": 1, "cells": [{"source":"dup"}]}"##,
    ];
    for json in nb {
        add(&mut cases, "notebookCells", &[s(json)]);
    }
    add(
        &mut cases,
        "notebookCells",
        &[hex(&[0xEF, 0xBB, 0xBF, b'{', b'}'])],
    );
    add(&mut cases, "notebookCells", &[hex(&[0xFF, b'{', b'}'])]);
    // Numbers.
    for _ in 0..300 {
        let n = rng.below(120);
        let mut scores = Vec::new();
        let mut mods = Vec::new();
        let mut sets = Vec::new();
        let base = 0.4 + (rng.below(400) as f32) / 1000.0;
        for _ in 0..n {
            scores.push(
                (base + (rng.below(300) as f32) / 1000.0 - rng.below(2) as f32 * 0.1).to_bits(),
            );
            mods.push(rng.below(4).to_string());
            sets.push(if rng.chance(85) { "1" } else { "0" });
        }
        let hex_scores = scores
            .iter()
            .map(|b| format!("{b:x}"))
            .collect::<Vec<_>>()
            .join(",");
        add(
            &mut cases,
            "meaning",
            &[hex_scores.clone(), mods.join(","), "-".into()],
        );
        add(
            &mut cases,
            "meaning",
            &[hex_scores, mods.join(","), sets.join(",")],
        );
        let values: Vec<f64> = (0..rng.below(8))
            .map(|_| (rng.below(1000) as f64) / 100.0 - 1.0)
            .collect();
        let mut sorted = values;
        sorted.sort_by(|a, b| b.total_cmp(a));
        add(
            &mut cases,
            "strongCount",
            &[sorted
                .iter()
                .map(|v| format!("{:x}", v.to_bits()))
                .collect::<Vec<_>>()
                .join(",")],
        );
    }
    cases
}

fn show(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().take(160) {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || (c as u32) > 0x2FF => {
                let _ = write!(out, "\\u{{{:X}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn describe(function: &str, args: &[&str]) -> String {
    let shown: Vec<String> = args
        .iter()
        .map(|a| {
            if a.len() > 1
                && a.bytes().all(|b| b.is_ascii_hexdigit() || b == b',')
                && a.len().is_multiple_of(2)
                && a.contains(|c: char| c.is_ascii_alphabetic() || c.is_ascii_digit())
            {
                let pieces: Vec<String> = a.split(',').map(|p| show(&string(p))).collect();
                format!("\"{}\"", pieces.join("\" , \""))
            } else {
                (*a).to_owned()
            }
        })
        .collect();
    format!("{function}({})", shown.join(", "))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("gen") if args.len() == 3 => {
            let seed = args[1].parse::<u64>().unwrap_or(1);
            let cases = make_cases(seed);
            if let Err(e) = std::fs::write(&args[2], cases.join("\n") + "\n") {
                eprintln!("cannot write {}: {e}", args[2]);
                std::process::exit(2);
            }
            println!("{} cases from seed {seed}", cases.len());
        }
        Some("compare") if args.len() == 3 => compare(&args[1], &args[2]),
        _ => {
            eprintln!("usage: differential gen <seed> <cases> | compare <cases> <swift-answers>");
            std::process::exit(2);
        }
    }
}

fn compare(cases_path: &str, answers_path: &str) {
    let (cases, answers) = match (
        std::fs::read_to_string(cases_path),
        std::fs::read_to_string(answers_path),
    ) {
        (Ok(c), Ok(a)) => (c, a),
        (c, a) => {
            eprintln!("cannot read the files: {:?} {:?}", c.err(), a.err());
            std::process::exit(2);
        }
    };
    let swift_answers: Vec<&str> = answers
        .lines()
        .map(|l| l.split_once('\t').map_or("", |p| p.1))
        .collect();
    let mut totals: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut worst: BTreeMap<String, (usize, String, String, String)> = BTreeMap::new();
    let mut compared = 0;
    for (index, line) in cases.lines().enumerate() {
        let mut parts = line.split('\t');
        let function = parts.next().unwrap_or("");
        let call: Vec<&str> = parts.collect();
        let mine = run(function, &call);
        let theirs = swift_answers.get(index).copied().unwrap_or("<missing>");
        let entry = totals.entry(function.to_owned()).or_insert((0, 0));
        entry.0 += 1;
        compared += 1;
        if mine != theirs {
            entry.1 += 1;
            let size = line.len();
            if worst.get(function).is_none_or(|w| size < w.0) {
                worst.insert(
                    function.to_owned(),
                    (size, describe(function, &call), mine, theirs.to_owned()),
                );
            }
        }
    }
    let mismatches: usize = totals.values().map(|t| t.1).sum();
    println!("compared {compared} calls, {mismatches} differ");
    for (function, (n, bad)) in &totals {
        println!("{function:18} {n:6} calls {bad:5} differ");
    }
    for (function, (_, input, mine, theirs)) in &worst {
        println!(
            "\n{function}: smallest differing input\n  {input}\n  rust : {}\n  swift: {}",
            decode_result(mine),
            decode_result(theirs)
        );
    }
}

/// A result with its hex strings shown as text.
fn decode_result(result: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if !run.is_empty() {
            if run.len().is_multiple_of(2) && run.len() > 2 {
                let _ = write!(out, "\"{}\"", show(&string(run)));
            } else {
                out.push_str(run);
            }
            run.clear();
        }
    };
    for c in result.chars() {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}
