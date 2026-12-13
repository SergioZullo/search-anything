# Port spec: the Swift document pipeline (DigUpKit) to Rust

Written 2026-12-13 from a read of the Swift sources, for phase 5 of [ROADMAP.md](ROADMAP.md). Every claim has a
file:line in the Swift tree; the Swift sources are the authority where this file and they disagree. "A" = Platform/Apple
(macOS), "P" = Platform/Portable (Linux, Windows). Paths are from the repo root.

## 0. Corrections to common assumptions

- PDF pages are never chunked: one segment per page. Only `text.prefix(4000)` is embedded; the whole page text goes to
  FTS (Indexer.swift:591-608).
- The schema is `IndexStore.create()` (IndexStore.swift:109-141). Database.swift is the SQLite wrapper (WAL,
  busy_timeout 5000, mmap 1 GiB; Database.swift:25-41).
- A document's title is not stored; it exists only inside the prompt (Indexer.swift:580, 635).
- A locked or encrypted file ends `failed`, not skipped (Indexer.swift:466-473). Settings counts it under "N couldn't be
  read" and never shows the reason (settings.js:250).
- `digup worker` is the query encoder as a JSON-lines process (WorkerService.swift:5-7), not an extraction worker.
  Extraction runs inside `digup index-service` (IndexService.swift:7-11; Engine.swift:69-71) on
  `DispatchQueue("DigUp.prepare", .utility)`, one job ahead of the model (Indexer.swift:218-247, 376-399). The
  index-service links the model in-process (main.swift:197-204, 419-421) unless `DIGUP_WORKER_DIR` is set.
- There is no file-size limit for documents or PDFs; byte limits apply only to the code index (Crawler.swift:135-146).

## 1. File types and routing

| ext | kind | extractor (A) | extractor (P) | Rust today |
|---|---|---|---|---|
| pdf | pdf | PDFKit (Extractors+Apple.swift:118-165) | PDFium (PDF+Portable.swift:90-116) | no |
| txt text md markdown typ | doc | `readText` (Extractors.swift:59, 63-67) | same | yes: `PLAIN_TEXT_TYPES` (crawl/src/config.rs:55; engines.rs:27-30) |
| html htm | doc | `plainText(fromHTML: readText)` (Extractors.swift:58) | same | no |
| docx | doc | Cocoa `.officeOpenXML` (Extractors+Apple.swift:202) | `word/document.xml` → HTML → text (Docs+Portable.swift:10-12) | no |
| doc | doc | Cocoa `.docFormat` (:203) | throws `unreadable: legacy Word (.doc) files aren't read on this system` (Docs+Portable.swift:18-19) | yes, not a port (2026-12-13, the owner's decision): `docs/src/doc.rs` and `ole.rs`, from [MS-DOC] and [MS-CFB], for every system; see section 3.7 |
| odt | doc | Cocoa `.openDocument` (:204) | `content.xml` → HTML (Docs+Portable.swift:13-15) | no |
| rtf | doc | Cocoa `.rtf` (:205) | `RTF.text` (Docs+Portable.swift:16-17, 97-200) | no |
| xlsx pptx ods odp | doc | `OfficeText`, every platform (Extractors.swift:57; OfficeText.swift) | same | no |
| csv tsv json yaml xml log … (`codeExtensions`, Rules.swift:33-40) | skipped "code or data file"; doc with `--include-code` via `readText` | | | no |
| key pages numbers epub xls ppt | ignored ("other type") | not listed (A: Files+Apple.swift:23-31; P: Files+Portable.swift:43) | | no |

- Routing order on A (Files+Apple.swift:10-32): excludedExtensions → "excluded type"; m4p → "copy-protected"; ts/mts/m2ts
  sniffed; `docExtensions` → doc; `codeExtensions` → include or skip; UTType sourceCode/script → include or skip;
  `conforms(.pdf)` → pdf (a PDF without extension counts); image; movie; audio. P (Files+Portable.swift:26-46) does the
  same by extension.
- `docExtensions` (Rules.swift:24-26), matched lowercase: txt text md markdown typ rtf docx doc odt html htm xlsx pptx ods
  odp.
- Crawl rules for documents: inside a code project only screenshots are kept, so a document there is left out "inside a
  code project" (Crawler.swift:181-188). Dataset detection applies only to image/audio/video (Rules.swift:203). Dataless
  files: "in the cloud, not downloaded" (Crawler.swift:131-134).
- The shell passes Rust's types to Swift as `--exclude-ext` (engines.rs:33-35, 349, 398) and filters Swift's hits by them
  (SearchService.swift:160; searchers.rs:43). Merge kinds: Rust `["doc"]`, Swift `["pdf","doc",…]` (merge.rs:29-34).

## 2. PDF

### 2.1 Opening, locked files
- A: `PDFDocument(url:)` nil → `unreadable: can't open PDF`; `isLocked` → `.locked` = "password-protected"
  (Extractors+Apple.swift:120-121; Extractors.swift:13-15).
- P: `PDFium.withDocument` under a global NSLock; the file is fed through `FileReader` block by block (non-ANSI Windows
  names). Size > `CUnsignedLong.max` (4 GB on Windows) → `unreadable: too big`. `FPDF_ERR_PASSWORD` → locked; any other
  failure → `unreadable: can't open PDF` (PDF+Portable.swift:14-36; FileReader.swift).
- Owner-password-only PDFs open normally on both (empty user password).

### 2.2 Page range and limits
- Model.swift:54-63: `bigPDFPages=50`, `pdfStep=30`, `maxPages=5000`, `minPageText=200`, `pageBudget=280`.
- First pass (Indexer.swift:433-438): `wanted = total > 50 ? 0..<30 : 0..<5000`, clamped to `0..<min(total,5000)`; the
  page loop also clamps to `0..<pageCount`.
- Later passes (`finishLongFiles`, Indexer.swift:178-213): `start = info.read_to ?? lastPlace ?? 0` (`lastPlace` =
  `MAX(loc)` of page/page_image/chunk segments, IndexStore.swift:382-387); `end = max(read_end ?? 0, start+1)`; jobs
  `start..<min(start+30,end)` in steps of 30. Runs only when nothing is pending and backfill is on
  (IndexService.swift:150-155).
- Pages for which `page(at:)` / `FPDF_LoadPage` return nil are skipped silently.

### 2.3 Text per page
- A: `(page.string ?? "").trimmingCharacters(in: .whitespacesAndNewlines)` (Extractors+Apple.swift:125).
- P: `FPDFText_CountChars` + `FPDFText_GetText` into UTF-16, trailing NUL dropped, `\r\n` and `\r` → `\n`, trimmed
  (PDF+Portable.swift:39-49, 98).
- `text.count >= minText` counts grapheme clusters.

### 2.4 `PageTextProblem.check` (SearchText.swift:178-225)
- Text is NFC first.
- glyphOrder: count Bengali/Devanagari dependent vowel signs (:210-216); one is misplaced when the previous scalar is not
  a consonant or nukta (:218-224); glyphOrder when `vowelSigns >= 10 && misplaced*20 >= vowelSigns` (:204).
- lostLetters: count Arabic (0x0600-06FF) alphabetic scalars preceded by U+0627 then one of `?`, `.`, U+FFFD; lostLetters
  when the count ≥ 2 (:197-205). glyphOrder is checked first.

### 2.5 Decision per page

| check | A (Extractors+Apple.swift:127-161) | P (PDF+Portable.swift:100-112) |
|---|---|---|
| nil, text ≥ 200 | text page | text page |
| nil, text < 200 | render 1400 → PNG; OCR it; if the OCR text is longer than the layer, use it, `ocr=true` | render 1400; text = short layer text; no OCR |
| lostLetters | if `OCR.readsArabic` (macOS 15+): render 2000, OCR; accept if ≥ 200, check nil, contains Arabic → text page `ocr=true`. Else layer ≥ 200 → text page. Else render 1400 + OCR | as nil |
| glyphOrder | `text=""`, `garbled=layer`; render 1400; no OCR | same |

- A failed render drops the page, even with some text (`guard … else { continue }`, :150 and P:109).
- Render A: `page.thumbnail(of: NSSize(px,px), for: .mediaBox)` (fits a px square, aspect kept; :189-193). Render P:
  `scale = px/max(w,h)`, white fill, `FPDF_RenderPageBitmap(..., FPDF_ANNOT)`, BGRx → RGB (PDF+Portable.swift:52-74).
  PNG to `$TMPDIR/DigUp-<pid>/<uuid>/batch-N/<uuid>.png` (Indexer.swift:61-63, 394).
- Rendered pages are embedded by `embedImages(paths, budget: 280)` (Indexer.swift:595): mtmd with the mmproj, dtype
  `text-q8_0+mmproj-q8_0` (LlamaEmbedder.swift:30), media marker only, no text prompt (:169-196). Resize per
  `ImageSizing.targetSize`: fill `budget*9` patches of 16 px, aspect kept, each side down to a multiple of 48
  (ImageSizing.swift:9-27), Pillow-exact bicubic (:31-130). A per-image error leaves the segment without a vector
  (:158-165).
- OCR (A, Extractors+Apple.swift:90-97): `VNRecognizeTextRequest`, `.accurate`, `usesLanguageCorrection=true`,
  `automaticallyDetectsLanguage=true`, top candidate per observation joined by "\n". P: no OCR (Images+Portable.swift:73-78).
- `readAgainOnce` (A only): every file with `page_image` segments is re-queued once, recorded under meta `scans_ocr`
  (IndexStore.swift:401-418).

### 2.6 Title
- A: CoreGraphics `CGPDFDocument.info` → `CGPDFDictionaryGetString("Title")` → `CGPDFStringCopyTextString` (avoids
  `documentAttributes`, which threw and killed the helper; Extractors+Apple.swift:167-177; PDFMetadataTests.swift:6-24).
- P: `FPDF_GetMetaText("Title")`, nil if ≤ 2 bytes or empty (PDF+Portable.swift:77-84).
- `title ?? file-name stem` (Indexer.swift:580); the prompt turns an empty title into "none" (Model.swift:97-99).

### 2.7 Segments and rows (`Indexer.pdf`, Indexer.swift:572-626)
- `end = min(total, 5000)`, `unread = read.upperBound < end`. No pages, not a later step, nothing unread → `skipped`
  "no pages".
- textPages = no image; wordPages = textPages passing `hasProse`; imagePages = with image; garbledPages ⊂ imagePages.
- Embedding (only if wordPages or imagePages non-empty): `embedTexts(wordPages → document(title, text.prefix(4000)))`,
  `embedImages(imagePages, 280)`, `embedTexts(garbled → document(title, garbled.prefix(4000)))`.
- Insert order in one transaction: (1) garbled: `kind=page`, `modality=text`, `loc=page`, vector only, no excerpt, no
  FTS (:602-604); (2) text pages: `kind=page`, `loc=page`, `excerpt(text)`, FTS text, vector only if prose (:605-608);
  (3) image pages: `kind=page_image`, `modality=image`, `loc=page`, excerpt only if text non-empty, text (OCR or short
  layer) into FTS (:609-613).
- info (sorted-key JSON): `pages`=total; `scanned_pages` += imagePages (merged on later steps); `read_to`/`read_end`
  while unread.
- State/detail: `partial` "read to page {b} of {total}" | `done` "the first {end} of {total} pages" | `done` nil.
- Event note: "{n}/{total} pages, {k} as images[, {j} read by OCR]"; later steps "pages {a+1}–{b} of {total}"
  (:623-625).

### 2.8 Page numbers in results
- `segments.loc` = 1-based page. CLI "p. N" (main.swift:180); shell badge `p. ${trunc(loc)}` (results.js:31-32); reason
  "Matches the text on page N" / "Matches page N" (results.js:117-118); opens at the page when loc > 1 (results.js:75-79);
  preview via the `render` op at 1024 px (panel.js:307-309; SearchService.swift:266-281; PreviewImages.swift:16-17), a
  JPEG at quality 0.9 on A.
- The Mac app opens Preview searching a landmark word of the page (`Landmark.find`, SearchText.swift:156-170).

## 3. Office and rich text

### 3.1 `richText` (A, Extractors+Apple.swift:199-208)
- `NSAttributedString(url:, options: [.documentType: type], documentAttributes: nil).string`, no encoding option. docx
  `.officeOpenXML`, doc `.docFormat`, odt `.openDocument`, else `.rtf`.
- Errors are NSErrors, recorded `failed` with `"\(error)"`; an encrypted docx (OLE) fails with Cocoa's message.
- Parity risk: Cocoa writes U+FFFC for attachments and its own tab/newline layout for tables and lists.

### 3.2 Portable rich text (Docs+Portable.swift)
- docx: `asHTML(word/document.xml, paragraphs:["w:p"], breaks:["w:br","w:cr"], spaces:["w:tab"])` → `plainText`.
- odt: `asHTML(content.xml, ["text:p","text:h"], ["text:line-break"], ["text:tab","text:s"])` → `plainText` (:10-15).
- `asHTML` (:25-35): literal `</tag>` → `</p>`; regex `<tag\b[^>]*/?>` → `<br>` for breaks, " " for spaces.
- Missing part → `unreadable: no word/document.xml inside` / `… no content.xml inside`; not a zip → `unreadable: not a
  zip file`.
- RTF (:97-200): skip groups opening with `{\*` and the destinations fonttbl colortbl stylesheet info pict header footer
  headerl headerr footerl footerr listtable listoverridetable rsidtbl generator themedata colorschememapping datastore
  xmlnstbl latentstyles pgdsctbl filetbl revtbl mmathPr fldinst object. `par|line|sect|page|row` → "\n"; `tab|cell` →
  "\t"; emdash endash lquote rquote ldblquote rdblquote bullet → characters; `\ucN` skip count; `\uN` signed 16-bit,
  outside ±65536 dropped; `\'hh` Windows-1252; `\\ \{ \}` literal; `\~` space; raw CR/LF dropped; `\`+newline → "\n"
  (test PortableDocsTests.swift:45-51).

### 3.3 Zip
- A, Zip+Apple.swift: central directory, up to 64 KB comment search. Errors `zip64 files aren't read`, `damaged zip
  file`, `unknown compression in X`, `can't inflate X`. Encrypted entries left out. Methods 0 and 8.
- P: miniz through `FileReader` (Docs+Portable.swift:51-93), errors `can't read X`.
- Both check the declared size against `maxEntrySize = 64<<20` before allocating: `X is N MB, more than is read`
  (OfficeText.swift:331; Zip+Apple.swift:43-45; Docs+Portable.swift:83-85; PortableDocsTests.swift:34-43).

### 3.4 `OfficeText` (xlsx, pptx, ods, odp)
- OLE magic `D0 CF 11 E0 A1 B1 1A E1` → locked = "password-protected" (:13-14, 26-30), even an .xls renamed .xlsx.
- Output: `line()` appends line + "\n" unless `full` (`text.utf8.count >= 10_000_000`, checked before appending;
  :10, 311-325). `paragraph()` adds "\n" if non-empty and not already ending "\n\n". Result trimmed (:23).
- Tags matched by local name (after the last ":"; :306-308); attribute names starting ":" match any prefix (:399-421).
- Scanner: split at every `<`; CDATA raw; comments, `<?…>`, `<!…>` skipped; tag ends at the first `>` outside quotes.
  Entities amp lt gt quot apos, `&#…;`/`&#x…;` within 12 chars; unknown stay literal (:424-461).
- xlsx (:35-131): main part from the first `/officeDocument` relationship in `_rels/.rels` (default
  `xl/workbook.xml`); shared strings from the first relationship ending `/sharedStrings`, each `<si>` = concat of its
  `<t>` (no `<rPh>`; `<si/>` → ""). Sheets in `<sheet r:id>` order, only `…/worksheet` relationships; each emits
  `paragraph(); line(sheet name)`. Cells: `t="s"` → `shared[Int(v)]` or ""; `b`/`e` → ""; else `<v>` text; inline
  `<is><t>`. Cells trimmed, empty dropped, row = cells joined "\t", only non-empty rows. `<f>` ignored.
- pptx (:134-186): slides in `<p:sldId r:id>` order, only `…/slide`; each emits `paragraph()`, its drawing text, then
  the first `…/notesSlide` of that slide. `<a:t>` runs; `<a:br>` → "\n"; `<a:fld>` dropped; at each `</…:p>` the trimmed
  paragraph is emitted if non-empty.
- Relationship targets resolve relative to the part's folder; "/" from the root; `..` pops; `TargetMode="External"`
  skipped (:214-224).
- ods (:229-269): `<table:table>` → `paragraph(); line(table:name)`; cells and covered cells joined "\t"; boolean cells
  dropped; `text:p`/`text:h` in a cell joined " "; `text:s`, tab, line-break → " "; `dc:creator`/`dc:date` skipped,
  annotation text merged into the cell; `number-*-repeated` not expanded.
- odp (:272-301): `draw:page` → `paragraph()`; `p`/`h` → lines; `s`/`tab` → " "; `line-break` → "\n"; page-number,
  date-time, creator, date skipped; notes follow their page.
- Expected outputs: OfficeTests.swift:175-225.

### 3.5 HTML to text (`plainText`, Extractors.swift:71-87)
1. `(?is)<script\b.*?</script\s*>`, `(?is)<style\b.*?</style\s*>`, `(?s)<!--.*?-->`, `(?is)<head\b.*?</head\s*>` → " ".
2. `(?i)<(br|/p|/div|/li|/h[1-6]|/tr|/section|/article)\b[^>]*>` → "\n".
3. `<[^>]+>` → " ".
4. `&nbsp;`→" ", `&amp;` `&lt;` `&gt;` `&quot;` `&#39;` `&apos;`, `&mdash;`→—, `&ndash;`→–, `&hellip;`→…, by iterating a
   Swift Dictionary.
5. `&#(x[0-9a-fA-F]+|[0-9]+);` decoded; invalid scalar → " ".
6. `[ \t]+` → " ", `\s*\n\s*` → "\n", trim. Test RulesTests.swift:91-98.

### 3.6 `readText` (Extractors.swift:63-67)
- `String(contentsOf:usedEncoding:)` sniffs BOM, UTF-16/32 (and the xattr on macOS); else ISO Latin-1.
### 3.7 Word 97-2003 `.doc` (not a port; 2026-12-13)

The Swift sources read this type only with Cocoa on the Mac (3.1) and refuse it elsewhere (3.2), so there is nothing to port.
The owner's decision of 2026-12-13 is that the app does not depend on the Swift engine, so `docs` has a reader of its own,
`doc.rs` over `ole.rs`, written from Microsoft's open specifications (no GPL code) and run in the same worker as the other
types. Text only.

- Container ([MS-CFB]): header (signature, sector size 512 or 4096, mini cutoff 4096), the FAT from the header's 109 entries
  and the DIFAT chain, the directory (128-byte entries, scanned; the root's children found by its tree's links), the mini
  stream for streams under 4096 bytes. Streams used: `WordDocument`, `0Table` or `1Table` (the FIB's `fWhichTblStm`).
- Header ([MS-DOC] 2.5, the FIB): `wIdent` 0xA5EC, `nFib` at least 0xC1 (Word 97); `fEncrypted` (0x0100) is `password-protected`; `csw` 14, `cslw` 22, `cbRgFcLcb` at least 34; the lengths of the parts of the text
  (`ccpText`, `ccpFtn`, `ccpHdd`, `ccpAtn`, `ccpEdn`, `ccpTxbx`) at 0x4C, and the `Clx` at `fcClx`/`lcbClx` (0x1A2, 0x1A6). A file named `.doc` that is RTF, a zip or a web page is sniffed (first bytes) and read by that reader.
- Text ([MS-DOC] 2.9, `Clx`, `PlcPcd`, `Pcd`): property groups (`clxt` 1) skipped, then the piece table (`clxt` 2): positions
  and 8-byte pieces. A piece's `fc` has `fCompressed` in bit 30: set, one byte a character at `fc / 2`, Windows-1252 (0x80
  to 0x9F as the Windows marks); clear, UTF-16LE at `fc`. Read: main text, footnotes, endnotes, text boxes.
- Marks: 0x0D, 0x0B, 0x0C and 0x0E become a line end; 0x09 stays; 0x07 ends a cell's line (a second right after it, the row's
  mark, adds nothing); 0x1E is `-`; fields (0x13 code, 0x14 separator, 0x15 end) keep their result and drop the code, nested to
  256 levels (more are counted, not tracked), an unclosed field's code read as text at the end of its part; every other control and the C1 block are dropped.
- Limits and the oracle against Cocoa: `rust/DECISIONS.md`, "Intended differences".


## 4. Indexing

### 4.1 Swift schema (IndexStore.swift:109-141)
- `files(id, path UNIQUE, kind, size, mtime REAL, inode, device, state DEFAULT 'pending', detail, info JSON, indexed_at)`.
- `segments(id, file → files ON DELETE CASCADE, kind, modality, loc REAL, loc_end REAL, excerpt, vec BLOB 768×fp16)`.
- `fts5(name, body, original UNINDEXED, tokenize="porter unicode61 remove_diacritics 2 categories 'L* N* Co M*'")`,
  rowid = segment id. Schema version 5.
- Documents: kind `chunk`, `loc` = 1-based chunk; PDFs: `page`/`page_image`, `loc` = page. `loc_end` null.
- Every file has a `name` segment (modality none): FTS name = file name, body = folders relative to home
  (:458-463, 472-482).
- `addSegment`: modality 'none' without a vector; FTS `body = SearchText.normalized(text)`, `original = text` only when
  normalizing changed it (:438-456).
- `excerpt()` (Extractors.swift:136-142): first `limit*8` chars, `\s+` → " ", trimmed; cut to 240 + "…".
- Rust today: `contents`, `files` without `info`, `stretches(first_line, last_line, ordinal, vec_row)`
  (rust/crates/store/src/schema.rs:62-131); no segment kind, modality, loc, excerpt or info. Rust doc hits use
  `loc = ordinal+1`, `segment="chunk"` (rust/crates/app/src/search.rs:831-878).

### 4.2 Document chunks
- `text = DocExtractor.text(of:)` → `chunks(text, size:1800, overlap:200, limit: maxChunks+1)` → `read = (step ??
  0..<40)` clamped to `0..<min(count,5000)` (Indexer.swift:440-446).
- `chunks()` (Extractors.swift:107-132): `[ \t ]+` → " ", `\n\s*\n\s*\n+` → "\n\n", trim; window of `size` characters,
  cut at the last whitespace if more than `size/2` in (unless at the end); pieces trimmed, empty dropped; next start
  `end-overlap` (not ≤ start, else `end`), advanced to the next whitespace. Rust port: rust/crates/app/src/docchunk.rs:69-115.
- `Indexer.doc` (Indexer.swift:629-660): `total == 0` → `skipped` "no text"; title = file-name stem; vectors only for
  `hasProse` chunks; segments `chunk`, `loc = read.lowerBound+offset+1`; info `{chars (uncleaned Characters), chunks:
  end, read_to?, read_end?}` (replaced, not merged, on later steps); detail "read to chunk {b} of {end}" | "the first
  {end} chunks" | nil; note "{n} chunks" | "{n} of {end} chunks" | "chunks {a+1}–{b} of {end}", plus ", {k} for
  keywords only".
- `hasWords`: letters×4 ≥ other non-space, ≥ 1 letter. `hasProse`: also ≥ 4 words with a letter (SearchText.swift:37-56).

### 4.3 Prompts
- `Prompts.document(title:text:)` = `"title: {title, or none} | text: {text}"` (Model.swift:97-99) = Rust
  `query::prompts::document` (rust/crates/engine/src/query.rs:360-366), used by `stretch::prepare_document`.
- Query prompt `"task: search result | query: …"` (Model.swift:90).
- Cut at 2048 tokens when indexing, 512 for queries, `<bos>…<eos>` with eos kept (LlamaEmbedder.swift:60-66, 250-262).
- Fingerprint `"{model}@{rev7} {runtime} {dtype} | photo140 shot280 page280 frame70/3.0s audio30.0/25.0s"`
  (Model.swift:80-85; Worker.swift:25).

### 4.4 Limits and timeouts
- Pages 5000, chunks 5000, steps 30 pages / 40 chunks, 50 pages read whole (Model.swift:54-60). Office text 10M UTF-8
  bytes; zip entry 64 MiB; PDFium on Windows 4 GB. Rust doc cap `MAX_STRETCHES = 4096` (stretch.rs:9-11).
- Watchdog (Watchdog.swift:15-41), once a second: memory `min(8 GB, max(4 GB, RAM/2))`, 15 minutes per file
  (`Indexer.nowReading`, Indexer.swift:383-406). Writes `stopped-file.json`, emits "watchdog: …", `_exit(75)`. The next
  helper's `markStopped`: `partial` → `done` "The rest couldn't be read: it {why}", else `failed` "It {why}"
  (IndexStore.swift:423-433); why = "needed more than {N GB} of memory to read" / "took more than 15 minutes to read".

### 4.5 States and strings
- `unreadable: <why>`, `password-protected`, `.empty`/`.leftOut` as is (Extractors.swift:11-18). `leftOut` → `skipped`;
  other errors → `failed` with `"\(error)"` (Indexer.swift:466-480).
- Later-step errors (`stopReading`): `done` "read to {page|chunk} {place}, not after: {problem}"; note "stopped before
  {unit} {place+1}: {problem}" (Indexer.swift:531-538).
- Settings mapping (folders-core.js:34-46, 65-80; settings.js:242-261): "other type" → "of types RayDex doesn't read",
  "code or data file" → "code or data files", "excluded type" → "of the file types you skip", "inside a code project" →
  "inside code projects, where only screenshots count", "in the cloud, not downloaded" → "only in the cloud, not
  downloaded", "link or special file" → "links or special files". Skipped: "N skipped: {detail}"; failed: "N couldn't
  be read"; label "N left out".

## 5. Search (Searcher.swift, SearchService.swift)
- No document-specific formula. Per file `meaningW*max(z,0) + wordsW*coverage^1.5 (+1 kind hint)`, weights 1/2 (0.5/4
  for lookups); qualifies when `z ≥ 2.0` or coverage ≥ 0.5 (Searcher.swift:178-188).
- z = (cosine − that modality's mean; ≥ 20 rows, else overall) / global sd, floored 0.02 (:325-359). PDF text pages are
  modality text; rendered pages image.
- Scale rows (:79-84): a pdf row stops setting the scale when not a chunk, `info.pages > 50` and `loc > 30`; a doc row
  when a chunk with `loc > 40`.
- Best-z segment per file; the hit points at it if `z ≥ gate` or no keyword match, else at the keyword segment
  (:199-200).
- Snippet: `snippet(fts,1,'«','»','…',12)` or `SearchText.snippet(original)`, only when the matched segment is the one
  pointed at and contains «, cut to 400 chars; else the excerpt (:153-161, 227-239).
- Kind words: pdf pdfs paper papers → pdf; document documents note notes → doc; plus Bengali and Arabic (:416-426);
  "pdf", "document", "documents" are also stopwords (:370-380).
- Display: CLI "p. N" / "part N" (main.swift:178-189); shell: chunks no badge (results.js:27-41); "PDF · … · N pages[, R
  read so far]" / "partly read so far" (results.js:126-140); text preview for txt text md markdown mdown markdn html
  htm csv tsv log; else the stored passage via the `text` op (preview-core.js:11-19; panel.js:341-350).

## 6. Tests, evals, testbed
- Swift tests (Tests/DigUpKitTests): OfficeTests, LongFilesTests, PDFMetadataTests, PortableDocsTests, SearchTextTests,
  RulesTests; helpers TextPDF.swift (TextPDF, ScannedPDF), FakeEmbedder.swift.
- Evals (`path@a-b` = loc within [a,b]; main.swift:640-650): evals/synthetic.json (Annual notes 2026.pdf @1-3, Scan
  2026-09-14.pdf, long/Sailing log 2025.pdf @41 @66 @88 @100, long/Team notes 2026.md @41-1000, long/sensor readings.txt
  @139, Vector search notes.docx, Meeting notes.rtf, Tokyo itinerary.md, Groceries.txt); evals/multilingual.json (ar and
  bn PDFs @1-2, Bengali glyph-order pages, a docx, an rtf, txt, md).
- Testbed: scripts/make-testbed.sh:27-29 → scripts/testbed/make_docs.swift, make_long.swift, make_lang.sh/.swift;
  scripts/testbed/sample_real.py:65-69 clones 25 real PDFs and docx/doc/rtf/md/txt.
- Rust parity material: rust/crates/app/tests/fixtures/docs-swift.json, swift-protocol.json, fixtures/docs/.

## 7. Behaviour and bugs (reproduce, or list as an intended difference)
1. Named HTML entities are replaced by iterating a Swift Dictionary (random order per process): `&amp;lt;` → "&lt;" or
   "<" (Extractors.swift:80-82).
2. Numeric entities after named ones (`&amp;#39;` → "'"); `&#X41;` not decoded; tags stripped before entities
   (`&lt;b&gt;` survives as "<b>"); a bare `<` swallows text to the next `>`; an unclosed `<script>` is kept.
3. `\s*\n\s*` → "\n" removes every blank line from HTML, docx and odt text, which changes chunking.
4. An empty PDF `/Title` gives `title: none` on A but the file-name stem on P.
5. A page whose render fails is dropped even with some text.
6. On A, a lostLetters page under 200 characters that isn't accepted is OCR'd twice.
7. An image-embedding error leaves a `page_image` without a vector; the file is still `done`.
8. The OLE signature means "password-protected" for xlsx/pptx/ods/odp only; an encrypted docx gives Cocoa's NSError on
   A and "unreadable: not a zip file" on P.
9. `links.values.first(where:)` takes a Dictionary's "first" match (nondeterministic only with several).
10. The 10M cap counts UTF-8 bytes before each append (overshoots by a line); empty sheet names emit an empty line.
11. ods: `text:s` ignores `text:c`; repeats not expanded; annotations join the cell.
12. Every later document step re-reads and re-cuts the whole file (same result).
13. `readText` sniffs UTF-16/32; Rust skips a NUL in the first 8000 bytes as "not text", strips only a UTF-8 BOM, falls
    back to Latin-1: a UTF-16 txt differs.
14. `info.chars` counts uncleaned Characters; doc later steps replace info, PDF later steps merge it.
15. Swift caps documents at 5000 chunks with steps and `partial`; Rust reads all at once, cap 4096, "the first 4096
    chunks".
16. ICU `\s` and Rust `char::is_whitespace` disagree on U+000B and U+0085.

## 8. Port prerequisites in Rust
- Store: segment kind (page, page_image, chunk), modality, `loc` as page/chunk number, `info` JSON, excerpt (or
  computed), `partial` with read_to/read_end.
- An image encoder: the Rust `llama` crate is text-only (rust/crates/app/src/encoder.rs:120-140), though llama-sys links
  mtmd (llama-sys/build.rs:114-120).
- A PDF backend: PDFium matches P; PDFKit and Vision need bindings.
- A parity oracle per behaviour: A (PDFKit, Cocoa, Vision: the shipping Mac app) or P (PDFium and the hand-written
  readers, which a pure-Rust port can match byte for byte). OfficeText, HTML and chunking are the same on both.
