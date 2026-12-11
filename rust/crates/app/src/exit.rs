//! How the indexing process ends, as an exit code and an event. Whoever starts it (the shell, or `--supervise`) reads
//! the code:
//!
//! | code | meaning | what the starter does |
//! |---|---|---|
//! | 0 | done, or told to stop, or its input closed | nothing |
//! | 1 | failed (the `error` event before the exit says how) | start again only if asked to; it will fail the same way |
//! | 75 | over its memory limit; the open file is finished and committed | start another with `--restarted` at once |
//! | 76 | waited longer than 30 s with the model loaded; what was whole is committed | start another (no flag): it waits without the model |
//! | 77 | the governor says don't go on, and don't start another (the memory limit is too low for this folder) | show the `stop` event's words; start again when the person changes the limit |

/// Done.
pub const DONE: i32 = 0;
/// Failed.
pub const FAILED: i32 = 1;
/// Over the memory limit: start another with `--restarted`.
pub const RESTART: i32 = 75;
/// Waited long with the model loaded: start another, it waits without it.
pub const WAITED: i32 = 76;
/// Stopped for good until the limit changes.
pub const STOPPED: i32 = 77;
