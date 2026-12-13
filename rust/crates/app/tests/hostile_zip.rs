//! The parent's look at a zip's central directory (`docworker::need_of`) keeps nothing per entry: a hostile directory
//! costs this process a few KB, whatever it declares. One test in this file, so no other thread moves the footprint.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: a failure is the report

use std::io::{Seek, SeekFrom, Write};

use app::docworker::{self, MEMORY_CAP};

/// A directory entry with no data behind it: a header and a name.
fn entry(out: &mut impl Write, name: &[u8]) -> u32 {
    let mut header = [0u8; 46];
    header[..4].copy_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
    header[28..30].copy_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
    out.write_all(&header).unwrap();
    out.write_all(name).unwrap();
    u32::try_from(46 + name.len()).unwrap()
}

/// Three million entries behind a full (zip64) count, then a fake end record as the real one's comment: the shape that
/// made the zip crate keep 266 bytes for each entry. `entries` is smaller here; the shape is the same.
fn many_entries(entries: u32) -> std::fs::File {
    let mut file = tempfile::tempfile().unwrap();
    let mut out = std::io::BufWriter::new(&mut file);
    let mut size = 0u64;
    for i in 0..entries {
        size += u64::from(entry(&mut out, format!("{i:08x}").as_bytes()));
    }
    let mut fake = vec![0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0, 1, 0, 1, 0];
    fake.extend_from_slice(&46u32.to_le_bytes());
    fake.extend_from_slice(&0x7FFF_FFF0u32.to_le_bytes());
    fake.extend_from_slice(&[0, 0]);
    out.write_all(&[0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF])
        .unwrap();
    out.write_all(&u32::try_from(size).unwrap().to_le_bytes())
        .unwrap();
    out.write_all(&[0xFF; 4]).unwrap();
    out.write_all(&u16::try_from(fake.len()).unwrap().to_le_bytes())
        .unwrap();
    out.write_all(&fake).unwrap();
    out.flush().unwrap();
    drop(out);
    file
}

/// Entries with names of 20 KB each, and an honest end record.
fn long_names(entries: u16, length: usize) -> std::fs::File {
    let mut file = tempfile::tempfile().unwrap();
    let mut out = std::io::BufWriter::new(&mut file);
    let mut size = 0u32;
    for i in 0..entries {
        let mut name = format!("{i:08x}").into_bytes();
        name.resize(length, b'a');
        size += entry(&mut out, &name);
    }
    out.write_all(&[0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0])
        .unwrap();
    out.write_all(&entries.to_le_bytes()).unwrap();
    out.write_all(&entries.to_le_bytes()).unwrap();
    out.write_all(&size.to_le_bytes()).unwrap();
    out.write_all(&[0; 6]).unwrap();
    out.flush().unwrap();
    drop(out);
    file
}

/// This process's footprint after `look` has run, minus before it: what the look kept.
fn grew_by(file: &std::fs::File) -> (u64, u64) {
    let before = governor::footprint_of(std::process::id()).unwrap();
    let need = docworker::need_of("docx", file);
    let after = governor::footprint_of(std::process::id()).unwrap();
    (need, after.saturating_sub(before))
}

#[test]
fn a_hostile_directory_costs_the_parent_a_few_kilobytes_and_is_assumed_to_need_the_most() {
    // At 266 bytes an entry the zip crate would keep 80 MB for the first and 40 MB for the second.
    let bound = 8 << 20;
    let many = many_entries(300_000);
    let (need, grew) = grew_by(&many);
    assert_eq!(need, MEMORY_CAP);
    assert!(grew < bound, "300,000 entries: grew by {grew} bytes");
    let long = long_names(2_000, 20_000);
    assert!(long.metadata().unwrap().len() > 40_000_000);
    let (need, grew) = grew_by(&long);
    // Its names are not text parts and its record is honest: nothing is declared, so the need is the least.
    assert!(need < MEMORY_CAP, "{need}");
    assert!(grew < bound, "2,000 names of 20 KB: grew by {grew} bytes");
    // The look leaves the file at its start.
    let mut at = &long;
    assert_eq!(at.stream_position().unwrap(), 0);
    let _ = at.seek(SeekFrom::Start(0));
}
