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
