//! Shared by the test files: keys, outlines made from a number, the samples of `outline`, and a check of a whole file.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use outline::{Incomplete, Kind, Language, Limits, Outline, Symbol, outline};
use std::path::{Path, PathBuf};
use symbols::{Config, ContentKey};

pub const VERSION: u32 = 7;

pub fn config() -> Config {
    Config {
        outline_version: VERSION,
    }
}

/// The key of "content number n". The number is in the hash, so a test can tell which content a row is.
pub fn key(n: u64) -> ContentKey {
    let mut hash = [0u8; 32];
    hash[..8].copy_from_slice(&n.to_le_bytes());
    hash[8] = 0xAB;
    ContentKey {
        hash,
        variant: "cs".into(),
    }
}

pub fn number_of(key: &ContentKey) -> u64 {
    u64::from_le_bytes(key.hash[..8].try_into().unwrap())
}

/// An outline made from a number: the same number always gives the same outline, and it has a word (`marker<n>`) that
/// only it has, in its names and its doc.
pub fn make_outline(n: u64) -> Outline {
    let count = 1 + (n % 6) as usize;
    let mut symbols = Vec::new();
    for i in 0..count {
        let top = i == 0;
        symbols.push(Symbol {
            kind: if top { Kind::Class } else { Kind::Method },
            name: if top {
                format!("Marker{n}Service")
            } else {
                format!("Run{i}")
            },
            qualified_name: if top {
                format!("Acme.Marker{n}Service")
            } else {
                format!("Acme.Marker{n}Service.Run{i}")
            },
            parent: if top { None } else { Some(0) },
            signature: format!("void Run{i}(int x{n})"),
            bases: if top { vec!["IMarker".into()] } else { vec![] },
            attributes: if i % 2 == 0 {
                vec![format!("Tag({n})")]
            } else {
                vec![]
            },
            modifiers: vec!["public".into()],
            doc: format!("Does the work of number marker{n} and step {i}."),
            first_line: if top { 1 } else { 10 * i as u32 },
            last_line: if top {
                10 * count as u32 + 5
            } else {
                10 * i as u32 + 8
            },
            body_first_line: if i % 3 == 0 {
                None
            } else {
                Some(10 * i as u32 + 1)
            },
        });
    }
    Outline {
        symbols,
        imports: vec![format!("System.N{n}"), String::new()],
        complete: true,
        why: None,
        errors: (n % 3) as u32,
        error_bytes: (n % 5) as u32,
        lines: 10 * count as u32 + 6,
    }
}

pub fn incomplete(why: Incomplete) -> Outline {
    Outline {
        why: Some(why),
        lines: 12,
        ..Outline::default()
    }
}

pub fn samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../outline/tests/samples")
}

/// The samples of `outline`, outlined, with the language they are read as.
pub fn samples() -> Vec<(String, Language, Outline)> {
    [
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
    .into_iter()
    .map(|(name, language)| {
        let text = std::fs::read_to_string(samples_dir().join(name)).unwrap();
        (
            name.to_owned(),
            language,
            outline(language, &text, &Limits::default(), None),
        )
    })
    .collect()
}

/// A sample's key: the hash is of its name (these are tests of this crate, not of hashing), the variant its extension.
pub fn sample_key(name: &str) -> ContentKey {
    let mut hash = [0u8; 32];
    for (i, b) in name.bytes().enumerate() {
        hash[i % 32] ^= b.wrapping_mul(31).wrapping_add(i as u8);
    }
    ContentKey {
        hash,
        variant: name.rsplit('.').next().unwrap().to_owned(),
    }
}

pub fn same_bytes(a: &Outline, b: &Outline) -> bool {
    serde_json::to_string(a).unwrap() == serde_json::to_string(b).unwrap()
}

/// Every key stored in a file, read raw (what the file holds, not what a reader would say).
pub fn stored_keys(dir: &Path) -> Vec<ContentKey> {
    let conn = rusqlite::Connection::open_with_flags(
        dir.join("symbols.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut stmt = conn
        .prepare("SELECT hash, variant FROM outlines WHERE version = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([VERSION], |r| {
        let hash: Vec<u8> = r.get(0)?;
        Ok(ContentKey {
            hash: hash.try_into().unwrap(),
            variant: r.get(1)?,
        })
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

/// A file that was killed, or is whole: it passes SQLite's own check, every symbol has its keyword row and the other way
/// round, every outline is equal to the one made from its number. Returns how many outlines it has.
pub fn verify_file(dir: &Path) -> usize {
    let conn = rusqlite::Connection::open_with_flags(
        dir.join("symbols.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        count("SELECT COUNT(*) FROM symbols"),
        count("SELECT COUNT(*) FROM symbol_fts"),
        "a symbol and its keyword row go in and out together"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM symbols s WHERE NOT EXISTS (SELECT 1 FROM outlines o WHERE o.id = s.outline)"
        ),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM symbols s WHERE s.id NOT IN (SELECT rowid FROM symbol_fts)"),
        0
    );
    drop(conn);
    let reader = symbols::Reader::open(dir, config()).unwrap();
    let keys = stored_keys(dir);
    for key in &keys {
        let n = number_of(key);
        let got = reader.get(key).unwrap().expect("a stored outline is there");
        assert!(
            same_bytes(&got, &make_outline(n)),
            "outline {n} came back different"
        );
    }
    assert_eq!(reader.stats().unwrap().outlines as usize, keys.len());
    keys.len()
}

/// A small generator, xorshift64*, from a seed.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
