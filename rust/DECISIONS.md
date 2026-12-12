# Decisions

Newest last. **Settled** means the owner said so. **Proposed** means it is the plan until the owner agrees.

| # | Decision | Status |
|---|---|---|
| 1 | One app for every system: the Tauri shell. The SwiftUI app is retired when the shell matches it on the Mac. | Settled 2026-12-11 |
| 2 | The Rust engine reads code and plain text first. The Swift engine keeps PDFs, pictures, audio and video until they are ported. | Settled 2026-12-11 |
| 3 | Mac first. Code stays portable; Windows and Linux are switched on later. | Settled 2026-12-11 |
| 4 | The enhanced index has two levels, structure and summaries by a local model. Both are optional per folder, run in the background, and search works the same while they run. | Settled 2026-12-11 |
| 12 | Structure is kept in `symbols.sqlite`, its own file, keyed by content hash and outline version, with its own full-text table and no vectors. The audited store doesn't change, the keyword statistics Swift parity rests on don't move, and switching off is deleting a file. The switch per code folder is `enhance: {structure, purpose}` in the crawl config's code folder and in the app's settings. A search channel on symbols stays off by default until the C# eval approved by the owner shows it does better | Settled 2026-12-11 |
| 13 | Text generation (`llama::Generator`) picks each token greedily in Rust: no llama.cpp sampler and no grammar, since the grammar sampler can abort or throw across the C boundary (llama-grammar.cpp:939, 948). Same input, same output. No kept prompt prefix: Qwen3.5 has recurrent memory and the measured gain was 3–5% on the GPU. The model must use the ChatML template with thinking off, or `open` refuses it. Text from a person never becomes a special token: a span spelling one (`<think>`, `<tool_call>`) is split and read as plain text, and `<think>`/`</think>` end any answer. A C++ exception out of `llama_decode` would still end the process: sizes are bounded and models pinned by SHA-256, and only a child process could contain it (audit, 2026-12-11). On the GPU the 2B model peaks at about 205 MB of footprint (context 2048); on the processor alone it needs about 1.5 GB, over the 400 MB limit, so processor-only summaries need the owner's decision. Measured 2026-12-11, M1 Max | Settled 2026-12-11 |
| 14 | Summaries (the "purpose" level) use Qwen3.5-2B Q4_K_M, Apache 2.0: `unsloth/Qwen3.5-2B-GGUF` at revision `f6d5376be1edb4d416d56da11e5397a961aca8ae`, file `Qwen3.5-2B-Q4_K_M.gguf`, 1,280,835,840 bytes, SHA-256 `aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223`. Downloaded only when the person switches summaries on for a folder, never at first launch. On 20 classes written for the test it gave 18 right and 2 vague answers and ignored both planted instructions; the 0.8B model obeyed one in 3 of 4 prompts. On the GPU it peaks at about 205 MB, 0.5 s a class | Chosen by the owner 2026-12-11 |
| 15 | The purpose level is one sentence per method (three lines or more; C# first) in `summaries.sqlite`, its own file beside `symbols.sqlite`: rows keyed by content hash, language, outline version, symbol ordinal and line span, with the model's SHA-256 and the prompt's version, the text capped at 600 characters and an f16 vector. It is switched on per code folder, only where the structure level is on, and off by default. Its pass goes after the structure pass and never with the encoder loaded: the encoder is let go, the model is loaded (graphics chip only; with the processor alone or no chip the level doesn't run and says why once), methods are described in governed batches, the model is let go, the encoder is loaded and the new sentences are embedded. Search re-ranks the code side's best 50 by `score + W x cosine(query, best sentence of a method whose lines overlap the hit)`, W = 2 (`PURPOSE_WEIGHT`, the one constant). Confirmed on the tune split of the owner's C# eval (20 questions, 10 tagged structure and 10 purpose) with the finished code and a pass of the real model, 2026-12-12; without the flag R@1 7, R@5 11, R@10 13 of 20 (MRR 0.43); W=1: 8, 14, 16 (0.53); W=2: 8, 15, 16 (0.54); W=3: 8, 16, 16 (0.55). W=3 is one question better at R@5 on 20; W=2 is kept as the one measured offline first, and the held-out split is not looked at until the owner approves it. By tag at W=2, structure R@1/5/10 6/7/9 to 7/9/9 and purpose 1/4/4 to 1/6/7 of 10; never adds a hit, never uses a class-wide range, a hit with no sentence keeps its score. Only when the request has `purpose: true` and `summaries.sqlite` is there; otherwise replies are byte for byte what they were. Settings shows the cost before switching on: the 1.3 GB model download (once) and "about N hours in the background" = methods x 0.84 s x 2. Measured on a copy of that eval's index at the default (Balanced) limits, one pass on the GPU: 3,668 methods, of which 3,293 of three lines or more were described (375 shorter, counted, none given up) in 4,243 s of wall time (1.29 s a method) and 49 s to embed them, 5 min 40 s of processor time in all; footprint 208 to 218 MB while writing and about 207 to 211 MB while embedding (never together); `summaries.sqlite` 7.4 MB. So the cost line's 0.84 s x 2 = 1.68 s a method is about 30 percent over the 1.30 s a method (4,292 s for 3,293) Balanced took here: it errs long | Built 2026-12-11 on the offline measurements of DECISIONS 14 |
| 5 | llama.cpp stays, behind our own small bindings to the pinned, patched build. | Settled 2026-12-11 |
| 6 | EmbeddingGemma 2 stays. Only its text part is loaded for code and text. | Settled 2026-12-11 |
| 7 | The Rust engine keeps its own index files and reads everything again once. It never opens the old ones. | Settled 2026-12-11 |
| 8 | Parity is checked at the process boundary, not function by function. | Settled 2026-12-11 |
| 9 | The app is called Search Anything, with the identifier `com.sergiozullo.search-anything` and its own data folders. DigUp's settings and index are neither read nor changed. | Name settled 2026-12-11; identifier chosen to match |
| 10 | The indexer runs capped at QoS utility, set when it is started. | Orchestrator's choice 2026-12-11 |
| 11 | An ignore list in the app's settings, in .gitignore form, for every folder and everything below it; each folder can add its own. | Settled 2026-12-11 |

## 5. Our own llama.cpp bindings

The published `llama-cpp-2` crate tracks its own version of llama.cpp; this app depends on one commit and a patch to it.
A spike with bindgen against `Vendor/llama` gave vectors equal to the Swift engine's on 20 texts (cosine 1.000000, at
both context sizes). "Pure Rust" ends here on purpose: llama.cpp is C++. Whether a runtime written in Rust
(candle, for one) can run this model as fast has not been looked into. The unsafe part is one crate.

## 6. The model

On the public code benchmark (MTEB Code, from the EmbeddingGemma 2 paper, table 7) it scores 78.7. The nearest models its size:
pplx-embed-v1-0.6b 75.8, Qwen3-Embedding-0.6B 75.4, the first EmbeddingGemma 68.8. Its text part is also the smallest of these
at 271M parameters. The size problem was never the model but loading its picture and sound parts to read code: 882 MB against
252 MB for the same vectors.

Open until there is an eval on real C# code: shorter vectors (the paper: 256 numbers instead of 768 scores 76.2, a third of the
space) and 4-bit weights (76.9).

## 8. How parity is checked

`rust-anything` 5.3.1 bridges only top-level Swift functions over simple types. This engine is methods and its own types, so
`bridge`, `diff` and `gate` have nothing to hold on to: of 57 files it found none ready. What it can do is record the program from
outside, and the engine is already a program. So:

- **Stretches**: index the same folder with both; compare every stretch's text and lines with those in the Swift `code.sqlite`.
- **Vectors**: cosine of at least 0.999 for the same text.
- **Ranking**: the same queries on the same stretches give the same files in the same order.
- **Command line**: `rust-anything app record` and `app replay`, where the output doesn't depend on timing.

### Ported as is

The stretch cutter, what counts as generated or minified, name lookup, text normalization, query terms, scoring and
ranking.

### Intended differences

Each is its own change, after parity passes, with evals before and after where it can affect results.

| Difference | Why |
|---|---|
| Text part of the model only | 252 MB instead of 882 MB, same vectors |
| Identical files are read once | 33,781 of 63,815 queued files were copies. The stretch's title comes from the first copy, so vectors of the others can differ slightly from the original's |
| Folder patterns and a list of file types | asked for |
| A change re-reads the files that changed, not every folder | a full look at the folders takes 10 to 13 s |
| Limits on memory, processor and graphics use | asked for |
| Vectors mapped from a file instead of copied into memory | memory the system can take back |
| The app's ignore list | asked for |
| Generated C# and bundled web libraries are left out unless switched on | 3,490 and 810 of 64,212 files under `~/Source` (2026-12-11). Hand-written migrations stay in |
| Generated and library file names match in any letter case | 1,819 files are named `X.Generated.cs`, 67 in lower case |
| `bin`, `obj` and `packages` next to a .NET project are left out, `bin` only when it holds build output and `packages` only when it is NuGet's | for folders without a .gitignore; a `bin` of scripts and a `packages` of source stay in |
| A code folder named `X.App`, `X.Framework`, `X.Plugin` or `X.Bundle` is read unless it is a bundle inside | Swift goes by the name and skips such .NET projects whole |
| When most of a folder's files vanish at once they are kept until a second look, a minute later, agrees | a network disk can list nothing for a moment |
| A file moved to the cloud but unchanged keeps its place in the index | Swift drops it |
| A vector of zeros is an error, not stored | it would match nothing, silently |
| The number of processor threads applies on the Mac too | the original leaves it out there |
| Folders git ignores are never walked into, and `git` is never run | about 320,000 of the 736,000 files under `~/Source` are in such folders. Cost: a file that is both tracked and ignored (`git add --force`) isn't indexed |
| A file that can't be read for a passing reason (EIO, EMFILE, ENFILE, ETIMEDOUT, ESTALE, EINTR, ENOTCONN, or its folder is gone) stays pending and is tried at the next sync, 3 tries a sync | Swift marks it failed until it changes, though a network disk was only away for a moment |
| After two restarts in a row without a finished file, the supervisor waits 5, 10, 20 ... up to 300 s before the next, cut short by a stop, by the end of input (then no child starts) and by `sync`, `changed` or `backfill on`: a file just saved must not wait 5 minutes. Progress comes from a file the supervisor makes for each child (private folder, created new, never through a link) and deletes after reading | a restart that can't get anywhere would otherwise go round as fast as the model loads |
| An index held by another process: one `waiting` event and a new try every 5 s | it isn't a crash, and three tries then giving up left the index unindexed |
| A `stop` is kept by the supervisor; no child starts after it. The queue for a child holds 256 lines and 4 MB; past either, a command becomes one `sync`, while a stop and the backfill state are kept. After a stop or the end of input the supervisor exits 0 also when the child died by a signal | commands were lost across restarts (audit, 2026-12-11) |
| Request and command lines over 1 MB are skipped with an error; a `changed` over 10,000 paths becomes a full sync; a query is cut at 4,096 characters (`cut: true`); the error for a request over 1 MB carries its `id` when it is in the first 4 KB; a line of exactly 1 MB ending in CRLF is kept | every input has a limit |
| A hit lists at most 100 of the paths holding the same content (`more_paths: n`), and only those are checked to exist | a content copied thousands of times made huge replies and slow searches |
| Fresh files on either index (code, documents) go before the other's backlog; a fresh file waits at most one commit (5 s). A fresh path counts only while it waits and isn't given up on, and stays fresh when moved | Swift ran its two indexes in separate processes |
| `index_state` (ready, none, unreadable) in search replies and status | "not indexed yet" looked like "nothing found" |
| A closed stdout stops the service in order (commit, exit 0); every request with an id gets an answer; a negative or non-number `limit` is an error | none of these had an answer before |
| `index` exits 1 and says how many files are left when it was stopped or files are pending | it said 0 (done) |
| An index whose side has no folders left is emptied by `--prune`, as Swift's is; with no folder chosen at all a prune removes nothing and says `prune_skipped` | a lost settings file must not cost the index |
| `--option=value` is a usage error for every option that takes a value | it was ignored as an unknown flag |
| A turn of `index-service` that finished no file, made no commit and has no sync waiting rests 500 ms | a state the loop couldn't see once made it spin (re-audit, 2026-12-11) |
| A thread that encodes or answers is never below utility | DECISIONS 10 |
| A code hit has `info.symbol` `{name, kind}` (the innermost class or method around its focus line, else the first line of its stretch) when the folder has the structure level on and `symbols.sqlite` is there | to show what a stretch is the body of. It is added after ranking and never moves a hit; with the file absent, or deleted, a reply is the same without the field (tested byte for byte, `ms` left out). With symbols present and the channel off, replies differ from today's by this field alone |
| The search request has `symbols` (default false): the words also go to the symbols' keyword search (50 symbols) and the two lists are fused by reciprocal rank fusion, `1/(60+place)` for the code search and `W/(60+place)` for the symbols, `W` the one constant (`SYMBOL_WEIGHT` = 0.5, the best of 0.5, 1, 2 and 4 on the tune split of the owner's C# eval, 2026-12-11; each step up was worse). It does not do better: tune R@1 0.35 to 0.20, MRR 0.43 to 0.33, R@10 0.65 to 0.70; held-out R@1 0.40 to 0.15, MRR 0.50 to 0.31, R@10 0.70 to 0.70; the code testbed 1.00 to R@1 0.90, MRR 0.95. So it stays off (DECISIONS 12). A symbol that is in no code result brings in its file, pointing at the first stretch that overlaps its lines. With the flag on, `score` is the fused score | DECISIONS 12: the channel stays off by default until the eval shows it does better. With it off nothing in the reply changes (tested with symbols present) |
| The structure level goes last: a pass runs only when neither side has a file waiting, backfill is on and the encoder has been let go. Every unit of it (a page of the walk, a chunk of the collection of dead outlines, a batch of outlines) is asked of the governor as backlog work and its cost told after; between units it gives way to a stop, a sync, backfill off or a file waiting on either side. A governor that says wait (hours, battery, heat) ends the pass, which is looked at again at a later start; a rest is slept in half-second slices with the same look between them. It looks at nothing when nothing changed: `symbols.mark` holds the code index's highest content id, number of code files and the outlines stored when a pass ended complete, and a sync that changed nothing or a restarted helper costs two small queries. Dead outlines are collected by `symbols` in steps of 100 (a list of what is still referenced kept on disk, up to 2,000,000 contents); with more live contents than that nothing can be collected, so the level stops adding outlines at that many (one batch past it) and says so once, instead of setting the file aside and building it again to the same size. Switching it off for every code folder, or taking the last code folder away, deletes `symbols.sqlite`, its `-wal`, `-shm`, lock, `symbols.keep`, note and mark and every `symbols-set-aside-*` folder; the command line's `index` leaves all of it alone. A `Corrupt` the writer meets in use is said once and leaves a note (`symbols.damaged`); the level rests for that process; the next open has `symbols` set the file aside under its lock (log files first) and start a new one. A search never leaves the note. A batch the store refuses as a whole is stored one outline at a time and only the one it refuses is left without, said once | the person's files and the encoder's work come first; everything in it can be made again. A damaged file can't be moved from under its own connection, so the note is how the next open knows (`Writer::open` itself only checks a file that was not closed cleanly) |
| An outline's key is the content's hash and the language of the file's name, not the store's variant | the store's variant is `code:lines:src` for `.ts` and `.tsx` alike, and the two outline differently |
| The search service's request queue holds 256 lines and 4 MB; a request that would take it past 4 MB, with another waiting, gets the error reply with its id and is not kept | 256 lines of 1 MB each could be 256 MB (audit, 2026-12-11) |
| The purpose level goes after the structure level and only when the structure pass has nothing to do: neither side has a file waiting, backfill is on, the encoder has been let go. Units (a page of the walk, a batch of 8 methods or 4 seconds, a batch of vectors) are asked of the governor as backlog work with their cost told after and the rest slept through the governor, so overslept time counts as in the structure pass; between units it gives way to a stop, a sync, backfill off, a changed file or a fresh one. A content whose description fails three times is given up (counted, the others go on); a method under 3 lines is not described (counted). Resumable: what was written stays, and the next pass writes only what is missing. `purpose.mark` holds what the last complete pass saw, so a start with nothing changed opens neither model. Switching the level off for every code folder deletes `summaries.sqlite`, its `-wal`, `-shm`, lock, keep file, note, mark and set-aside folders | the person's files and the encoder come first; everything can be made again; one failing content must not hold the rest back |
| The model that writes the sentences is downloaded by the shell with `curl` from the pinned address (https only, at most 5 redirects, `--disable` so the person's `~/.curlrc` is not read), to `Qwen3.5-2B-Q4_K_M.gguf.part` in the models folder, and gets its name only when its size and SHA-256 are the pinned ones (a file with the wrong sum is deleted). Limits: 20 s to connect, a transfer under 1 kB a second for 60 s is given up, 6 hours at most; each ends with a reason the page shows and a Try again button. Quitting the app, `stop_helpers`, `RunEvent::Exit` and switching the level off everywhere stop the download and wait for it: curl is killed, never left to finish on its own, and the `.part` is deleted when nobody wants the model any more. Its process id is kept beside the part (`.part.pid`), and a curl left behind by a program that was killed is ended before another starts, only if it is a curl with that part's name in its command line. A download left unfinished goes on a minute after the next launch, only while a folder has descriptions on; a first launch downloads nothing. The engine is handed the path only when the file's SHA-256 has been checked in this process (once per file as it is, by size and modification time), not by size alone. `sha2` is a direct dependency of the shell for the checks (already in its lock file) | the Swift helper's download is for the embedding model only; the same rule (a name means whole and checked); an audit found curl left running after quit, a stalled transfer holding the state for ever, and two writers on one part (2026-12-12) |
| A model that fails is told from a bad content: after 3 failures in a row within a pass the model is asked a known-good request (the same short one that warms it up). If that fails too, the pass ends, the level rests until the program is started again, it is said once and no content is blamed. If it answers, the failures were the contents' and the pass goes on. A content's try is counted only in a process where the model has been seen to work (a sentence written or the known-good request answered), and tries made in a pass that ended with the model judged broken are dropped, so a broken model cannot give up the whole index and three bad methods first in line cannot hold the level back for ever. A content that cannot be described now (no outline yet, changed, unreadable) keeps the pass from writing its "complete" mark. Rows that cannot be embedded are gone past, not asked for again. A collection deletes content rows before their summaries | found by the audit of 2026-12-12 |
| `purpose_count {folder}` answers how many methods of 3 lines or more the code folder's outlines hold (at most 200,000 files looked at, then `capped`), for the cost shown in Settings | the cost has to be shown before the level is switched on, from `symbols.sqlite` alone |
| Setup suggests no folders and does not scan the home folder for code; the person adds every folder with the picker, so macOS never asks for a folder nobody picked | Owner's request, 2026-12-12. The first launch used to suggest Documents, Pictures, Movies, Music, Desktop and Downloads, and code folders found by a home scan; checking one made the helper read it, so macOS asked |

## 10. Priority of the indexer

Threads made by a thread with lowered QoS start at the default class (measured 2026-12-11, `examples/qos_inherit.rs`), so lowering our own
threads doesn't reach llama.cpp's. Starting the program with `taskpolicy -c` caps every thread in it: priority 31 becomes 20 at
utility and 4 at background. Background got about a third of the work done on a busy Mac and PRIO_DARWIN_BG for the whole process 1 to 2%, so: utility for the program.

Measured on 2026-12-11: in a process at utility priority macOS wakes sleeping threads late, and a 25 ms sleep lasts about 170 ms. Two
consequences. A stop is a notification, never a timer (`StopSignal`). Time overslept counts as rest already taken, up to 250 ms, with at least
10 ms between batches. Without the credit a 50% share came out at 25 to 38%; with it, 48.6 to 50.1%. Batches of 50 ms at a 50% share can
still come out near 37%, because every rest is late by more than it is long.

No thread that encodes or answers goes below utility. `index-service` lowered its encoding thread to background inside the utility program: 511 s
instead of 215 s for the same 389 files, each rest 205 ms long where 10 ms was asked, and smaller batches (measured 2026-12-11; `index`, which
never did, takes 211 s). `search-service` did the same: the first question, model load included, took about 3 s and now takes 0.55 s. Only the
thread that reads files stays at background.
