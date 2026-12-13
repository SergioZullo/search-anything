//! Every limit in one place, each with its reason. Tests build smaller ones to reach them quickly.

/// What a document may cost. `DEFAULT` is what `text` uses.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The most one zip entry may be, declared or inflated. The index keeps at most 5,000 chunks of about 1,800
    /// characters (about 9 M), so 64 MiB of XML is far more than it can use, and a zip of a few KB can declare or
    /// produce gigabytes. Swift: `ZipArchive.maxEntrySize = 64 << 20`. The inflated side is enforced by reading through
    /// `take(max_entry_bytes + 1)`: a header that lies about its size doesn't get past it (Swift's miniz fails such an
    /// entry; here it fails too, as `can't read`, unless the inflated size passes the cap, which is `is N MB`).
    pub max_entry_bytes: u64,
    /// The most all the entries read for one document may inflate to together. Swift has no such limit: a workbook whose
    /// `<sheet>` list names the same 64 MiB part a million times is inflated a million times. 256 MiB is four full
    /// entries, far past any real file (the biggest real XML parts are a few tens of MB), and about a second of
    /// inflating.
    pub max_total_inflated: u64,
    /// Zip entries an archive may have (and so are looked at when it is opened): 65,535, the most a zip without zip64
    /// can hold, so nothing a plain zip can contain is refused (a deck of 3,300 slides has about 10,000 parts, and
    /// Swift's miniz reads them). A zip64 archive that names more is refused before its directory is read.
    pub max_entries: usize,
    /// Entries read (looked up, including ones that turn out missing) while reading one document. Swift: no limit.
    /// A slide takes up to four (the slide, its relationships, its notes, their relationships), so 20,000 is a deck of
    /// 5,000 slides, and stops a manifest that names the same small part a million times.
    pub max_part_reads: usize,
    /// The longest relationship target kept, as a zip entry name after resolving. Office names are under 100 bytes;
    /// a manifest of 20,000 relationships with 64 KB targets (or the part's own long folder put in front of each) would
    /// hold a gigabyte. A longer target is dropped, so it names a part that isn't there. Swift: no limit.
    pub max_target_bytes: usize,
    /// The shared-strings table of a workbook: each string counts its bytes plus the 24 of its `String`. A real
    /// 64 MiB table of `<si><t>x</t></si>` (16 bytes a string) costs about 100 MB, which this allows; 13 million
    /// `<si/>` (5 bytes each, 24 kept) cost 300 MB and are refused. Swift: no limit.
    pub max_shared_cost: usize,
    /// The size of a zip file (xlsx, pptx, ods, odp, docx, odt) that is opened, in bytes. Only a sanity bound: a zip is read
    /// through `Read + Seek`, so its size costs nothing but the central directory (at most 65,535 entries) and the parts
    /// that are needed, each past its own caps above; Swift has no limit. 2 GiB is larger than any deck or document with
    /// pictures that people keep (they run to a few hundred MB), and still below what a 32-bit offset in a zip can name.
    pub max_file_bytes: u64,
    /// The size of an html or rtf file that is read. Both are held whole, with copies while they are cleaned (see
    /// `docs/DOCUMENTS-PORT.md`: the engine's memory budget is 400 MB). Swift: no limit. Measured on 2026-12-13 (release
    /// build, Apple silicon, peak resident set of a process that reads the file and cleans it): html about four times
    /// the input in the worst case (171 MB at 48 MiB, 257 MB at 64 MiB), rtf about two times (138 MB at 64 MiB).
    pub max_text_input: usize,
    /// Text stops being collected once it is this many UTF-8 bytes, checked before each line is added (so it overshoots by
    /// a line). Swift: `OfficeText.maxCharacters`. The index keeps at most 5,000 chunks of about 1,800 characters.
    pub max_output_bytes: usize,
    /// The most one spreadsheet row may collect before its line is written. Swift has no limit, and a row of cells that
    /// all name one large shared string multiplies the input by the string's size (64 MiB of `<c t="s"><v>0</v></c>`
    /// is millions of copies of it). Past this a row stops collecting cells. Equal to the output cap: a row that long is
    /// all the output there will be anyway.
    pub max_row_bytes: usize,
    /// The size of a Word 97-2003 `.doc` file that is opened. The OLE container's allocation table and directory are held
    /// whole while the file is open (4 bytes per 512-byte sector, and a directory entry, about 130 bytes in memory, for
    /// every 128 bytes of directory), so a hostile file made only of directory sectors costs about its own size; the text
    /// itself is read from the stream in 64 KiB pieces. Real documents with pictures run to a few tens of MB, and the
    /// biggest the owner keeps are about 100 MB. Measured 2026-12-13, see `rust/DECISIONS.md`. Swift: no limit.
    pub max_doc_file_bytes: u64,
    /// The most of the piece table (`Clx`) that is read, in bytes. Each piece costs 12 bytes of it; Word writes one per
    /// edit of a fast-saved file, so a real file has hundreds, and one that is rewritten a thousand times a few thousand.
    pub max_doc_clx_bytes: u64,
    /// The most pieces a document may have (`(clx - 4) / 12`, checked before one is read): 500,000 is 6 MB of table, far
    /// past any file Word writes (it ends a fast save by rewriting the file as one piece long before this).
    pub max_doc_pieces: u64,
    /// The most characters of a document's main text that are looked at, kept or dropped (field codes, pictures' anchors and
    /// other marks are looked at and not kept, so the output cap alone doesn't bound the work). Four times the output cap:
    /// a document that is mostly marks can't make the reader scan more than 80 MB of the stream.
    pub max_doc_chars: u64,
    /// How deep fields may nest (`{ IF { MERGEFIELD } }`): one bit of state each. Real documents nest a handful (a table of
    /// contents with page-number fields inside hyperlinks is three). Beginnings past 256 are counted and not tracked: the
    /// text is read, and their ends and separators are matched to them, never to the fields around them.
    pub max_doc_field_depth: usize,
    /// The most all the reads of the text stream may add up to (a read is at least one page, and at most 64 KiB, for a piece
    /// that is not in the one before). Text read in order costs its own size once, at most twice `max_doc_chars` (80 MB);
    /// 256 MiB is three times that, and a file of 500,000 pieces scattered over the stream would ask for 2 GiB and is
    /// refused (`pieces too scattered`) after about 0.1 s.
    pub max_doc_read_bytes: u64,
}

impl Limits {
    pub(crate) const DEFAULT: Self = Self {
        max_entry_bytes: 64 << 20,
        max_total_inflated: 256 << 20,
        max_entries: 65_535,
        max_part_reads: 20_000,
        max_target_bytes: 1024,
        max_shared_cost: 128 << 20,
        max_file_bytes: 2 << 30,
        max_text_input: 48 << 20,
        max_output_bytes: 10_000_000,
        max_row_bytes: 10_000_000,
        max_doc_file_bytes: 128 << 20,
        max_doc_clx_bytes: 8 << 20,
        max_doc_pieces: 500_000,
        max_doc_chars: 40_000_000,
        max_doc_field_depth: 256,
        max_doc_read_bytes: 256 << 20,
    };
}

/// A size for a message: whole megabytes ("64 MB", as Swift words them) from 1 MiB, bytes below, so a small limit
/// shows its real value and not "0 MB".
pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{} MB", bytes >> 20)
    } else {
        format!("{bytes} bytes")
    }
}
