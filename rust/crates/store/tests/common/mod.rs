//! Helpers for the store's tests: synthetic contents whose vectors can be worked out from their text, and the
//! consistency check every test ends with.
#![allow(dead_code)]

use half::f16;
use std::path::Path;
use store::{
    Batch, Config, ContentKey, DIM, FileOutcome, FileSeen, NewContent, NewStretch, Outcome, Reader,
    Snapshot, Writer,
};

pub const FINGERPRINT: &str = "test-model/vectors1/cutter1";

pub fn config() -> Config {
    Config {
        fingerprint: FINGERPRINT.to_owned(),
        home: Some("/Users/test".to_owned()),
    }
}

pub fn open_writer(dir: &Path) -> Writer {
    Writer::open(dir, config()).expect("open writer").0
}

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A unit vector worked out from the text alone: what a stretch's vector has to be, wherever it ended up.
pub fn vector_for(text: &str) -> Vec<f32> {
    let mut rng = Rng(fnv(text.as_bytes()) | 1);
    let mut v: Vec<f32> = (0..DIM)
        .map(|_| (rng.next() >> 40) as f32 / (1u64 << 23) as f32 - 1.0)
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut v {
        *x /= norm;
    }
    v
}

pub fn key(n: u64) -> ContentKey {
    let mut hash = [0u8; 32];
    for (i, chunk) in hash.chunks_mut(8).enumerate() {
        chunk.copy_from_slice(&fnv(format!("content {n} part {i}").as_bytes()).to_le_bytes());
    }
    ContentKey {
        hash,
        variant: "code".to_owned(),
    }
}

pub fn text_of(n: u64, ordinal: usize) -> String {
    format!(
        "content{n} stretch{ordinal} fn handler_{n}_{ordinal}() {{ // the quick brown fox number {} }}",
        n % 7
    )
}

/// A content of `stretches` stretches (the last one without a vector), each text carrying its own number.
pub fn content(n: u64, stretches: usize) -> NewContent {
    NewContent {
        key: key(n),
        title: Some(format!("src/file{n}.rs")),
        stretches: (0..stretches)
            .map(|i| {
                let text = text_of(n, i);
                NewStretch {
                    owed: false,
                    first_line: (i * 10 + 1) as u32,
                    last_line: (i * 10 + 10) as u32,
                    vector: if i + 1 == stretches && stretches > 1 {
                        None
                    } else {
                        Some(vector_for(&text))
                    },
                    text,
                }
            })
            .collect(),
    }
}

pub fn seen(path: &str, mtime: i64) -> FileSeen {
    FileSeen {
        path: path.to_owned(),
        root: "/Users/test/src".to_owned(),
        size: 100,
        mtime_ns: mtime,
        device: 1,
        inode: fnv(path.as_bytes()) >> 1,
        kind: "code".to_owned(),
    }
}

pub fn outcome(path: &str, n: u64) -> FileOutcome {
    FileOutcome {
        path: path.to_owned(),
        outcome: Outcome::Content(key(n)),
    }
}

/// Sees the files, then commits the contents with files pointing at them.
pub fn add(w: &mut Writer, files: &[(&str, u64)], contents: &[(u64, usize)]) {
    let seen_files: Vec<FileSeen> = files.iter().map(|(p, _)| seen(p, 1)).collect();
    w.see_files(&seen_files).expect("see");
    let batch = Batch {
        contents: contents.iter().map(|&(n, k)| content(n, k)).collect(),
        files: files.iter().map(|(p, n)| outcome(p, *n)).collect(),
    };
    w.commit(&batch).expect("commit");
}

/// What a consistent index looks like, checked from outside: SQLite says it is whole, every stretch's vector is the
/// one worked out from its text, the rows are used once, nothing counts wrong. Returns how many stretches were checked.
pub fn verify(dir: &Path) -> usize {
    let mut reader = Reader::open(dir, FINGERPRINT).expect("open reader");
    assert_eq!(reader.integrity_check().expect("check"), vec!["ok"]);
    let snap = reader.snapshot().expect("snapshot");
    verify_snapshot(&snap)
}

pub fn verify_snapshot(snap: &Snapshot<'_>) -> usize {
    let counts = snap.counts().expect("counts");
    let map = snap.vectors();
    assert_eq!(counts.rows as usize, map.rows());
    assert_eq!(
        snap.keyword_rows().expect("keyword rows"),
        counts.stretches + counts.files.iter().map(|(_, _, n)| n).sum::<u64>(),
        "one keyword row per stretch and per file"
    );
    let mut used = vec![false; map.rows()];
    let (mut after, mut checked) = (0, 0);
    loop {
        let ids = snap.stretch_ids(after, 500).expect("ids");
        let Some(&last) = ids.last() else { break };
        for id in ids {
            let s = snap.stretch(id).expect("stretch").expect("exists");
            if let Some(row) = s.vec_row {
                let row = row as usize;
                assert!(row < map.rows(), "row {row} of {}", map.rows());
                assert!(!used[row], "row {row} used twice");
                assert!(
                    map.is_live(row) || counts.orphans > 0,
                    "row {row} is dead and used"
                );
                used[row] = true;
                let expected: Vec<f16> = vector_for(&s.text)
                    .iter()
                    .map(|&x| f16::from_f32(x))
                    .collect();
                assert_eq!(
                    map.row(row).expect("row"),
                    &expected[..],
                    "stretch {id} ({}) has another stretch's vector",
                    s.text
                );
                assert_eq!(snap.stretch_of_row(row).expect("lookup"), Some(id));
            }
            checked += 1;
        }
        after = last;
    }
    assert_eq!(checked as u64, counts.stretches);
    assert_eq!(
        used.iter().filter(|&&u| u).count() as u64,
        counts.rows - counts.dead_rows,
        "rows of the vector file are either a stretch's or dead"
    );
    checked
}
