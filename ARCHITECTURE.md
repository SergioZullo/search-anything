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
 crawl, read, store, rank           index-service · search-service · estimate · download-model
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
   ├─► search-anything-engine (Rust) ── owns code and plain text
   │     index    one at a time, in the background, ends when done
   │     search   small; loads the encoder when needed, ends when idle, starts again on the next search
   │     enhance  optional, only for folders that ask for it
   └─► digup (Swift) ── owns PDF, Office, pictures, audio, video, until each is ported; then it goes
```

The shell gives each file one owner by its type: the Swift engine is started with `--exclude-ext` for every type the Rust
engine reads. A search asks both and merges what comes back.

Separate processes are kept on purpose. A crash while reading a strange file can't take the app down, and when the
process ends all of its memory, the model's included, goes back to the system.

### Crates (`rust/`)

| Crate | What it does | `unsafe` |
|---|---|---|
| `llama-sys` | bindings to `Vendor/llama`, generated | generated |
| `llama` | model, context and batch with one owner each; text in, vectors out | yes, all of it |
| `engine` | text: what kind of file it is, cutting, names, query words, scoring | no |
| `crawl` | walks the folders, applies the filters, says what changed | only reading macOS's "not downloaded" flag |
| `store` | the index: SQLite and the vector file | only mapping the vector file |
| `governor` | decides when work may happen and when it must rest | only asking the system about memory, power and heat |
| `search-anything-engine` | the program: commands and JSON lines | no |

A llama context may only be used by one thread. The types say so: they are neither `Send` nor `Sync`, and the compiler holds
the rest of the code to it.

### Indexing

```
 folders ─► crawl ─► filters ─► hash ─► known content? ─ yes ─► point the file at it. Done.
                                            │ no
                                            ▼
                              cut into stretches ─► encoder ─► one transaction: words + vectors
                                  (queue of 2 batches at most)        ▲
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
- **Interrupted at any moment**, the index is whole: a file's words and vectors are written together or not at all.

### Limits

One part, the **governor**, is asked before every batch. Nothing else decides when to work.

| What | Limit |
|---|---|
| Memory, indexing | 400 MB by default, can be changed. Checked after every batch; over it, the file is finished, the process ends and a fresh one goes on |
| Memory, search idle | the process ends 2 minutes after the last search. Dropping the encoder isn't enough: about 110 MB stays with the process (measured 2026-12-11) |
| Memory, search in use | the encoder (about 190 MB); vectors are a mapped file the system can drop |
| Processor | 2 threads by default. The indexer is started capped at QoS utility (`taskpolicy -c utility`), which also covers the threads llama.cpp makes; the thread that encodes stays at utility, only the one that reads files goes to background (DECISIONS 10) |
| Graphics | the share of time it may work: Quiet 25%, Balanced 50%, Full 100%. After a batch that took *t*, it rests |
| When | not on Low Power Mode, not when the Mac is hot, on battery only if allowed and above 20%, within chosen hours |
| New and edited files | pass the hours, Low Power and battery rules at the Quiet share, up to 2 minutes of graphics work an hour. Never memory or heat |
| Waiting | the model isn't kept in memory through a wait: the process ends and a fresh one waits before loading it |
| Queues | 2 batches ready, 1 being written |
| One file | 1 MB of code; past it, left out and said so |

### Storage

A folder of its own, never DigUp's:

- `engine.sqlite`: files, contents, stretches with a full-text index. WAL; one writer.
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

The model (1.3 GB) is downloaded by the app, once, only when a person switches descriptions on for a folder: from a pinned address, with limits on connecting, speed and time, resumed after a restart, stopped when the app quits, and given its name only after its size and SHA-256 are checked. A model that fails on several methods in a row stops the level for that run without counting against any file.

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
