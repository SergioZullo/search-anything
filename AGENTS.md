# Working in this repo

RayDex is a desktop app that finds files and code by meaning, on this computer only. It is a fork of DigUp being rewritten in
Rust. Read [ARCHITECTURE.md](ARCHITECTURE.md) for how it fits together, [docs/ROADMAP.md](docs/ROADMAP.md) for what is
next and [rust/DECISIONS.md](rust/DECISIONS.md) for what has been settled and why.

## What matters most, in order

1. **It must not weigh on the computer.** Memory and processor use have stated limits, and they are measured.
2. **It must not lose anything**: the index, the settings, and above all the person's files, which it only ever reads.
3. **Nothing leaves the computer.** No telemetry, no cloud models. The only downloads are models, from pinned addresses
   with pinned SHA-256 sums.
4. Search quality. A change that affects what search returns shows the evals before and after.

## Who does what

The main session is orchestrator and auditor. It writes briefs, checks results itself and decides. It does not write
feature code when an implementer can.

| Work | Agent | Model |
|---|---|---|
| Rust with judgement in it: FFI, storage, search, limits, concurrency | `rust-implementer` | Sonnet 5.5 |
| Small, fully specified edits: tables, settings plumbing, HTML and CSS, listed test cases | `quick-implementer` | Haiku 5.5 |
| Review of a finished change, without the author's reasoning | `auditor` | Sonnet 5.5 |

A brief names: the goal, the files that may change, the files to read first, the acceptance checks as commands with
expected results, and what is out of scope. Two agents never edit the same file at the same time.

An agent's report is a claim. Before a change counts as done the orchestrator reruns its checks, reads the diff, and for
anything touching `unsafe`, storage or limits, has `auditor` read it.

## Commands

Cargo is not on PATH: `export PATH="$HOME/.cargo/bin:$PATH"`.

```sh
scripts/build-llama.sh                                   # once: the patched llama.cpp into Vendor/ (about 400 MB)
cargo test  --manifest-path shell/src-tauri/Cargo.toml   # the app
cargo build --release --manifest-path shell/src-tauri/Cargo.toml
swift build -c release --product digup                   # the original engine: the reference
swift test
```

Rust in `rust/` must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.

**Try things on scratch data.** Pass `--index .dev/<name>` to `digup`, and `--index`, `--settings`, `--roots`,
`--at-login` and an unused `--hotkey` to the shell. Two traps: without `--at-login` the shell opens a window over
whatever the person is doing, and without model files where `--models` points it downloads 865 MB.

## Rules

- Never write to `~/Library/Application Support/DigUp`. It is a real index. Reading the files in its `Models` folder is
  fine.
- `.dev/` may hold indexes of private code. It stays ignored, and nothing from it goes into docs, tests or commits.
  Evals that name the person's own files are `evals/*.local.json` (with their notes in `evals/*.local.md`), also ignored.
- `unsafe` only in the `llama` crates and, where no safe crate exists, for system calls. Each block has a
  `// SAFETY:` comment that is true. Never `unsafe impl Send` or `Sync` for a llama handle: one thread owns it.
- Everything that can grow has a limit written next to it: queues, caches, batches, threads, logs, previews.
- Behavior ported from Swift is ported bugs included and checked against the original. Improvements are separate
  changes, listed under "Intended differences" in `rust/DECISIONS.md`.
- Don't loosen a check to make it pass: not a tolerance, not a test, not a `rust-anything` flag. Ask.
- Commit and push only when asked.

## For agents running shell commands here

A hook rewrites shell commands to save tokens. Send one Bash call at a time (parallel ones can be refused), use the Read
tool to read files, and use `/bin/ps` and the like when exact output matters. If a call is refused, don't work around
it; say so.

## Style

Match what is there. Comments say why, in plain sentences, with the measurement and date when a number was chosen by
measuring. Words shown to people are short and name what they see, not how it works inside.
