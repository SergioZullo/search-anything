# Third-party skills

Copied in (not installed globally), so a change upstream can't change how agents work here. Read before they were added.

| Skill | From | Commit | License |
|---|---|---|---|
| rust-best-practices | github.com/apollographql/skills | 02e1fc572a830921a7109d34b566289d05117389 | MIT |
| tauri-v2 | github.com/nodnarbnitram/claude-code-extensions | 35e7f7deae689e12b94f9c242b8f59efe0f66476 | MIT |

Where a skill and AGENTS.md disagree, AGENTS.md wins. Known conflicts with `tauri-v2`: this shell has no npm, no
bundler and no `lib.rs`; its pages are plain files in `shell/ui` and it doesn't target phones.

Looked at and left out: `rust-ffi` and `rust-unsafe` (mohitmishra786/low-level-dev-skills). Their samples are unsound:
a blanket `unsafe impl Sync` on a raw C handle, and `&[u8]` cast to `&[f32]` without checking alignment.
