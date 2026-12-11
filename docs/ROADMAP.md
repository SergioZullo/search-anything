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

- [ ] A question while indexing runs, Balanced and Full
- [ ] `tests/preview_worker.rs` failed once of four with load 6 (a 1 s budget for coloring); rerun on a quiet Mac, and if it fails there it is a fault, not timing
- [ ] Code search on a realistic folder (on 2 tiny files Rust and Swift both find nothing: inherited, check it holds on real ones)
- [ ] A Swift search hidden by the ignore list: the 500-folder and 20,000-folder limits of what is passed to Swift
- [ ] A restart over the memory limit with the real model
- [ ] `kill -9` of the service in the middle, five times; a search during compaction; another model's index; a read-only index folder; a code folder taken away and brought back
- [ ] The whole app, hidden: both engines, one list, the ignore list on PDFs, footprints, nothing left after quitting or `kill -9`
- [ ] An open, idle app under 1% of a core; a big folder for an hour with memory recorded
- [ ] On screen, with the Mac unlocked: search, previews, Open With, Settings, first start
- [ ] Clean up, last of all (asked for by the owner): build folders of `rust/` and `shell/src-tauri/` down to the one release app, `.build`, everything in
      `.dev/` (it holds copies of private files), the agents' scratch folder, the `search-anything-*.progress` files in `$TMPDIR`, what `Vendor/` only needs to build. Only things this project made;
      never `~/Library/Application Support/DigUp`. About 21 GB on 2026-12-11. The shipped programs without debug symbols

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
- [ ] Purpose

**Done when**: it does better on that eval than the plain index. If a level doesn't, it isn't shipped.

## 4. Performance

- [ ] Shorter vectors (256) and 4-bit weights, judged on the C# eval
- [ ] Defaults for Quiet and Balanced from measured graphics load (needs `sudo powermetrics`)
- [ ] Two weeks of use: memory over time, work done per day

## 5. The rest of the files

PDF, Office, pictures and screenshots, audio, video, each moved to Rust with its evals. Then the Swift engine and the SwiftUI app are removed.
