//! Tests of the `.doc` reader. Files are made here, in memory, with `cfb` as a writer: a header with the fields the reader
//! uses, a piece table, and the pieces' text, so each test names what it puts in and what must come out.

use std::io::{Cursor, Write};

use crate::limits::Limits;
use crate::{DocError, text, text_with};

/// One piece of text: its bytes as the file holds them, and whether they are one byte a character (`fCompressed`).
struct Piece {
    bytes: Vec<u8>,
    compressed: bool,
}

/// Latin text, one byte a character.
fn latin(s: &str) -> Piece {
    Piece {
        bytes: s.chars().map(|c| c as u32 as u8).collect(),
        compressed: true,
    }
}

/// Raw bytes, one a character, for the Windows-1252 marks.
fn bytes(b: &[u8]) -> Piece {
    Piece {
        bytes: b.to_vec(),
        compressed: true,
    }
}

/// Text in UTF-16LE.
fn wide(s: &str) -> Piece {
    Piece {
        bytes: s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        compressed: false,
    }
}

fn units(units: &[u16]) -> Piece {
    Piece {
        bytes: units.iter().copied().flat_map(u16::to_le_bytes).collect(),
        compressed: false,
    }
}

/// What a test may change about the file it makes.
struct Doc {
    pieces: Vec<Piece>,
    flags: u16,
    n_fib: u16,
    ident: u16,
    /// `ccpText`, or the pieces' characters if none.
    ccp_text: Option<u32>,
    table_stream: &'static str,
    /// Bytes put in front of the piece table (property modifier groups).
    prcs: Vec<u8>,
    /// Lengths of the other parts of the text, as `(offset in the header, characters)`.
    parts: Vec<(usize, u32)>,
    /// The text of the pieces is laid out last piece first, so that reading in order jumps about.
    scatter: bool,
}

impl Doc {
    fn of(pieces: Vec<Piece>) -> Doc {
        Doc {
            pieces,
            flags: 0,
            n_fib: 0x00D9,
            ident: 0xA5EC,
            ccp_text: None,
            table_stream: "0Table",
            prcs: Vec::new(),
            parts: Vec::new(),
            scatter: false,
        }
    }

    fn build(&self) -> Vec<u8> {
        let mut text: Vec<u8> = Vec::new();
        let mut plc_positions = vec![0u32];
        let mut plc_pieces: Vec<u8> = Vec::new();
        let mut chars = 0u32;
        let text_at = 0x200u32;
        // Where each piece's bytes are in the stream: in order, or the last piece first.
        let mut offsets = vec![0u32; self.pieces.len()];
        let mut laid = 0u32;
        let order: Vec<usize> = if self.scatter {
            (0..self.pieces.len()).rev().collect()
        } else {
            (0..self.pieces.len()).collect()
        };
        for &i in &order {
            offsets[i] = text_at + laid;
            laid += self.pieces[i].bytes.len() as u32;
            text.extend(&self.pieces[i].bytes);
        }
        for (i, piece) in self.pieces.iter().enumerate() {
            let width = if piece.compressed { 1 } else { 2 };
            let fc = if piece.compressed {
                (offsets[i] * 2) | 0x4000_0000
            } else {
                offsets[i]
            };
            chars += (piece.bytes.len() / width) as u32;
            plc_positions.push(chars);
            plc_pieces.extend([0u8, 0]);
            plc_pieces.extend(fc.to_le_bytes());
            plc_pieces.extend([0u8, 0]);
        }
        let mut plc: Vec<u8> = plc_positions.iter().flat_map(|p| p.to_le_bytes()).collect();
        plc.extend(plc_pieces);
        let mut clx = self.prcs.clone();
        clx.push(2);
        clx.extend((plc.len() as u32).to_le_bytes());
        clx.extend(plc);

        let mut fib = vec![0u8; 0x200];
        let put16 = |fib: &mut Vec<u8>, at: usize, v: u16| {
            fib[at..at + 2].copy_from_slice(&v.to_le_bytes())
        };
        let put32 = |fib: &mut Vec<u8>, at: usize, v: u32| {
            fib[at..at + 4].copy_from_slice(&v.to_le_bytes())
        };
        put16(&mut fib, 0, self.ident);
        put16(&mut fib, 2, self.n_fib);
        let which = if self.table_stream == "1Table" {
            0x0200
        } else {
            0
        };
        put16(&mut fib, 0x0A, self.flags | which);
        put16(&mut fib, 0x20, 14);
        put16(&mut fib, 0x3E, 22);
        put32(&mut fib, 0x4C, self.ccp_text.unwrap_or(chars));
        for &(at, chars) in &self.parts {
            put32(&mut fib, at, chars);
        }
        put16(&mut fib, 0x98, 93);
        put32(&mut fib, 0x1A2, 0);
        put32(&mut fib, 0x1A6, clx.len() as u32);
        fib.extend(text);

        let mut file =
            cfb::CompoundFile::create_with_version(cfb::Version::V3, Cursor::new(Vec::new()))
                .unwrap();
        file.create_stream("/WordDocument")
            .unwrap()
            .write_all(&fib)
            .unwrap();
        file.create_stream(format!("/{}", self.table_stream))
            .unwrap()
            .write_all(&clx)
            .unwrap();
        file.flush().unwrap();
        file.into_inner().into_inner()
    }
}

fn read_doc(doc: &Doc) -> Result<String, String> {
    text("doc", &doc.build()).map_err(|e| e.to_string())
}

fn words(pieces: Vec<Piece>) -> String {
    read_doc(&Doc::of(pieces)).unwrap()
}

#[test]
fn compressed_text_is_read_and_a_paragraph_mark_is_a_line_end() {
    assert_eq!(words(vec![latin("One\rTwo\r")]), "One\nTwo\n");
}

#[test]
fn utf16_text_is_read_in_arabic_and_bengali() {
    assert_eq!(
        words(vec![wide("مرحبا بالعالم\rধানমন্ডি\r")]),
        "مرحبا بالعالم\nধানমন্ডি\n"
    );
}

#[test]
fn pieces_of_both_kinds_follow_each_other() {
    assert_eq!(
        words(vec![latin("Hello "), wide("世界"), latin("!\r")]),
        "Hello 世界!\n"
    );
}

#[test]
fn compressed_bytes_80_to_9f_are_the_windows_1252_marks() {
    // 0x93 and 0x94 are the curly quotes, 0x96 the en dash, 0x80 the euro, and 0xE9 is e acute as in Latin-1.
    assert_eq!(
        words(vec![bytes(b"\x93a\x94 \x96 \x80 caf\xE9")]),
        "\u{201C}a\u{201D} \u{2013} \u{20AC} caf\u{E9}"
    );
}

#[test]
fn a_surrogate_pair_split_between_two_pieces_is_one_character() {
    let pair: Vec<u16> = "😀".encode_utf16().collect();
    assert_eq!(words(vec![units(&pair[..1]), units(&pair[1..])]), "😀");
}

#[test]
fn an_unpaired_surrogate_is_the_replacement_character() {
    assert_eq!(
        words(vec![units(&[0x61, 0xD800, 0x62, 0xDC00, 0x63])]),
        "a\u{FFFD}b\u{FFFD}c"
    );
}

#[test]
fn a_field_keeps_its_result_and_drops_its_code() {
    // { HYPERLINK "http://x" } separator, the words, end.
    let text = "see \x13 HYPERLINK \"http://x\" \x14the page\x15 now\r";
    assert_eq!(words(vec![latin(text)]), "see the page now\n");
}

#[test]
fn fields_nest_and_a_field_without_a_result_leaves_nothing() {
    let text = "a\x13 IF \x13 MERGEFIELD x \x14<<x>>\x15 = 1 \x14yes\x15 b\x13 PAGE \x15c";
    assert_eq!(words(vec![latin(text)]), "ayes bc");
}

#[test]
fn a_field_that_never_ends_is_read_as_the_plain_text_it_may_be() {
    assert_eq!(
        words(vec![latin("a\x13 code only\rmore")]),
        "a code onlymore"
    );
}

#[test]
fn an_unclosed_field_does_not_reach_into_the_next_part_of_the_document() {
    // Main text of 8 characters ends inside a field's code; the footnote that follows is not in it.
    let mut doc = Doc::of(vec![latin("ab\x13 code\rnote\r")]);
    doc.ccp_text = Some(8);
    doc.parts = vec![(0x50, 5)];
    assert_eq!(read_doc(&doc).unwrap(), "ab code\nnote");
}

#[test]
fn a_high_surrogate_at_the_end_of_a_part_does_not_pair_with_the_next_part() {
    let mut doc = Doc::of(vec![units(&[0x61, 0xD83D]), units(&[0xDE00, 0x62])]);
    doc.ccp_text = Some(2);
    doc.parts = vec![(0x50, 2)];
    assert_eq!(read_doc(&doc).unwrap(), "a\u{FFFD}\u{FFFD}b");
}

#[test]
fn a_cell_mark_ends_its_line_and_the_row_mark_after_the_last_cell_adds_nothing() {
    assert_eq!(
        words(vec![latin("a\x07b\x07\x07c\x07d\x07\x07e")]),
        "a\nb\nc\nd\ne"
    );
}

#[test]
fn breaks_are_line_ends_and_the_marks_of_pictures_and_notes_are_dropped() {
    // 0x0B line break, 0x0C page break, 0x0E column break; 0x01 picture, 0x02 footnote, 0x08 drawing, 0x1F optional hyphen;
    // 0x1E non-breaking hyphen; tab.
    assert_eq!(
        words(vec![latin("a\x0Bb\x0Cc\x0Ed\x01e\x02f\x08g\x1Fh\x1Ei\tj")]),
        "a\nb\nc\nd".to_owned() + "efgh-i\tj"
    );
}

#[test]
fn only_the_main_text_is_read_not_what_follows_it_in_the_table() {
    let mut doc = Doc::of(vec![latin("main\rheader\r")]);
    doc.ccp_text = Some(5);
    assert_eq!(read_doc(&doc).unwrap(), "main\r".replace('\r', "\n"));
}

#[test]
fn footnotes_endnotes_and_text_boxes_are_read_after_the_main_text_and_headers_and_comments_are_not()
{
    // main 5, footnotes 4, headers 4, comments 3, endnotes 4, text boxes 4 characters.
    let mut doc = Doc::of(vec![latin("main\rfoot\rhead\rnot\rend\rbox\r")]);
    doc.ccp_text = Some(5);
    doc.parts = vec![(0x50, 5), (0x54, 5), (0x5C, 4), (0x60, 4), (0x64, 4)];
    assert_eq!(read_doc(&doc).unwrap(), "main\nfoot\nend\nbox\n");
}

#[test]
fn the_table_stream_the_header_names_is_the_one_read() {
    let mut doc = Doc::of(vec![latin("one")]);
    doc.table_stream = "1Table";
    assert_eq!(read_doc(&doc).unwrap(), "one");
}

#[test]
fn property_groups_before_the_piece_table_are_skipped() {
    let mut doc = Doc::of(vec![latin("one")]);
    doc.prcs = vec![1, 3, 0, 9, 9, 9, 1, 0, 0];
    assert_eq!(read_doc(&doc).unwrap(), "one");
}

#[test]
fn an_empty_document_is_empty_text() {
    assert_eq!(words(vec![]), "");
}

#[test]
fn an_encrypted_file_is_password_protected_and_the_obfuscated_bit_alone_means_nothing() {
    assert_eq!(
        read_doc(&{
            let mut doc = Doc::of(vec![latin("plain")]);
            doc.flags = 0x8000;
            doc
        }),
        Ok("plain".to_owned())
    );
    for flags in [0x0100, 0x0100 | 0x8000] {
        let mut doc = Doc::of(vec![latin("secret")]);
        doc.flags = flags;
        assert_eq!(
            read_doc(&doc),
            Err("password-protected".to_owned()),
            "{flags:#x}"
        );
    }
}

#[test]
fn word_6_and_95_files_are_unreadable_in_their_own_words() {
    let mut old = Doc::of(vec![latin("old")]);
    old.n_fib = 0x65;
    let mut older = Doc::of(vec![latin("old")]);
    older.ident = 0xA5DC;
    for doc in [old, older] {
        assert_eq!(
            read_doc(&doc),
            Err("unreadable: Word 6 and Word 95 files aren't read".to_owned())
        );
    }
}

#[test]
fn files_that_are_not_word_files_are_unreadable() {
    let mut not_word = Doc::of(vec![latin("x")]);
    not_word.ident = 0x1234;
    assert_eq!(
        read_doc(&not_word),
        Err("unreadable: not a Word document".to_owned())
    );
    assert_eq!(
        text("doc", b"just text").map_err(|e| e.to_string()),
        Err("unreadable: not a Word 97-2003 file".to_owned())
    );
    // A compound file with no WordDocument: a spreadsheet saved by Excel 97, say.
    let mut file =
        cfb::CompoundFile::create_with_version(cfb::Version::V3, Cursor::new(Vec::new())).unwrap();
    file.create_stream("/Workbook")
        .unwrap()
        .write_all(b"x")
        .unwrap();
    file.flush().unwrap();
    assert_eq!(
        text("doc", &file.into_inner().into_inner()).map_err(|e| e.to_string()),
        Err("unreadable: no WordDocument inside".to_owned())
    );
}

#[test]
fn the_extension_is_matched_in_any_case() {
    assert_eq!(
        text("DOC", &Doc::of(vec![latin("x")]).build()),
        Ok("x".to_owned())
    );
}

// MARK: Limits

fn limited(f: impl FnOnce(&mut Limits)) -> Limits {
    let mut limits = Limits::DEFAULT;
    f(&mut limits);
    limits
}

fn with(limits: Limits, doc: &Doc) -> Result<String, String> {
    text_with("doc", &doc.build(), limits).map_err(|e| e.to_string())
}

#[test]
fn a_file_over_the_size_cap_is_refused_before_it_is_opened() {
    let doc = Doc::of(vec![latin("x")]);
    let data = doc.build();
    let limits = limited(|l| l.max_doc_file_bytes = data.len() as u64 - 1);
    assert_eq!(
        text_with("doc", &data, limits).map_err(|e| e.to_string()),
        Err("unreadable: 0 MB, more than is read".to_owned())
    );
    assert!(text_with("doc", &data, Limits::DEFAULT).is_ok());
}

#[test]
fn more_pieces_than_the_cap_are_refused() {
    let doc = Doc::of((0..11).map(|_| latin("x")).collect());
    let limits = limited(|l| l.max_doc_pieces = 10);
    assert_eq!(
        with(limits, &doc),
        Err("unreadable: too many pieces".to_owned())
    );
    assert_eq!(
        with(limited(|l| l.max_doc_pieces = 11), &doc).unwrap(),
        "xxxxxxxxxxx"
    );
}

#[test]
fn a_piece_table_over_the_cap_is_refused_before_it_is_read() {
    let doc = Doc::of(vec![latin("x")]);
    let limits = limited(|l| l.max_doc_clx_bytes = 16);
    assert_eq!(
        with(limits, &doc),
        Err("unreadable: piece table too big".to_owned())
    );
}

#[test]
fn the_output_stops_at_the_cap() {
    let doc = Doc::of(vec![latin(&"x".repeat(100_000))]);
    let out = with(limited(|l| l.max_output_bytes = 1000), &doc).unwrap();
    assert_eq!(out.len(), 1000);
}

#[test]
fn the_characters_looked_at_stop_at_the_cap_even_when_none_is_kept() {
    // Each mark is looked at and dropped; nothing is kept, so the output cap would never stop it.
    let doc = Doc::of(vec![bytes(&vec![1u8; 100_000]), latin("tail")]);
    assert_eq!(with(limited(|l| l.max_doc_chars = 1000), &doc).unwrap(), "");
    assert_eq!(with(Limits::DEFAULT, &doc).unwrap(), "tail");
}

#[test]
fn field_beginnings_past_the_cap_are_counted_and_the_text_is_still_read() {
    // 20 beginnings and no end, with the cap at 19: the one past it doesn't make the file unreadable.
    let doc = Doc::of(vec![latin(&format!("{}x", "\x13y".repeat(20)))]);
    assert_eq!(
        with(limited(|l| l.max_doc_field_depth = 19), &doc),
        Ok(format!("{}x", "y".repeat(20)))
    );
}

#[test]
fn the_ends_and_separators_of_fields_past_the_cap_are_matched_to_them() {
    // Cap 1: the outer field is tracked, the inner one is counted. Its end must not close the outer one.
    let doc = Doc::of(vec![latin("\x13 a \x13 b \x14 c \x15 d \x14R\x15!")]);
    assert_eq!(
        with(limited(|l| l.max_doc_field_depth = 1), &doc),
        Ok("R!".to_owned())
    );
}

#[test]
fn text_scattered_over_the_stream_is_read_and_a_budget_of_reads_ends_it() {
    let mut doc = Doc::of((0..50).map(|i| latin(&format!("p{i:02} "))).collect());
    doc.scatter = true;
    let all = (0..50).map(|i| format!("p{i:02} ")).collect::<String>();
    assert_eq!(read_doc(&doc), Ok(all));
    // Each piece is below the one before it, so each is a refill (the stream is short, so each is under a page).
    assert_eq!(
        with(limited(|l| l.max_doc_read_bytes = 5000), &doc),
        Err("unreadable: pieces too scattered".to_owned())
    );
}

#[test]
fn a_file_named_doc_that_is_rtf_html_or_docx_is_read_as_what_it_is() {
    assert_eq!(
        text("doc", b"{\\rtf1\\ansi Hello\\par}"),
        text("rtf", b"{\\rtf1\\ansi Hello\\par}")
    );
    assert!(
        text("doc", b"{\\rtf1\\ansi Hello\\par}")
            .unwrap()
            .contains("Hello")
    );
    assert_eq!(
        text("DOC", b"  \n<html><body><p>Hi there</p></body></html>"),
        text("html", b"  \n<html><body><p>Hi there</p></body></html>")
    );
    assert!(
        text("doc", b"<p>Hi there</p>")
            .unwrap()
            .contains("Hi there")
    );
    let zip = crate::tests::zip_of(
        &[(
            "word/document.xml",
            "<w:document><w:body><w:p><w:r><w:t>Word words</w:t></w:r></w:p></w:body></w:document>",
        )],
        true,
    );
    assert_eq!(text("doc", &zip), text("docx", &zip));
    assert!(text("doc", &zip).unwrap().contains("Word words"));
}

#[test]
fn positions_that_go_backwards_are_a_damaged_table() {
    let mut data = Doc::of(vec![latin("abcdef"), latin("ghi")]).build();
    // The table stream (a mini stream) holds `0, 6, 9`: make the second position 9 and the third 6.
    let at = data
        .windows(12)
        .position(|w| w == [0, 0, 0, 0, 6, 0, 0, 0, 9, 0, 0, 0])
        .unwrap();
    data[at + 4] = 9;
    data[at + 8] = 6;
    assert_eq!(
        text("doc", &data).map_err(|e| e.to_string()),
        Err("unreadable: damaged piece table".to_owned())
    );
}

#[test]
fn a_piece_that_names_bytes_past_the_stream_is_unreadable() {
    let mut data = Doc::of(vec![latin("abcdef")]).build();
    // The piece's `fc` is (0x200 * 2) | compressed: point it far away.
    let fc = ((0x200u32 * 2) | 0x4000_0000).to_le_bytes();
    let at = data.windows(4).position(|w| w == fc).unwrap();
    data[at..at + 4].copy_from_slice(&(0x3FFF_FFF0u32 | 0x4000_0000).to_le_bytes());
    assert_eq!(
        text("doc", &data).map_err(|e| e.to_string()),
        Err("unreadable: text beyond the end of the document".to_owned())
    );
}

#[test]
fn a_sector_chain_that_loops_is_refused_when_the_file_is_opened() {
    // A directory whose first sector names itself as its next. Find the FAT (sector 0 of a file this small) and make the
    // directory sector's entry point back to it.
    let data = Doc::of(vec![latin("x")]).build();
    let mut looped = data.clone();
    let directory_sector = u32::from_le_bytes(data[0x30..0x34].try_into().unwrap()) as usize;
    let fat_sector = u32::from_le_bytes(data[0x4C..0x50].try_into().unwrap()) as usize;
    let fat_at = 512 + fat_sector * 512 + directory_sector * 4;
    looped[fat_at..fat_at + 4].copy_from_slice(&(directory_sector as u32).to_le_bytes());
    assert!(
        matches!(text("doc", &looped), Err(DocError::Unreadable(_))),
        "{:?}",
        text("doc", &looped)
    );
}

#[test]
fn a_chain_that_goes_back_in_the_middle_of_the_text_stream_is_refused() {
    let data = Doc::of(vec![latin(&"abcdefgh".repeat(2500))]).build();
    assert!(text("doc", &data).is_ok());
    let mut looped = data.clone();
    let fat_sector = u32::from_le_bytes(data[0x4C..0x50].try_into().unwrap()) as usize;
    let fat_at = 512 + fat_sector * 512;
    let entry = |bytes: &[u8], i: usize| {
        u32::from_le_bytes(
            bytes[fat_at + 4 * i..fat_at + 4 * i + 4]
                .try_into()
                .unwrap(),
        )
    };
    // Two links in a row that follow each other in the file: the text stream's sectors.
    let k = (0..120)
        .find(|&k| entry(&data, k + 1) == k as u32 + 2 && entry(&data, k + 2) == k as u32 + 3)
        .unwrap();
    looped[fat_at + 4 * (k + 2)..fat_at + 4 * (k + 2) + 4]
        .copy_from_slice(&(k as u32 + 1).to_le_bytes());
    assert_eq!(
        text("doc", &looped),
        Err(DocError::Unreadable("damaged Word file".to_owned()))
    );
}

#[test]
fn many_small_pieces_and_a_piece_longer_than_a_chunk_read_through_the_window() {
    let mut pieces: Vec<Piece> = (0..300).map(|i| latin(&format!("{}", i % 10))).collect();
    pieces.push(latin(&"x".repeat(200_000)));
    pieces.push(wide(&"é".repeat(70_000)));
    pieces.extend((0..300).map(|i| latin(&format!("{}", i % 10))));
    let out = words(pieces);
    assert_eq!(out.chars().count(), 300 + 200_000 + 70_000 + 300);
    assert!(out.starts_with("0123456789") && out.ends_with("56789") && out.contains("xé"));
}

/// A small, fast, repeatable stand-in for a fuzzer: every prefix of a file, and flips of single bytes and of runs, all
/// finish without a panic and with an answer. (`examples/fuzz_doc.rs` runs the same over real files, for longer.)
#[test]
fn damaged_files_end_in_an_answer_and_never_a_panic() {
    let data = Doc::of(vec![
        latin("Hello\r"),
        wide("مرحبا\r"),
        latin("a\x13 X \x14b\x15\x07\x07"),
    ])
    .build();
    for length in 0..data.len() {
        let _ = text("doc", &data[..length]);
    }
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..3000 {
        let mut copy = data.clone();
        for _ in 0..=(next() % 8) {
            let at = (next() % copy.len() as u64) as usize;
            copy[at] = next() as u8;
        }
        let _ = text("doc", &copy);
    }
}
