# Roadmap

A phase is done when its checks pass on this Mac and the orchestrator has rerun them.

## 0. A safe fork

- [x] The app no longer looks for updates at the original's address. Before, a build offered DigUp's releases as its
      own updates, and taking one would have replaced the fork.
- [x] Its own name, identifier and data folders. Started as the Finder starts it: every helper gets `--index`, DigUp's files
      unchanged. Still to see on screen: the update controls are hidden.

## 1. The Rust engine, code and plain text

- [x] Spike: the same vectors from Rust (cosine 1.000000, 252 MB against 882 MB)
- [x] Spike: tree-sitter reads modern C# without errors
- [x] `llama-sys`, `llama`: vectors equal to Swift's (worst cosine 0.99999987 on Metal), peak 252 MB. Audited; three ways to make the C library abort found and closed
- [x] Cutting, text normalization, name lookup: 2,580 stretches of 393 real files equal to Swift's, and 60,090 calls on made-up texts (four different sets) without a difference
- [x] Crawl with patterns, presets, the app's ignore list and file types: `~/Source` in 0.8 s and 49 MB, 59,912 files to read (the original: about 10 s, 64,184)
- [x] Storage, same content read once: 450 forced kills, 500 random damages, keyword and vector order equal to Swift's, two audits (16 problems fixed)
- [x] The governor: rules tested with simulated time and readings. Real load still to be measured on a real run
- [ ] `index` and `search` over JSON lines. Built: 41 of 41 code and 20 of 20 document questions with Swift's files in Swift's order; 393 files in 210 s and 215 MB (Balanced, model busy 47%), 95 s and 259 MB (Full), against 121 s and 886 MB. As a service 215 s. First question 0.55 s with the model load, later ones 0.03 to 0.05 s. Audited: 15 findings, being fixed
- [ ] The shell starts it for code and text. Built, unit-tested (249 tests): two engines, one list, ignore list for Swift's files, settings commands. Open: fewer stops of the Swift engine, packaging, a live run

### The final test, once everything is built (agreed with the owner on 2026-12-11)

Reported by agents or only simulated so far, to be seen by the orchestrator on the finished app:

Run on 2026-12-11/12 by a test agent, all hidden, at utility priority, on scratch folders. The bundle's shell froze at every start
(two locks of `status` in one statement), so these ran on a copy with that line split; the freeze and a second one found by review
are fixed since. The final bundle, measured hidden for 15 minutes while indexing 3,345 code files: the whole app 8.9% of one core
mean, 14% max; footprints: shell 24 MB, indexer 213 MB, searcher 4 MB between questions. A document question and a code question
answered through the hidden window. Idle, after a small index finished: no helper running, the app alone 26 MB and 0.00% of a
core by `ps` over 10 minutes (117 samples).

- [x] A question while indexing: Balanced 5.1 s on a cold file cache (0.56 s warm), Full 0.64 s; later questions 0.00 to 0.02 s
- [ ] `preview_worker` hang test: 4 of 14 runs fail under load (a stuck file is answered at 225 ms by design, the test allows 300; 302 to 327 ms
      seen). Not a product fault; the limit is the owner's call (proposed: 450 ms, or count from the request). An engine queue test
      (`supervise.rs`) failed once under load and passed three reruns
- [x] Code search on a realistic folder: the C# eval (above) and an hour on a big source tree
- [x] The ignore list and Swift: 620 matching folders pass exactly 500 `--exclude`; at 21,061 folders none are passed and hits are
      filtered after; nothing ignored shown in either
- [ ] A restart over the memory limit with the real model: not reachable with real data (peaks 224 to 264 MB, lowest limit 300 MB);
      covered only by the fake-encoder tests
- [x] `kill -9` of the index service five times: counts equal an uninterrupted run, `integrity_check` ok. A search during compaction: no
      error, longest 0.4 s. Another model's index: set aside and rebuilt (set-asides now kept to two of each kind). Read-only index:
      search works, indexing says why. A code folder taken away and back: kept, nothing re-encoded
- [x] The whole app, hidden: one merged list, the ignore list holds on PDFs, nothing left 1 s after quitting, SIGTERM or `kill -9`.
      Footprints: shell 33 to 45 MB, Rust indexer 192 to 229 MB, searcher 168 MB while answering. The Swift indexer peaked at 875 MB on
      520 small PDFs (the original engine, outside the 400 MB limit of the Rust side)
- [x] Idle: 0.21% of one core for the whole app. An hour on a big source tree: indexer mean 10.2% of a core, max 29%, memory 245 MB
      mean, 264 MB max. Indexing did not finish in the hour
- [x] Found and fixed after: removing a folder re-indexed the whole side (a porting fault; Swift prunes by path prefix); dev runs wrote
      logs to the app's real log folder; set-asides and logs had no limit (now two of each kind, 5 MB per log)
- [ ] Left on purpose: the method-summary download from the real address was never run; the Settings page never seen on screen; three
      tiny races accepted after review (a status line can show an older state for an instant, a stop between the final checksum and the
      rename is not heard, two processes rotating one log can lose the `.old`). Also known: release builds abort on a panic, so the
      guard that turns a panic in the download thread into a failed state only works in debug builds; a method file that stays
      unreadable makes every start walk the index again (bounded, governed); loading the summary model (a few seconds) can't be
      interrupted
- [ ] On screen, with the Mac unlocked: search, previews, Open With, Settings, first start
- [x] Clean up, 2026-12-12: build folders of `rust/` and `shell/src-tauri/` (29 GB), `.build`, `.dev/` except `eval-cs-purpose` (the C# eval's
      index with its method summaries, kept for the held-out run once the owner approves the questions) and `models/` (the Qwen3.5-2B
      file it needs), the agents' scratch folder, the progress and test folders in `$TMPDIR`, `Vendor/llama-build` and
      `Vendor/cmake-venv` (`scripts/build-llama.sh` makes them again). The shipped helpers have no debug symbols (`strip -S` in
      `package-mac.sh`; the shell was already stripped)
- [ ] The shell's tests leave temporary folders behind (`search-anything-preview-*`, `-places-*`, `-settings-folder-*`, `-editors-*`:
      2,100 of them, 47 MB, after one night)

**Done when**: code evals no lower than Swift's (41 queries: first place 0.95); indexing peaks under 400 MB; an open, idle app uses under
1% of one core; killing it at any moment leaves an index that opens.

## 2. What you see
- [ ] (built, page and commands; to see live) An ignore list for the whole app in Settings, written like a .gitignore, and one per folder; it must also hold for PDFs, pictures and the rest the Swift engine reads
- [ ] File types to read, per folder, with counts before indexing
- [x] Preview with colors, Markdown laid out, Format for JSON and CSS. Colored in a process of its own that can be stopped. To see in the real app. Open: HTML, Markdown and Vue files holding one kind of JavaScript comment show without colors
- [x] App per file type, "Open With…", EazyMD, editors found when the app is opened from the Finder. To see in the real app

## 3. Enhanced index

- [x] An eval on real C# (40 questions, structure and purpose, half held out), kept out of git; the owner approves `evals/csharp.local.md`. Baseline of the plain index, Rust and Swift identical: R@1 0.38, R@10 0.68 (structure 0.60 / 0.85, purpose 0.15 / 0.50). Indexing that solution: Rust 582 s at 261 MB, Swift 587 s at 893 MB. `scripts/eval.py` scores Rust indexes by Swift's rules; on the code testbed outside any repo both engines score 1.00 (the 0.95 came from Swift skipping a testbed inside an ignored folder)
- [ ] Structure: the reader (`outline`, done and checked: 47,351 files of `~/Source`, median 0.27 ms, 15 with syntax errors), then `symbols.sqlite`, the catch-up pass and labels on hits (built, audited twice, fixed, checked 2026-12-11; switch per code folder, off by default). A keyword channel on symbols was built and measured worse on the owner's eval; it stays off. Off by default; the parity tests stay as they are
- [x] Compare small language models (Qwen3.5 0.8B and 2B): the owner chose 2B (DECISIONS 14). Text generation in `llama` audited; fixes under way. Still to do: summaries on the owner's C# eval
- [x] Purpose: one sentence per method by Qwen3.5-2B, used to re-rank the code top 50 (built; off by default, per code folder, only with the structure level on; the model is downloaded only when a folder switches it on). Measured on the tune split with the finished code and a real pass (2026-12-12): R@1 7→8, R@5 11→15, R@10 13→16 of 20 at W=2, none worse (structure 0.60/0.70/0.90 → 0.70/0.90/0.90, purpose 0.10/0.40/0.40 → 0.10/0.60/0.70); flag off the full set stays R@1 0.38, R@5 0.57, R@10 0.68. A pass over the C# solution: 3,293 methods, 71 minutes at Balanced, 208 to 218 MB, 7.4 MB of summaries. Held-out is not looked at until the owner approves the questions

**Done when**: it does better on that eval than the plain index. If a level doesn't, it isn't shipped.

## 4. Performance

- [x] Words before meaning (2026-12-12): every file is first found by its name and words, and vectors follow in a second stage. On a 439-file tree, all files found by their words in 2.0 s instead of 357.5 s, at the same memory; meaning done at the same time as before. Audited twice; the waiting count and the owed list measured on 300,000 owed stretches (92 ms → 1 ms per list)
- [ ] Results not read yet are marked "Not read yet"
- [ ] A file that is searched for is read next
- [ ] Names show while the listing is still running
- [ ] Getting the most from Apple chips, measured in this order: share of time the encoder is busy, tokens/s against batch size (vectors must stay the same), graphics load and power (`sudo powermetrics`), search time, Qwen summing up several methods at once
- [ ] Shorter vectors (256) and 4-bit weights, judged on the C# eval
- [ ] Defaults for Quiet and Balanced from measured graphics load (needs `sudo powermetrics`)
- [ ] Two weeks of use: memory over time, work done per day

## 5. The rest of the files

PDF and Office documents, each moved to Rust with its evals. Pictures, screenshots, sound and video stay with the Swift
engine (the owner's decision, 2026-12-13), so the Swift engine stays too.

Documents first (planned 2026-12-13; spec in [DOCUMENTS-PORT.md](DOCUMENTS-PORT.md)). A file type belongs to one engine,
by extension, and moves to Rust only when Rust does everything Swift does for it; a setting sends documents back to Swift.
Portable readers first, Mac-only extras behind a platform switch. Every reader runs in a worker process with a time limit
and a memory cap inside the indexing budget.

- [ ] 0. The oracle: the testbed indexed by Swift, every segment dumped (kind, page, text), the synthetic and
      multilingual evals scored. Parity is checked against it
- [ ] A. xlsx, pptx, ods, odp, html: the same Swift code on every platform, so byte-equal text. Built 2026-12-13: the
      `docs` crate, each file read in a worker process (30 s, 96 to 256 MB), owned by Rust unless `documentsEngine` is
      `swift`. Unticked until the oracle and the evals are run
- [ ] B. docx, odt, rtf, doc: the portable readers differ from Cocoa's text on the Mac, an intended difference
      shown with evals before and after. Built 2026-12-13 as A is. `.doc` (Word 97-2003) no longer stays with Swift (the owner's
      decision, 2026-12-13: the same on every platform, and lighter than Swift's full model): a Rust reader of the compound file and the piece table
      (`rust/crates/docs/src/doc.rs`, `ole.rs`), text only, in the same worker; owned by Rust unless `documentsEngine` is
      `swift`. Oracle against Cocoa on textutil's samples: see DECISIONS. Unticked until the evals are run
- [ ] C. PDF (read by the Rust engine by default since 2026-12-13, the owner's decision: lighter, and the same on every platform; Swift keeps pictures, sound and video; `pdfEngine` = `swift` still gives them back), all or nothing: PDFium (pinned chromium/8086) for text, titles and renders; pages in the index; scanned and
      garbled pages embedded as pictures (the model's image half, measured against the memory limit first); Apple Vision OCR
      on the Mac; per-kind scoring as Swift does
- [ ] D. A level that describes documents and pages with Qwen3.5-2B and its vision file: off by default, downloaded only
      when switched on (668 MB, the owner approves), shipped only if it beats the plain index on the evals.
      Text half built 2026-12-13 (DECISIONS 16, setting `describeDocuments`, no control yet): the picture half, and the evals
      that decide whether it ships, are still to do.
      OCRia-nano was looked at and set aside: no llama.cpp support, and a licence that limits commercial use

Pictures, screenshots, sound and video stay with the Swift engine (the owner's decision, 2026-12-13: it already runs on
Linux and Windows through its portable path with ffmpeg). Live work:

- [ ] E. Check that the Swift engine's Linux package indexes and searches the testbed's pictures, audio and video (build
      it in a container)
- [ ] F. Worth doing whatever happens: a Rust `estimate` for setup, in place of the flat 0.31 s a file, with Swift's
      per-kind costs. Durations of sound and video by ffprobe on Linux and Windows; on the Mac, Spotlight or Swift's
      own `estimate` is still to be chosen ([MEDIA-PORT.md §9.12](MEDIA-PORT.md#912-estimate-and-speed))
- [ ] G. Worth doing whatever happens: the `speed` check from the Rust engine (today it is `digup speed --model`, Linux and
      Windows only). Rust can time the text model alone; pictures and sound need the image and audio half, which stays
      with Swift, so whether to time text only or keep Swift's check is still to be chosen
- [ ] H. Worth doing whatever happens: `.doc` read by a Rust reader (in progress)

**Parked**, for the day Swift does not work on Linux or Windows in practice: moving media to Rust, planned in
[MEDIA-PORT.md](MEDIA-PORT.md). Its meaning would come from a media worker, the one process allowed past 400 MB (the whole
model, about 870 MB), run only while media is embedded and never beside the text encoder; ffmpeg would decode on every
system, the Mac included. Its slices, in order ([§11](MEDIA-PORT.md#11-slices)):

- M0. The oracle: the testbed's media indexed by Swift (the Mac path), every segment, info and vector dumped, the media
  tags of both evals scored
- M1. mtmd bindings and the media encoder: picture and sound vectors equal to Swift's reference vectors (≥ 0.999)
- M2. Index schema 3 (modality, segment, seconds, info, media debts) and meaning centred per modality, text results
  unchanged
- M3. The media worker and pictures through ffmpeg, words first and meaning after; the crawl rules for media
- M4. Screenshots: OCR with Apple Vision on the Mac, in the PDF reader's process
- M5. Sound: 30 s windows, silence dropped
- M6. Video: a frame every 3 s or so, repeats dropped, and its sound; the cost of decoding measured
- M7. Previews of pictures and video from the Rust engine (`estimate` and `speed` are F and G above)
- M8. The switch per kind (`picturesEngine`, `audioEngine`, `videoEngine`) and Rust by default, with the evals
- M9. Swift removed: its engine, the SwiftUI app, its build and CI steps, the tests that read Swift sources, and the Mac
  clipboard copy moved into the shell
