//! Word 97-2003 binary documents (`.doc`), read for their words. Not a port: the Swift engine reads them only with Cocoa on
//! the Mac and refuses them elsewhere, so this follows Microsoft's open specification, [MS-DOC] (the File Information Block,
//! `Clx` and `Pcd`) over [MS-CFB] (the compound file, read by `ole.rs`).
//!
//! What is read: the main text of the document (the first `ccpText` characters), then its footnotes, endnotes and text boxes,
//! from the pieces the piece table lists. Headers and footers, comments and the text boxes of headers are not read. Text only: no
//! formatting, so a table's cells come out one to a line, as Cocoa lays them out.
//!
//! What a hostile file can cost, in order of reading (each limit is in `limits.rs` with its reason):
//! - the compound file: its size (`max_doc_file_bytes`, checked by the caller of [`text`]); its allocation table and directory
//!   are read when it is opened, each bounded and every chain of sectors cut at the length its stream needs and refused if it
//!   loops (`ole.rs`);
//! - the header (`FIB`): 426 bytes, every offset in it checked against the lengths of the two streams before it is followed;
//! - the piece table: `max_doc_clx_bytes` bytes read in one piece, `max_doc_pieces` pieces, walked in place, never copied;
//! - the text: read in `CHUNK` byte pieces, at most `max_doc_chars` characters looked at and `max_output_bytes` kept;
//! - fields: one bit of state per level, `max_doc_field_depth` levels.
//!
//! Nothing recurses on the file's structure.

use std::io::{Read, Seek};

use crate::error::DocError;
use crate::limits::Limits;
use crate::ole::{Ole, Stream};

/// The most of the text stream held at once while it is decoded (a compressed piece is one byte a character, an
/// uncompressed one two): 64 KiB, so the stream's size never costs memory. Even, so a chunk of UTF-16 is whole units.
const CHUNK: usize = 64 << 10;

/// `FibBase.wIdent` of Word 97 and later, and of Word 6 and 95 (which have a different structure and aren't read).
const WORD_97: u16 = 0xA5EC;
const WORD_6: u16 = 0xA5DC;
/// `nFib` of Word 97, the first version with a `Clx`. Earlier ones are Word 6 (0x65) and 95 (0x68).
const FIB_WORD_97: u16 = 0x00C1;

/// `FibBase` flags: `fEncrypted` (the text is encrypted, with RC4 or the older XOR obfuscation), `fWhichTblStm` (the table
/// stream is `1Table`, else `0Table`) and `fObfuscated`, which only means something together with `fEncrypted`.
const F_ENCRYPTED: u16 = 0x0100;
const F_WHICH_TABLE: u16 = 0x0200;

/// Where the fields this reader needs are in the `WordDocument` stream (MS-DOC 2.5.1 to 2.5.4): `csw` (14, the count of
/// 16-bit values of `FibRgW97`) and `cslw` (22, the count of 32-bit values of `FibRgLw97`), `ccpText` in the latter, and
/// `cbRgFcLcb` and the `fcClx`/`lcbClx` pair in `FibRgFcLcb97` (its 34th pair).
const AT_CSW: usize = 0x20;
const AT_CSLW: usize = 0x3E;
const AT_CCP_TEXT: usize = 0x4C;
const AT_CB_RG_FC_LCB: usize = 0x98;
const AT_FC_CLX: usize = 0x1A2;
const AT_LCB_CLX: usize = 0x1A6;
/// The header as far as it is read: through `lcbClx`. A file whose `cbRgFcLcb` is below 34 doesn't have a `Clx`.
const FIB_BYTES: usize = AT_LCB_CLX + 4;
const MIN_FC_LCB_PAIRS: u16 = 34;

/// `fCompressed`, bit 30 of a piece's `fc`: the piece is one byte a character (Windows-1252), else two (UTF-16LE).
const FC_COMPRESSED: u32 = 0x4000_0000;

/// The word-processing marks that are not text (MS-DOC 2.4.? "special characters"), by what they do here.
const FIELD_BEGIN: u32 = 0x13;
const FIELD_SEPARATOR: u32 = 0x14;
const FIELD_END: u32 = 0x15;
const CELL_OR_ROW_MARK: u32 = 0x07;

/// The text of a `.doc` read from `reader`, a compound file of `size` bytes.
pub(crate) fn text<R: Read + Seek>(
    reader: R,
    size: u64,
    limits: Limits,
) -> Result<String, DocError> {
    let mut file = Ole::open(reader, size, &["WordDocument", "0Table", "1Table"])?;
    let main = file
        .stream(0)?
        .ok_or_else(|| DocError::unreadable("no WordDocument inside"))?;
    let main_len = main.len();

    let mut fib = vec![0u8; main_len.min(FIB_BYTES as u64) as usize];
    file.read_at(&main, 0, &mut fib)?;
    let header = Header::read(&fib)?;

    let which = if header.flags & F_WHICH_TABLE != 0 {
        2
    } else {
        1
    };
    let table = file
        .stream(which)?
        .ok_or_else(|| DocError::unreadable("no table stream inside"))?;
    let clx = read_clx(&mut file, &table, &header, &limits)?;
    let pieces = Pieces::of(&clx, &limits)?;

    let mut out = Collector::new(&limits);
    let mut window = Window::new(limits.max_doc_read_bytes);
    'ranges: for (range_first, range_end) in header.ranges() {
        for index in 0..pieces.count {
            let (first, end, fc) = pieces.get(index);
            if first >= range_end {
                break;
            }
            if end <= range_first {
                continue;
            }
            // The part of the piece inside the range.
            let (from, to) = (first.max(range_first), end.min(range_end));
            let compressed = fc & FC_COMPRESSED != 0;
            let at = u64::from(fc & !FC_COMPRESSED & 0x3FFF_FFFF);
            let (base, width) = if compressed { (at / 2, 1) } else { (at, 2) };
            let start = base.saturating_add((from - first) * width);
            let bytes = (to - from) * width;
            if start.checked_add(bytes).is_none_or(|stop| stop > main_len) {
                return Err(DocError::unreadable("text beyond the end of the document"));
            }
            let mut done = 0u64;
            while done < bytes && !out.full() {
                // An uncompressed chunk is a whole number of 16-bit units: `CHUNK` is even and so is `bytes`.
                let take = (bytes - done).min(CHUNK as u64) as usize;
                let chunk = window.get(&mut file, &main, start + done, take)?;
                done += take as u64;
                if compressed {
                    for &byte in chunk {
                        out.unit(u32::from(windows_1252(byte)));
                        if out.full() {
                            break;
                        }
                    }
                } else {
                    for pair in chunk.as_chunks::<2>().0 {
                        out.utf16(u16::from_le_bytes([pair[0], pair[1]]));
                        if out.full() {
                            break;
                        }
                    }
                }
            }
            if out.full() {
                break 'ranges;
            }
        }
        out.end_of_part();
    }
    out.end_of_part();
    Ok(out.finish())
}

/// The part of the text stream that was read last: the next piece that starts inside it is served from memory. A file of
/// 500,000 pieces of one character each would otherwise be 500,000 reads (measured 2026-12-13: 1.5 s, nearly all of it system
/// time); with this it is 8 reads of `CHUNK` bytes. A piece that is not inside it reads what it needs, at least
/// `MIN_REFILL` bytes and at most `CHUNK`, never a whole chunk for one character, and all the refills together may read
/// `Limits::max_doc_read_bytes` (a file whose pieces are scattered is refused when it has used them).
struct Window {
    bytes: Vec<u8>,
    at: u64,
    /// What may still be read.
    budget: u64,
}

/// The least a refill reads, so that a run of near pieces is served by one read: one page.
const MIN_REFILL: usize = 4096;

impl Window {
    fn new(budget: u64) -> Window {
        Window {
            bytes: Vec::new(),
            at: 0,
            budget,
        }
    }

    /// `len` (at most `CHUNK`) bytes of `stream` from `at`, which the caller has checked lie inside it.
    fn get<R: Read + Seek>(
        &mut self,
        file: &mut Ole<R>,
        stream: &Stream,
        at: u64,
        len: usize,
    ) -> Result<&[u8], DocError> {
        let end = at + len as u64;
        if at < self.at || end > self.at + self.bytes.len() as u64 {
            let fill = (stream.len() - at).min(len.max(MIN_REFILL) as u64) as usize;
            self.budget = self
                .budget
                .checked_sub(fill as u64)
                .ok_or_else(|| DocError::unreadable("pieces too scattered"))?;
            self.bytes.resize(fill, 0);
            file.read_at(stream, at, &mut self.bytes)?;
            self.at = at;
        }
        let from = (at - self.at) as usize;
        Ok(&self.bytes[from..from + len])
    }
}

fn damaged() -> DocError {
    DocError::unreadable("damaged Word file")
}

/// The fields of the header that are used, after the checks that decide whether the rest can be followed.
struct Header {
    flags: u16,
    /// The lengths, in characters, of the parts of the text in order of position: main text, footnotes, headers and
    /// footers, comments, endnotes, text boxes (`ccpText`, `ccpFtn`, `ccpHdd`, `ccpAtn`, `ccpEdn`, `ccpTxbx`).
    ccp: [u32; 6],
    fc_clx: u32,
    lcb_clx: u32,
}

impl Header {
    fn read(fib: &[u8]) -> Result<Header, DocError> {
        let u16_at = |at: usize| {
            fib.get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
        };
        let u32_at = |at: usize| {
            fib.get(at..at + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let (Some(ident), Some(n_fib), Some(flags)) = (u16_at(0), u16_at(2), u16_at(0x0A)) else {
            return Err(DocError::unreadable("not a Word document"));
        };
        if ident != WORD_97 && ident != WORD_6 {
            return Err(DocError::unreadable("not a Word document"));
        }
        // The text of an encrypted file is ciphertext (and the table stream may be too): the same answer as the other readers.
        // `fObfuscated` (0x8000) only means something together with `fEncrypted` (MS-DOC 2.5.1): alone it is a reserved bit
        // and the file is read.
        if flags & F_ENCRYPTED != 0 {
            return Err(DocError::Locked);
        }
        if ident == WORD_6 || n_fib < FIB_WORD_97 {
            return Err(DocError::unreadable("Word 6 and Word 95 files aren't read"));
        }
        let ok = u16_at(AT_CSW) == Some(14)
            && u16_at(AT_CSLW) == Some(22)
            && u16_at(AT_CB_RG_FC_LCB).is_some_and(|pairs| pairs >= MIN_FC_LCB_PAIRS);
        let mut ccp = [0u32; 6];
        // `ccpText`, `ccpFtn`, `ccpHdd`, the reserved one that follows it, `ccpAtn`, `ccpEdn`, `ccpTxbx`.
        for (slot, at) in ccp.iter_mut().zip([0, 4, 8, 16, 20, 24]) {
            *slot = u32_at(AT_CCP_TEXT + at).ok_or_else(damaged)?;
        }
        let (Some(fc_clx), Some(lcb_clx)) = (u32_at(AT_FC_CLX), u32_at(AT_LCB_CLX)) else {
            return Err(damaged());
        };
        if !ok {
            return Err(damaged());
        }
        Ok(Header {
            flags,
            ccp,
            fc_clx,
            lcb_clx,
        })
    }
}

impl Header {
    /// The ranges of character positions that are read, in order: the main text, the footnotes, the endnotes and the text
    /// boxes. Not read: headers and footers (the same words on every page), comments, and the text boxes of headers. Cocoa
    /// reads the text boxes too (checked on a real file, 2026-12-13: its text ends with the 725 characters of the file's
    /// text boxes); whether it reads the others is not known, and a note's words are the document's.
    fn ranges(&self) -> [(u64, u64); 4] {
        let [text, footnotes, headers, comments, endnotes, boxes] = self.ccp.map(u64::from);
        let endnotes_at = text + footnotes + headers + comments;
        let boxes_at = endnotes_at + endnotes;
        [
            (0, text),
            (text, text + footnotes),
            (endnotes_at, boxes_at),
            (boxes_at, boxes_at + boxes),
        ]
    }
}

/// The `Clx` bytes, as far as the header says they are in the table stream and the limit lets them be.
fn read_clx<R: Read + Seek>(
    file: &mut Ole<R>,
    table: &Stream,
    header: &Header,
    limits: &Limits,
) -> Result<Vec<u8>, DocError> {
    let (at, len) = (u64::from(header.fc_clx), u64::from(header.lcb_clx));
    if len > limits.max_doc_clx_bytes {
        return Err(DocError::unreadable("piece table too big"));
    }
    if at.checked_add(len).is_none_or(|end| end > table.len()) {
        return Err(DocError::unreadable(
            "piece table beyond the end of its stream",
        ));
    }
    let mut clx = vec![0u8; len as usize];
    file.read_at(table, at, &mut clx)?;
    Ok(clx)
}

/// The piece table (`PlcPcd`) inside the `Clx`, read where it lies: `count + 1` character positions of 4 bytes, then
/// `count` pieces of 8 bytes (2 of flags, 4 of `fc`, 2 of modifiers).
struct Pieces<'a> {
    plc: &'a [u8],
    count: usize,
}

impl<'a> Pieces<'a> {
    fn of(clx: &'a [u8], limits: &Limits) -> Result<Pieces<'a>, DocError> {
        // Property modifier groups (`Prc`, clxt 1: a 16-bit size and that many bytes) come first and are of no use here;
        // the piece table (`Pcdt`, clxt 2: a 32-bit size and the table) ends the `Clx`.
        let mut at = 0usize;
        loop {
            match clx.get(at) {
                Some(1) => {
                    let size = clx
                        .get(at + 1..at + 3)
                        .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
                        .ok_or_else(damaged)?;
                    at = at.checked_add(3 + size).ok_or_else(damaged)?;
                }
                Some(2) => break,
                _ => return Err(DocError::unreadable("no piece table")),
            }
        }
        let size = clx
            .get(at.checked_add(1).ok_or_else(damaged)?..at.checked_add(5).ok_or_else(damaged)?)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or_else(damaged)?;
        let plc = at
            .checked_add(5)
            .and_then(|from| Some(from..from.checked_add(size)?))
            .and_then(|range| clx.get(range))
            .ok_or_else(damaged)?;
        // 4 + 12 n bytes: an `n + 1`th position and `n` pieces.
        if size < 4 || (size - 4) % 12 != 0 {
            return Err(DocError::unreadable("damaged piece table"));
        }
        let count = (size - 4) / 12;
        if count as u64 > limits.max_doc_pieces {
            return Err(DocError::unreadable("too many pieces"));
        }
        let pieces = Pieces { plc, count };
        // Positions only grow: a table that goes back would make a piece with a negative length.
        let mut last = 0u32;
        for index in 0..=count {
            let position = pieces.position(index);
            if position < last {
                return Err(DocError::unreadable("damaged piece table"));
            }
            last = position;
        }
        Ok(pieces)
    }

    fn position(&self, index: usize) -> u32 {
        let at = index * 4;
        u32::from_le_bytes([
            self.plc[at],
            self.plc[at + 1],
            self.plc[at + 2],
            self.plc[at + 3],
        ])
    }

    /// The piece's first and end character positions and its `fc`. `index < count`, checked when the table was read.
    fn get(&self, index: usize) -> (u64, u64, u32) {
        let at = (self.count + 1) * 4 + index * 8 + 2;
        let fc = u32::from_le_bytes([
            self.plc[at],
            self.plc[at + 1],
            self.plc[at + 2],
            self.plc[at + 3],
        ]);
        (
            u64::from(self.position(index)),
            u64::from(self.position(index + 1)),
            fc,
        )
    }
}

/// Windows-1252 as MS-DOC 2.9.? maps a compressed character: 0x80 to 0x9F are the typographic marks (the five code points
/// 0x81, 0x8D, 0x8F, 0x90 and 0x9D that Windows leaves undefined stay as they are, and are dropped as controls later).
fn windows_1252(byte: u8) -> u16 {
    const HIGH: [u16; 32] = [
        0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
        0x2039, 0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
        0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
    ];
    match byte {
        0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
        other => u16::from(other),
    }
}

/// The most of the text of a field's code that is held, in case the field never ends (see [`Collector::end_of_part`]).
const MAX_HELD_CODE_BYTES: usize = 64 << 10;

/// The text so far, and the state that decides what the next character means.
struct Collector {
    out: String,
    /// Stops collecting at this many bytes (`max_output_bytes`; overshoots by one character).
    max_bytes: usize,
    /// How many more characters may be looked at (`max_doc_chars`).
    looked_at: u64,
    max_looked_at: u64,
    /// A high surrogate waiting for its low one, which may be in the next chunk or the next piece.
    high: Option<u16>,
    /// One bit for each open field, innermost last: true while in its code (before the separator), false in its result.
    fields: Vec<bool>,
    max_fields: usize,
    /// Field beginnings past `max_fields`: not tracked, only counted, so that their ends and separators are matched to them
    /// and the fields around them keep their state.
    excess: usize,
    /// How many open fields are in their code: while any is, nothing is kept (but see `held`).
    in_code: usize,
    /// The printable text of the code that is being skipped, up to `MAX_HELD_CODE_BYTES`, thrown away when the code ends.
    held: String,
    /// The last thing written was the line end a cell mark makes, so a second mark right after is a row's end.
    after_cell: bool,
}

impl Collector {
    fn new(limits: &Limits) -> Collector {
        Collector {
            out: String::new(),
            max_bytes: limits.max_output_bytes,
            looked_at: 0,
            max_looked_at: limits.max_doc_chars,
            high: None,
            fields: Vec::new(),
            max_fields: limits.max_doc_field_depth,
            excess: 0,
            in_code: 0,
            held: String::new(),
            after_cell: false,
        }
    }

    fn full(&self) -> bool {
        self.out.len() >= self.max_bytes || self.looked_at >= self.max_looked_at
    }

    fn finish(self) -> String {
        self.out
    }

    /// The end of a part of the text (the main text, the footnotes, ...), where nothing carries over to the next: a high
    /// surrogate with no low one is U+FFFD, and fields that were never closed end. Their code, if no separator ever came,
    /// is read as the plain text it may be (a damaged file or a field mark lost) and kept, so that one missing mark does not
    /// take the rest of the part with it. (Cocoa's own reader is closed source; this is the choice that loses no words.)
    fn end_of_part(&mut self) {
        if self.high.take().is_some() {
            self.unit(0xFFFD);
        }
        if self.in_code > 0 {
            let held = std::mem::take(&mut self.held);
            self.out.push_str(&held);
        }
        self.fields.clear();
        self.excess = 0;
        self.in_code = 0;
        self.held.clear();
        self.after_cell = false;
    }

    /// One UTF-16 code unit: a surrogate pair is put together, an unpaired half is U+FFFD. A half at the end of a piece
    /// waits for the next, which is where a pair that Word split between two pieces ends.
    fn utf16(&mut self, unit: u16) {
        match (self.high.take(), unit) {
            (Some(high), 0xDC00..=0xDFFF) => {
                let code =
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                self.unit(code);
            }
            (pending, 0xD800..=0xDBFF) => {
                if pending.is_some() {
                    self.unit(0xFFFD);
                }
                self.high = Some(unit);
            }
            (pending, _) => {
                if pending.is_some() {
                    self.unit(0xFFFD);
                }
                if matches!(unit, 0xDC00..=0xDFFF) {
                    self.unit(0xFFFD);
                } else {
                    self.unit(u32::from(unit));
                }
            }
        }
    }

    /// One character, as what it means in Word's text (MS-DOC 2.4 and 2.9): the field marks decide what is kept, the
    /// paragraph, cell, row, line, page and column marks become line ends, and the other control characters
    /// (pictures' anchors, footnote and annotation references, drawn objects, the optional hyphen) are dropped.
    fn unit(&mut self, code: u32) {
        self.looked_at += 1;
        match code {
            FIELD_BEGIN => {
                if self.fields.len() >= self.max_fields {
                    self.excess += 1;
                } else {
                    self.fields.push(true);
                    self.in_code += 1;
                }
            }
            FIELD_SEPARATOR => {
                if self.excess == 0
                    && let Some(top) = self.fields.last_mut()
                    && *top
                {
                    *top = false;
                    self.in_code -= 1;
                    if self.in_code == 0 {
                        self.held.clear();
                    }
                }
            }
            FIELD_END => {
                if self.excess > 0 {
                    self.excess -= 1;
                } else if self.fields.pop() == Some(true) {
                    self.in_code -= 1;
                    if self.in_code == 0 {
                        self.held.clear();
                    }
                }
            }
            _ if self.in_code > 0 => {
                if code >= 0x20
                    && !(0x7F..=0x9F).contains(&code)
                    && self.held.len() < MAX_HELD_CODE_BYTES
                    && let Some(c) = char::from_u32(code)
                {
                    self.held.push(c);
                }
            }
            // A cell ends its line, as Cocoa lays a table out (a cell to a line). The mark that ends a row follows the last
            // cell's own, so a second mark right after the first is the row's end and adds nothing. The file says which is
            // which only in the paragraph properties, which aren't read: an empty cell is taken for a row's end.
            CELL_OR_ROW_MARK => {
                if self.after_cell {
                    self.after_cell = false;
                } else {
                    self.out.push('\n');
                    self.after_cell = true;
                }
            }
            0x0B..=0x0E => self.put('\n'),
            0x09 => self.put('\t'),
            // The non-breaking hyphen.
            0x1E => self.put('-'),
            // Controls, the C1 block, and the code points no one may send (noncharacters, the object replacement mark).
            0x00..=0x1F | 0x7F..=0x9F | 0xFFFC | 0xFFFE | 0xFFFF => {}
            other => match char::from_u32(other) {
                Some(c) => self.put(c),
                None => self.put('\u{FFFD}'),
            },
        }
    }

    fn put(&mut self, c: char) {
        self.out.push(c);
        self.after_cell = false;
    }
}
