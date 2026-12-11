# Baseline

What the original engine costs, measured 2026-12-11 at commit dc2651a on an Apple M1 Max, 10 cores, 32 GB. The rewrite is judged
against these. "Peak" is the peak memory footprint from `/usr/bin/time -l`.

## Indexing

| Run | Time | Processor | Peak |
|---|---|---|---|
| 400 files of a real C# and TypeScript project | 121 s | 13% of one core | 886 MB |
| The code testbed (`scripts/testbed/make_code.py`) | 10.7 s | 13% | 830 MB |
| Looking at `~/Source`, indexing nothing | 22.6 s | 57% | 85 MB |

Indexing hardly uses the processor. It waits for the graphics chip, whose load has not been measured (that needs
`sudo powermetrics`).

## Memory: the whole model is loaded to read text

20 texts, same vectors from all of them (cosine 1.000000 at the same context size):

| | Context | Peak |
|---|---|---|
| Original, whole model: what indexing uses, for code too | 2048 | 882 MB |
| Original, text part: what search uses | 512 | 190 MB |
| Rust spike, text part | 512 | 194 MB |
| Rust spike, text part | 2048 | 252 MB |

## Processor only, as a way to leave the graphics chip alone

Same 20 texts, in batches, loading not counted: Metal 0.19 s; processor with 4 threads 1.17 s, with 2 threads 2.25 s.

## The app, open and idle

The Tauri shell on a small, finished index, window closed: 104 MB and 0.48 s of processor time in 10 minutes. Its idle search helper:
13 MB. The SwiftUI app was not measured.

## What wakes the indexer

Same setup, every start of the index helper logged:

| What happened | Started the indexer? |
|---|---|
| Files written to a `bin/` or other folder that git ignores | yes, 60 s later, 3 times of 3 |
| Nothing | no |
| One line added to a source file | yes: whole model loaded, 1.1 GB resident, held for 60 s |

Each start reads every code folder again: 10.6 to 13.3 s for `~/Source`, from the original app's own log. The watcher only
passes over eight folder names (`shell/src-tauri/src/watcher.rs`), not what git ignores.

## The amount of work

`~/Source` chosen as a code folder put 63,815 files in the queue:

- 33,781 are byte-for-byte copies of others, from repositories cloned more than once.
- 27,357 are left without copies, admin themes, migrations, file templates, `*.Designer.cs`, `wwwroot` and `plugins`.
- The original's own estimate for all of it: 635,976 stretches, 6.5 hours, a 3 GB index. (An estimate from the files done so far gave
  about half of that. Neither has been run to the end.)

## Search quality

`evals/code.json`, 41 queries over Python, Swift and TypeScript: right answer first 0.95, in the first five 0.95. Too easy to tell two
good models apart, and there is no C# in it.

One search from nothing: 0.6 s, of which 0.56 s is starting the encoder. Peak 176 MB.
