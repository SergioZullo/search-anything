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

## Apple silicon, 2026-12-12

Measurement only: no default, limit, tolerance or test was changed. Commit 1989e8e plus the tools listed at the end.
Apple M1 Max (8 performance and 2 efficiency cores, 32 GB), macOS 26.7.3, on AC power (battery 80%), Low Power Mode off,
`powermode 0`. Every timed run is wrapped in `caffeinate -i /usr/bin/time -l taskpolicy -c utility`, `cargo -j 2`, one heavy
job at a time; a run counts only if it exited 0 with nothing owed and the outer clock agreed with the program's own (all did,
within 1 s). The Mac was not idle: WindowServer about 35% of a core and a virtual machine about 10% during the runs; the
graphics chip read 10% (median 3%) with nothing of ours running.

**The 600 s runs.** `pmset -g log`: idle sleep at 15:49:17, then maintenance sleeps with dark wakes every 15 minutes, a real
wake at 16:52:02. The earlier runs had only a 4-minute `caffeinate`, which lapsed at 15:46. It was sleep, not the program.

**The workload.** `python3 -I scripts/mseries-corpus.py <folder>` (seed 20261212, corpus hash `940dbb147dd68a0c`): 460 files,
2.8 MB, invented projects; 325 code files (65 .rs, 84 .py, 95 .ts, 81 .cs) and 135 documents (83 .md, 52 .txt), from 0.3 KB to
about 40 KB. All 460 are kept by the filters, none is a copy. It gives 2,171 stretches and 818,502 tokens (1,762 code, 409 text).

### 1. Where the meaning stage's time goes (3 runs each, interleaved Q, B, F, Q, B, F, ...; median and range)

| | Quiet | Balanced | Full |
|---|---|---|---|
| Whole run, outer clock (s) | 361.5 (344.4-363.0) | 174.2 (172.9-179.2) | 79.4 (78.8-89.2) |
| Files found by their words (s from start) | 0.11-0.17 | 0.10-0.11 | 0.09-0.12 |
| Model load (s) | 0.50-0.56 | 0.49-0.53 | 0.51-0.55 |
| Meaning stage wall (s) | 360.7 | 173.4 | 78.7 |
| Decode on the graphics chip, "busy" (s) | 87.9 (84.0-88.5) | 83.1 (82.5-85.8) | 75.8 (75.3-84.7) |
| Tokenising to pack batches (`token_count`) (s) | 5.6 (4.8-6.9) | 5.0 (4.7-5.2) | 1.5 (1.5-2.0) |
| Batch building and copying inside `embed` (s) | 2.0 (1.9-2.9) | 2.0 | 0.9 (0.9-1.3) |
| Reading owed text back, after a commit (s) | 0.1 | 0.0 | 0.0 |
| Committing vectors (s, 71 / 55 / 22 commits) | 0.6 | 0.4 | 0.2 |
| Rest slept (s) | 262 (251-264) | 82 (82-85) | 0 |
| Anything else (governor, readings) (s) | 0.6 | 0.5 | 0.3 |
| Busy / meaning wall | 0.24 | 0.48 | 0.96 |
| Tokens per busy second | 9,307 | 9,855 | 10,805 |
| Tokens and texts per batch | 997 and 2.6 | 1,002 and 2.7 | 1,815 and 4.8 |
| Process processor time (s) | 17.8 | 16.8 | 8.5 |
| Peak footprint (`time -l`, MB) | 213 | 222 | 260 |

- **The shares hold**: 24%, 48%, 96% of the stage's wall time are decode, for 25%, 50%, 100% asked.
- **Is processor-side preparation inside the busy time the governor rests against? No.** The rest is charged on
  `process_time`, which is `llama_process` plus the wait for the first result (`llama/src/encoder.rs`), nothing before it.
  `token_count` (in `encode_step`, after the governor said Go) and the tokenising and batch building inside `embed` come on
  top of the rests. Work done between a batch and the next question (commit, reading back) is absorbed, because a rest is an
  absolute time. So preparation is 7 s of 173 s at Balanced (4%) and the chip's share is as asked.
- **Every stretch is tokenised twice** (once in `encode_step`, once in `Batches::step`), and the first stretch that did not fit
  a batch a third time: `token_count` ran 2,613 to 2,983 times for 2,171 stretches. Unmeasured split between the copies; both
  together cost 2.4 s (Full) to 7 s (Balanced, Quiet: the cores are slower after every rest).
- **Balanced to Full** is 174 s to 79 s: 82 s of it is rest (policy), 86% of the 95 s gap. The other 13 s is the chip
  working 10% faster per token in larger batches with no waking after rests (9,855 against 10,805 tokens a busy second) and
  4 s less preparation.
- Not separable: `process_time` holds the graphics chip's time and llama.cpp's own processor work on the same call. The
  process's processor time during `embed` was 6.1 s (Full) to 11 s (Quiet), of which preparation is about 2 to 3 s.

### 2. Batch size sweep (raw probe, the 1,086 texts of every second stretch; 3 rounds interleaved)

`mseries_probe` packs by a fixed cap and sequence limit and calls `llama_process` as the encoder does; `n_ctx_train` of the
model is 262,144, so contexts of 4,096 and 8,192 are valid. "ctx" is the context and so the largest batch.

| Cap, ctx, texts | Tokens and texts per batch | Tokens/s | us per token | Peak footprint MB |
|---|---|---|---|---|
| 512, 2048, 16 | 399 and 1.1 | 10,010 (9,971-10,011) | 100 | 200 |
| 1024, 2048, 16 | 834 and 2.2 | 10,786 (10,450-10,794) | 93 | 211 |
| **2048, 2048, 16 (now)** | 1,845 and 4.9 | **10,890** (10,882-10,908) | 92 | 256 |
| 4096, 4096, 16 | 3,883 and 10.3 | 10,499 (10,482-10,508) | 95 | 394 |
| 4096, 4096, 32 | 3,883 and 10.3 | 10,469 (10,204-10,523) | 95 | 393 |
| 8192, 8192, 32 | 7,841 and 20.9 | 9,436 (9,083-9,558) | 110 | 868 |
| 8192, 8192, 64 | 7,841 and 20.9 | 9,415 (9,415-9,580) | 110 | 867 |
| 2048, 2048, 4 texts | 1,493 and 4.0 | 10,954 (10,257-10,982) | 91 | 254 |
| 2048, 2048, 8 texts | 1,845 and 4.9 | 10,811 (10,423-10,866) | 92 | 254 |
| 2048, 2048, 32 texts | 1,845 and 4.9 | 10,869 (10,639-10,894) | 92 | 255 |
| 2048, 4096 (bigger context only) | 1,845 and 4.9 | 10,852 (10,598-10,876) | 92 | 257 |

- **Cost per token does rise with batch tokens** past about 2,000: 92 us at 2,048, 110 us at 8,192 (attention over the whole
  batch), and 100 us at 512 (fixed cost per call). The curve is flat from about 1,000 to 4,096 and the current 2,048 is at the
  top. The text count (`max_sequences`) changes nothing at these token caps; the texts here average 377 tokens.
- **What more memory buys: nothing.** Peak footprint grows with the cap (256 to 394 to 868 MB, the compute buffer) and speed
  falls 4% and 13%. At 4,096 the process reaches 394 MB, at the 400 MB limit with the index writer on top. At Full the
  governor's cap of 2,048 does bind (mean batch 1,815), but raising it is a loss.
- The governor steers to 125 ms a batch (250 ms at Full): at 9,000 to 11,000 tokens a second that is 1,100 to 2,700 tokens, so
  Quiet and Balanced batches (about 1,000 tokens) never reach the cap.
- `n_ubatch` below the batch size aborts the process (`--ubatch 512` and `1024` with a 2,048 batch: exit 134; the encoder
  needs the whole batch in one micro-batch). The app sets it equal to the context; it must stay so.

### 3. Do the vectors stay the same?

Cosine of the f16 vectors the index holds (matched by content hash, variant and ordinal), 2,171 stretches:

| Compared | min | 1st percentile | median |
|---|---|---|---|
| Full against Full, three runs, same batches | 1.0000000 | 1.0000000 | 1.0000000 |
| **Floor**: Balanced run against Balanced run (batches differ with timing) | 0.99999852 | 0.99999974 | 1.0000000 |
| Balanced against Full | 0.99999929 | 0.99999968 | 0.99999992 |
| Probe, current setting twice (fixed batches) | 1.0000000 | 1.0000000 | 1.0000000 |
| Probe: cap 512 / 1024 / 4096 / 8192 against the current | 0.9999994 / 0.9999996 / 0.9999993 / 0.9999994 | 0.9999997 | 0.99999994 |
| Probe: 4, 8, 32 texts; context 4096 | 0.9999996, 1.0, 1.0, 1.0 | | |
| Probe: flash attention off | 0.99999943 | 0.99999965 | 0.99999994 |
| Probe: flash attention on, KV f16/q8_0/f32, load mode, threads, op offload | 1.0000000 | | |
| Processor only (2, 4, 8 threads) against Metal | 0.99981 | | 0.99995 |

Every batch size is inside the floor. The owner's earlier floor on real code was 0.99998627. The processor-only vectors are
a different matter: 0.99981 at worst, so an index made without the graphics chip is not interchangeable with one made with it.
The unedited ranking test passes with the default setting (1 passed, 13.97 s). **Not done**: the ranking test with each
candidate (it starts the real binary, which only a knob in `app/src/encoder.rs` could reach, and the brief allowed none) and
the tune split of the C# eval (rebuilding a 12,000-stretch index per setting is not cheap): no setting is proposed for
change, and the vector comparison above shows every candidate inside the floor.

### 4. llama.cpp build and flags

- The chip has FEAT_DotProd and FEAT_FP16, not I8MM, BF16 or SME. Apple's `clang` for `arm64-apple-macos14` already defines
  `__ARM_FEATURE_DOTPROD`, `FP16_VECTOR_ARITHMETIC`, `FP16_FML` and `FMA` with `GGML_NATIVE=OFF`, so OFF costs nothing here.
  Measured: a second copy built into `.dev/mseries/llama-native` with `GGML_NATIVE=ON` (`-mcpu=native+dotprod+noi8mm`) gives
  the same speed, processor only: 2 threads 274 against 275 tokens/s, 4 threads 508 against 508, 8 threads 755 against 763;
  with Metal 10,787 against 10,680; vectors identical (cosine 1.0). (A Mac with I8MM, M2 and later, could gain on the
  processor-only path; not measurable here.)
- The processor-only path is 40 times slower than Metal (2 threads 275 tokens/s, 8 threads 760, against 10,800) and holds
  540 MB, not 250.
- Metal path, 543 texts (every fourth stretch), three rounds: flash attention is already chosen by `auto` (on and auto 10.9k tokens/s;
  **off halves it**, 5.4k, and adds 35 MB). KV cache type (f16, q8_0, f32), thread count (1, 4, 8), `op_offload` and
  `offload_kqv` change nothing: the model has no KV cache to speak of and the processor does no work in the graph. Weights:
  mmap (default) is best at 251 MB; `none`, `mlock` and `direct` each add 300 MB (557 MB) for the same speed. Vectors
  are identical to the default in every case but flash off (inside the floor).

### 5. Graphics load without sudo

`ioreg -r -c IOAccelerator` does report "Device Utilization %" with no sudo, sampled once a second
(`scripts/mseries-gpu.sh`), but it is **not a duty cycle**: mean 77 to 85% in the Quiet runs, 85 to 89% in Balanced, 94 to 96%
in Full, 10% idle. Quiet is busy a quarter of the time and reads 80%, because the counter follows the chip's clock and a
window longer than the rests. Use `powermetrics` for the real figure. For the owner, in a second window while the workload runs:

```
python3 -I scripts/mseries-corpus.py .dev/mseries/corpus      # once
cargo build --release --manifest-path rust/Cargo.toml -p search-anything-engine --example mseries   # once
scripts/mseries-run.sh own-balanced balanced 400               # quiet | balanced | full; about 3 minutes at balanced
!sudo powermetrics --samplers cpu_power,gpu_power -i 1000 -n 200 | grep -E "^(CPU Power|GPU Power|Combined Power)|GPU HW active (frequency|residency)"
```

### 6. Search time (index of the Full run: 1,762 code and 409 text vectors; 5 rounds of 24 and 16 questions, the first round kept apart)

| ms | Code p50 | Code p95 | Text p50 | Text p95 |
|---|---|---|---|---|
| Encode the question, Metal | 10.9 | 14.1 | 7.4 | 14.1 |
| Encode the question, processor only | 25.6 | 29.1 | 25.6 | 32.4 |
| Whole search (vector and words) | 21.1 | 40.4 | 2.6 | 13.6 |
| Words only (full-text and its merge) | 19.3 | 38.5 | 1.9 | 13.1 |
| Exact vector scan, k = 1,024 | 0.36 | 0.45 | 0.10 | 0.12 |
| Merge and the rest (total less the other two) | 1.5 | 4.1 | 0.6 | 0.8 |

First question of a fresh process (model loaded in 0.53 s, the system's file cache not dropped, which needs sudo): code
encode 9.8 ms, search 41 ms; text encode 12.7 ms, search 8.8 ms. Footprint 171 MB after the model loads (Metal), 308 MB on the
processor. **The vector scan is not significant here.** At 300,000 rows it is 12.5 ms on 4 threads (46 ms on one;
10 GB/s on one core, compute-bound, `store/examples/bench.rs`). Prototypes in safe Rust (`store/examples/mseries_scan.rs`,
200,000 rows one thread): current 30.0 ms; four rows at once 23.7 ms (-21%); widening fused with the multiply 27.8 ms; scores
differ by 4e-8. Intrinsics or Accelerate would need `unsafe` or a new crate and were not tried. The words search dominates
for code questions (20 to 40 ms), a thing to look at before the scan.

### 7. Qwen3.5-2B summaries (50 methods of three lines or more from the corpus, the app's own request)

| | Per method |
|---|---|
| Prompt tokens | 378 (system 80, class header and method 289) |
| Tokens written | 33 |
| Reading the prompt | 0.222 s (43% of busy time) |
| Writing | 0.296 s (8.8 ms a token) |
| Reading only the system text (first chunk of 80) | 0.056 to 0.071 s |

- **Keeping the system text's memory** would save at most that last line, 11 to 14% of 0.52 s, less the cost of keeping and
  restoring it. Dropping part of a sequence is not allowed on this model (`llama_memory_seq_rm` returns false, `can_shift`
  false: recurrent memory), so only a whole-state snapshot could do it. DECISIONS 13's 3 to 5% (on whole classes, which are
  longer prompts) stands. Not prototyped.
- **Writing several methods at once** (raw: one step with 1, 2, 4, 8 texts): 7.4, 12.2, 14.4, 17.7 ms, so 135, 164, 277 and
  453 tokens/s in all; footprint 154, 171, 250 and 385 MB. Prompts are read one text at a time and do not speed up. Four
  methods at once would take writing from 0.296 to about 0.145 s a method (-29% of busy time) at about +100 MB (250 MB);
  eight is -40% but 385 MB. The raw step has no sampling or loop guard and no answer cut, so these are upper figures.

### Proposals, ranked (none applied)

| # | Proposal | Expected gain | Cost and risk | Evidence |
|---|---|---|---|---|
| 1 | Keep the batch cap 2,048, 16 texts, ubatch = context, flash auto, mmap. Do not raise the memory limit for speed | none to lose: the current setting is the fastest of 11 | none | section 2, 4 |
| 2 | Tokenise a stretch once (cache the tokens `token_count` made for `embed_batches`, and the one stretch peeked at) | 2.4 s of 79 s at Full, 5 to 7 s of 174 s at Balanced (about 3%) | an interface change in `llama` and `app/encoder.rs`; vectors identical (same tokens) | section 1 |
| 3 | Summaries: describe 4 methods at once | about 29% of the busy time of the purpose level | about +100 MB; a change to `generator.rs`; answers may differ a little | section 7 raw |
| 4 | Look at the words search (20 to 40 ms for code) before the vector scan | up to 30 ms a search | unmeasured inside | section 6 |
| 5 | Four rows at once in the scan | 21% of the scan, about 3 ms at 300,000 rows | tiny; scores differ 4e-8 | section 6 |
| 6 | Test longer batches with proportionally longer rests at Quiet and Balanced (targets 250 ms instead of 125) | tokens per busy second 9,300 to 9,900 against 10,800 at Full: up to 10% of the busy time, if the loss is the chip waking after each rest | hypothesis, not tested; longer holds of the chip | section 1 |
| 7 | Prefix reuse for summaries | at most 11 to 14%, less the snapshot cost | needs whole-state snapshots (recurrent memory) | section 7 |

**Needs the owner:** the powermetrics command above (section 5); whether a processor-only index may be mixed with graphics-chip
queries (0.99981 cosine, section 3); any new tolerance (none is proposed); the memory limit stays as it is, since more memory
buys no speed; whether to approve a knob in `app/src/encoder.rs` so the ranking test can run with other settings.

**Added for this section:** `scripts/mseries-corpus.py`, `mseries-run.sh`, `mseries-matrix.sh`, `mseries-gpu.sh`,
`mseries-probe.sh`, `mseries-sweep.sh`, `mseries-native-build.sh`, `mseries-summary.py`;
`rust/crates/app/examples/mseries.rs` (timed `index`, `cmp`), `mseries_search.rs`;
`rust/crates/llama/examples/mseries_probe.rs`, `mseries_qwen.rs`; `rust/crates/store/examples/mseries_scan.rs`.
