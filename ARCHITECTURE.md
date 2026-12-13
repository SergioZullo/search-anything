# Architecture

How the app works today, where it is going, and the limits it has to keep. Measurements are in
[docs/BASELINE.md](docs/BASELINE.md), reasons in [rust/DECISIONS.md](rust/DECISIONS.md), order of work in
[docs/ROADMAP.md](docs/ROADMAP.md).

## Words used here

- **Stretch**: a run of whole lines from a file, up to about 1,800 characters. The unit that is read, found and shown.
- **Vector**: 768 numbers that stand for what a stretch means. Two stretches about the same thing have close vectors.
- **Encoder**: the model that turns text into a vector.
- **Sync**: comparing the folders with the index to see what is new, changed or gone.
- **Owner**: the engine responsible for a file. Every file has exactly one.

## Today

```
 SwiftUI app (Mac)          Tauri shell (Windows, Linux; runs on the Mac)
 Sources/DigUpApp           shell/src-tauri (Rust), shell/ui (HTML, JS)
        │ links it                  │ starts it, JSON lines
        ▼                           ▼
 DigUpKit ◄──────────────── digup (Sources/digup)
 crawl, read, store, rank           index-service · search-service · estimate · download-model (the Mac app's)
        │
        ▼
 LlamaRuntime ─► llama.cpp (C++, Metal) ─► EmbeddingGemma 2
```

The engine is already separate from its windows: the shell only knows `digup` by its JSON lines. That is the seam the
rewrite uses.

## Where it is going

```
 Tauri shell: windows, tray, settings, folder watcher
   │ JSON lines, same protocol
   ├─► search-anything-engine (Rust) ── owns code, plain text, Office, web pages and rich text
   │     index    one at a time, in the background, ends when done
   │     search   small; loads the encoder when needed, ends when idle, starts again on the next search
   │     enhance  optional, only for folders that ask for it
   └─► digup (Swift) ── owns .doc, pictures, audio, video, until each is ported; then it goes
```

The shell gives each file one owner by its type: the Swift engine is started with `--exclude-ext` for every type the Rust
engine reads. A search asks both and merges what comes back.

| Owner | Types |
|---|---|
| Rust | code (code folders); `txt text md markdown typ`; `xlsx pptx ods odp html htm docx odt rtf` (the `docs` crate, each file read in a worker process of its own); `pdf` (the PDF reader, below) |
| Swift | `doc`, pictures, audio, video |

The second Rust row moves to Swift as a whole when the setting `documentsEngine` is `swift` (Settings file; both engines plan
again). A worker is the engine started as `extract <type>`: it is given the document as its open standard input (the indexer opened it without following a link and hashed it through a 64 KiB buffer, never holding it; a zip is read through `Read + Seek`, so a deck of 300 MB costs the worker a few MB), answers
with the text on stdout, uses at most 30 s of processor time (5 minutes by the clock) and at most 256 MB (what the indexing process
leaves of its limit; a file that needs more than is left waits), and ends with its parent. A kill costs one file, never the
batch: `failed` with a short reason only for what the file itself makes a reader do (too much processor time, the whole
memory cap, a crash), and pending, to be read later, for what the machine did.

A PDF (the Rust engine owns them unless the shell's `pdfEngine` setting is `swift`; `rust` is the default, so the app does not depend on the Swift engine) is read the same way, by a second program next to the
engine, `search-anything-pdf` (`search-anything-pdf <ms> <pdfium> <from> <to>`: the open file as standard input, one frame of
the pages on standard output, 30 pages a step). It is the only program that loads PDFium, and so the only one signed with
`scripts/pdf.entitlements` (library validation off, which a local signing identity needs to load a library of its own bundle);
the engine is signed with no entitlements and does not link the PDF crate.

Separate processes are kept on purpose. A crash while reading a strange file can't take the app down, and when the
process ends all of its memory, the model's included, goes back to the system.

### Models

Nothing is downloaded that the person didn't choose, and with nothing the app still indexes and finds files by their words
(DECISIONS 17). Settings → Models lists each download with what it adds, its size and its state; each has a switch.

| Model | Size | Adds | Needs |
|---|---|---|---|
| Text half (EmbeddingGemma 2) | 310 MB | "Find text by meaning": vectors for code, text, documents; the query's vector | |
| Pictures half | 555 MB | "Find photos and scanned pages": the Swift engine (pictures, sound, video, `.doc`) | text half |
| Qwen3.5-2B | 1.3 GB | "Summaries and document descriptions" | text half |

New installs have the two search halves on, as before, and the 1.3 GB model off; an install keeps what it has; flipping a switch
is the only thing that writes a choice. Off never deletes (Delete… does, after asking), and switching the text half off leaves what uses the descriptions' model as it was: the engine waits for the model and keeps what it wrote. All models are kept in RayDex's own folder. At start, before any download, the ones DigUp's Models folder has and ours lacks are hard-linked (else copied) into ours after their SHA-256 is checked; DigUp's folder is only read. One downloader (`models.rs`) fetches all
of them, one at a time, resumed, checked by size and SHA-256 before a file gets its name.

**Basic mode** (the text half off): the Rust engine writes the words of everything it owns and leaves the vectors owed; search
matches words. The Swift engine needs both halves and is not started without them, so pictures, sound, video and `.doc` are not
indexed, nor PDFs while `pdfEngine` is `swift` (not the default) nor Office files while `documentsEngine` is `swift`: the page says
which model brings them in.

### Crates (`rust/`)

| Crate | What it does | `unsafe` |
|---|---|---|
| `llama-sys` | bindings to `Vendor/llama`, generated | generated |
| `llama` | model, context and batch with one owner each; text in, vectors out | yes, all of it |
| `engine` | text: what kind of file it is, cutting, names, query words, scoring | no |
| `crawl` | walks the folders, applies the filters, says what changed | only reading macOS's "not downloaded" flag |
| `store` | the index: SQLite and the vector file | only mapping the vector file |
| `governor` | decides when work may happen and when it must rest | only asking the system about memory, power and heat |
| `pdf` | a PDF's pages through PDFium, and Apple Vision for the ones that are pictures; linked by the PDF reader only | only the Apple Vision calls |
| `search-anything-engine` | the program: commands and JSON lines, and the PDF reader (`search-anything-pdf`) | no |

A llama context may only be used by one thread. The types say so: they are neither `Send` nor `Sync`, and the compiler holds
the rest of the code to it.

### Indexing

```
 1. WORDS (no model)
 folders ─► crawl ─► filters ─► hash ─► known content? ─ yes ─► point the file at it. Done.
                                            │ no
                                            ▼
                              cut into stretches ─► one transaction: stretches and their words, no vectors yet;
                                  (2 files ready,      those meant to have one are listed as owed
                                   1000 files or 1,024 stretches a commit)
 2. MEANING                                                      │ the file can be found by its words from here on
                              owed stretches, read back from the index ─► encoder ─► one transaction: the vectors
                                                                              ▲        of whole contents
                                                                     the governor decides when
```

- **Filters**: presets (dependencies, build output, generated code, bundled web libraries), then **the app's ignore list**, then the folder's own
  list. Both lists are written like a `.gitignore` (`node_modules/`, `**/bin/`, `*.Designer.cs`, `!keep/`), and the later one wins. The app's list is
  in Settings and covers every chosen folder and everything below it, documents included. What git ignores is left out too, unless switched off for
  a folder; then comes the list of file types when one is chosen. Adding a line takes the files it covers out of the index; the files
  themselves are never touched. Settings shows how many files each choice removes *before* anything is indexed. Both engines get the same lists.
- **Same content, read once.** Files are keyed by a BLAKE3 hash of their bytes. A copy costs a row, not a trip through
  the model.
- **Only what changed.** The watcher passes on the paths that changed, and only those are looked at. Every folder is read
  again when the app starts, when the system says it dropped events, and when the person asks.
- **Words first, meaning later.** A file is found by its words as soon as its words are committed, long before the encoder
  has read it. The two stages are two commits: a file's words are in one or none, and a content's vectors are in one or
  none. Breadth first: the words stage runs over every file waiting before the meaning stage starts, and a file that turns
  up while the meaning stage works is read first; a file a person just changed goes through both stages ahead of the rest.
  The encoder is loaded only by the meaning stage.
- **What "owes a vector" means.** A stretch written without a vector is listed in the `owed` table (per stretch, keyed by
  content, so copies share the debt). A stretch with no vector and no row there has none by design (text with too few
  words). The meaning stage takes the text from the index, as it was cut, not from the file, so the file is read once and an
  edit in between can't put other text under the words; the edited file is simply pending again. A debt counts only if it
  names a stretch that exists and has no vector, in a content some file points at: a trigger on `contents` takes a content's
  debts with it (so an older engine's purge can't leave any), and a writer deletes any it finds when it opens. A content the
  encoder refuses is deleted whole, words included, so a copy that comes later is read again and refused again.
- **Restarts.** A restarted process that goes over the memory limit again is stopped unless it made progress first: files
  whose words were committed count while reading, contents whose vectors were committed count while encoding.
- **Interrupted at any moment**, the index is whole and ends up as an uninterrupted run would leave it.
- **A folder is done** (what the structure and purpose levels wait for) when no file waits to be read and no content owes a
  vector.

### Limits

One part, the **governor**, is asked before every batch. Nothing else decides when to work.

| What | Limit |
|---|---|
| Memory, indexing | 400 MB by default, can be changed. Checked after every batch; over it, the file is finished, the process ends and a fresh one goes on |
| Memory, search idle | the process ends 2 minutes after the last search. Dropping the encoder isn't enough: about 110 MB stays with the process (measured 2026-12-11) |
| Memory, search in use | the encoder (about 190 MB; opened for queries at a context of 512 tokens and 1 text, as in Swift, where the indexer's is 2048 and 16); vectors are a mapped file the system can drop |
| Processor | 2 threads by default. The indexer is started capped at QoS utility (`taskpolicy -c utility`), which also covers the threads llama.cpp makes; the thread that encodes stays at utility, only the one that reads files goes to background (DECISIONS 10) |
| Graphics | the share of time it may work: Quiet 25%, Balanced 50%, Full 100%. After a batch that took *t*, it rests. Only the meaning stage uses the chip: reading and cutting files takes no share and is asked of the governor every 64 files |
| When | not on Low Power Mode, not when the Mac is hot, on battery only if allowed and above 20%, within chosen hours |
| New and edited files | pass the hours, Low Power and battery rules at the Quiet share, up to 2 minutes of graphics work an hour. Never memory or heat |
| Waiting | the model isn't kept in memory through a wait: the process ends and a fresh one waits before loading it |
| Queues | words: 2 files ready, 7 handed to the reader, a commit of at most 1,000 files and 1,024 stretches (5 s at most); meaning: at most 64 contents and about 1,024 stretches loaded at a time, 1 commit being written. Contents of fresh files remembered: 10,000 |
| One file | 1 MB of code; past it, left out and said so |

### Storage

A folder of its own, never DigUp's:

- `engine.sqlite`: files, contents, stretches with a full-text index, and `owed` (the stretches waiting for a vector). WAL; one
  writer. An index made before `owed` existed has all its vectors: opening it makes the table, empty, and changes nothing else
  (no version step, so a search can read it before an indexer has run).
- `symbols.sqlite` (only where the structure level is on): outlines by content hash and outline version, with a full-text index of
  their own. Deleting it switches the level off; nothing in `engine.sqlite` points at it.
- `summaries.sqlite` (only where the purpose level is on): one sentence and an f16 vector per method, keyed by content hash,
  language, outline version, the method's place in its outline, the model's SHA-256 and the prompt's version. Same rules as
  `symbols.sqlite`: its own lock, set aside when damaged, deleted when the level is off everywhere.
- `vectors.f16`: one fixed-size row per stretch, only ever added to; rows no longer used are reclaimed by writing a new file
  and swapping it in. Mapped for reading, so it isn't a copy in memory.

SQLite is the truth. If the two disagree after a crash, rows past the last one SQLite knows are cut off.

### Enhanced index

Off by default, switched on per folder, after the normal index of that folder is done. The two levels are separate switches.

1. **Structure.** tree-sitter reads each file into symbols: namespace, class, method, base types, attributes, doc comments, lines.
   C#, TypeScript, JavaScript, Python and Rust first. No model, so it is quick. Search then knows that
   a stretch is the body of `OrderService.Cancel`, and that `OrderService` implements `IPriced`.
2. **Purpose.** A small language model on this computer (Qwen3.5-2B, on the graphics chip) writes one sentence on what each method
   of three lines or more does, from the method's code and its class's name and comment. The sentence gets a vector of its own, so
   "where do we decide if an order can still be cancelled" finds a method that never says so. Search uses it only to re-rank:
   when asked (`purpose: true`) the best 50 code hits are ordered by `score + 2 x cosine(query, best sentence of a method that
   overlaps the hit)`. It never adds a hit. Needs the structure level; its pass goes after that one's, and the model and the encoder
   are never loaded together (generate, let go, then embed).

Both write rows of their own, keyed by content hash, in files beside the index (`symbols.sqlite`, `summaries.sqlite`). Nothing existing changes, so search works before, during
and after, and switching a level off just deletes its rows. A summary is made again only when its content's hash changes.
The language model and the encoder are never loaded together, and both go through the governor. What a summary says is a
guess by a model: it is used for finding and is labelled as such wherever it is shown.

The model (1.3 GB) is downloaded by the app, once, only when a person switches it on in Settings → Models or switches descriptions on for a folder or for the documents (which switches it on): from a pinned address, with limits on connecting, speed and time, resumed after a restart, stopped when the app quits, and given its name only after its size and SHA-256 are checked. A model that fails on several methods in a row stops the level for that run without counting against any file.

A third level, **Describe documents**, is off by default and needs neither of the two above. After the words and the meaning of the
documents' index are done, the same model writes one or two sentences on what each document is about, from the start of its text,
in the document's own language (text only; the picture file is not used). The sentence is stored as one more stretch of the document
(`first_line = 0`), so it is found by its words at once and by its meaning once the meaning stage has embedded it, and a hit on it
says "Matches its description". It reuses the purpose level's model file, governor shares and stop flag, never runs with the encoder
loaded, goes away with its file, and all of it is deleted when the setting is switched off. See DECISIONS 16.

### Preview

The shell checks and reads the file itself (at most 512 KB). A small process of its own colors it, because the coloring library can loop for ever on
some lines and only a process can be stopped from outside: 225 ms for the first answer, 2.3 s for a long file, then plain text. It leaves after a
minute without previews and gives its memory back. The shell sends the page lines of colored spans, with the
matching lines lit. Files past the limit show the matched part. Markdown is laid out; HTML from a file is shown as code and never run.

### Opening

Double-click and Open use, in order: the app chosen for that file type, the chosen code editor (at the line), the system's default.
"Open With…" lists the apps the system knows for the file.

## What can't be all Rust

- llama.cpp is C++ behind `llama-sys`.
- The windows are HTML, CSS and JavaScript drawn by the system's web view.
- Text in screenshots is read by Apple's Vision, called from Rust.
