//! The governor: the one part that decides when indexing may work and when it must rest. It is asked before every
//! batch and nothing else decides (ARCHITECTURE.md, Limits).
//!
//! ```text
//! let clamped = limits.clamped(system.perf_cores());     // report clamped.changes to the person
//! let mut governor = Governor::with_perf_cores(clamped.limits, system.perf_cores()); // `restarted_with_perf_cores` after a Restart;
//!                                                          // `new` caps threads at 8 when the cores are not known
//! lower_priority(Scope::Thread)?;                         // on each worker thread
//! loop {
//!     let readings = system.read(limits.quiet_when_person_active);
//!     match governor.before_batch(&readings, clock.elapsed()) {
//!         Decision::Go { max_tokens_in_batch, threads } => { /* run a batch */
//!             governor.after_batch(cost, &system.read(..), clock.elapsed()); }
//!         Decision::Rest { duration, why } | Decision::Wait { recheck: duration, why } => { wait_on(&decision, &stop); }
//!         Decision::Restart { .. } => { /* finish the open file, governor.file_finished(), exit */ }
//!         Decision::Stop { why } => { /* say why, wait for the person */ }
//!     }
//! }
//! ```
//!
//! The rules (`Governor`) are pure: no clock, no sleeping, no system calls. `System` reads the computer, `wait_on`
//! sleeps. The only `unsafe` is in `system/mac.rs`.

mod governor;
mod hours;
mod limits;
mod stop;
mod system;
mod types;

pub use governor::{
    FRESH_BUDGET, Governor, MAX_BATCH_TOKENS, MAX_DEBT, MAX_REST, MIN_BATCH_TOKENS,
    MIN_FILES_BEFORE_RESTART, PRESSURE_REST, THREADS_WHEN_CORES_UNKNOWN,
};
pub use hours::Hours;
pub use limits::*;
pub use stop::{StopSignal, Waited, wait_on};
pub use system::*;
pub use types::*;
