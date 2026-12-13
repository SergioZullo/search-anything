//! The shell's locks, in one order, and a check of that order in debug builds.
//!
//! A std `Mutex` locked twice by one thread waits for itself forever, and two threads that take two locks in opposite orders
//! wait for each other. Both showed up as a window that never opened (a frozen start, no message). `Ordered` is a `Mutex`
//! with a rank: in a debug build (and so in every test) a thread that asks for a lock whose rank is not above every lock it
//! already holds panics there, naming both, instead of hanging. A release build is a plain `Mutex`.
//!
//! The order (outermost first; a lock may be taken while holding only locks above it in this list):
//!
//! 1. `RUN`: one start of indexing at a time (`Shell::run_lock`). Held for as long as a start takes.
//! 2. `SEARCH_START`: one start of the search model's download at a time. Held while the old download is stopped and the
//!    new one begun, which asks for the settings (to know what is wanted) and the download's own locks, so it is above them.
//! 3. `SAVE`: one settings save at a time (`Shell::save_lock`).
//! 4. `DECIDE`: whether the descriptions' model is wanted, decided and acted on (fetched or discarded) as one step.
//! 5. `TURNS`: whose turn it is to index.
//! 6. `STATUS`: what indexing is doing.
//! 7. `SETTINGS`: the settings (the status's snapshot asks for the folders while it is held, so `SETTINGS` is below
//!    `STATUS`).
//! 8. `LEAF`: every other lock in `Shell`. None is held while another one is taken, and none is held while a lock above
//!    it is taken. Several are taken one after the other, never together.
//!
//! Two more rules that the ranks can't show:
//!
//! * No lock is held across a call that has the main thread do the work and waits for it (a tray or menu item's text or
//!   icon, a window's size or position). The main thread takes these locks too, so the two would wait for each other:
//!   take a copy out of the lock, or do the work on the main thread (`changed`). `none_held` asserts it where that matters.
//! * Nothing slow is done while holding one (reading a disk, waiting for a process), apart from the settings' own save.
//!
//! `IndexService::run` holds its own `starting` lock (not `running`) while it stops an old helper, which takes up to two
//! seconds: only other starts wait for it, and no lock of the shell's is held meanwhile.
//!
//! The locks inside `helper.rs` (`running`, `pending`), `searchers.rs` (`folders`) and `updates.rs` are not ranked: each
//! is held by one small piece of code that takes no other lock of the shell's while it holds it.

use std::sync::{LockResult, Mutex, MutexGuard, PoisonError};

pub const RUN: u8 = 10;
pub const SEARCH_START: u8 = 15;
pub const SAVE: u8 = 20;
pub const DECIDE: u8 = 25;
pub const TURNS: u8 = 30;
pub const STATUS: u8 = 40;
pub const SETTINGS: u8 = 50;
pub const LEAF: u8 = 90;

#[cfg(debug_assertions)]
thread_local! {
    /// The ranked locks this thread holds now, in the order it took them.
    static HELD: std::cell::RefCell<Vec<(u8, &'static str)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A mutex that knows its place in the order.
pub struct Ordered<T> {
    rank: u8,
    name: &'static str,
    inner: Mutex<T>,
}

impl<T> Ordered<T> {
    pub const fn new(rank: u8, name: &'static str, value: T) -> Ordered<T> {
        Ordered { rank, name, inner: Mutex::new(value) }
    }

    /// Like `Mutex::lock`, and in a debug build it panics, before waiting, if this thread holds a lock that is not above this
    /// one in the order (or this very lock).
    pub fn lock(&self) -> LockResult<OrderedGuard<'_, T>> {
        #[cfg(debug_assertions)]
        HELD.with(|held| {
            let held = held.borrow();
            if let Some((rank, name)) = held.iter().find(|(rank, _)| *rank >= self.rank) {
                let all: Vec<&str> = held.iter().map(|(_, name)| *name).collect();
                panic!("lock order: `{}` (rank {}) asked for while `{name}` (rank {rank}) is held; held: {all:?}", self.name, self.rank);
            }
        });
        match self.inner.lock() {
            Ok(guard) => Ok(self.guard(guard)),
            Err(poisoned) => Err(PoisonError::new(self.guard(poisoned.into_inner()))),
        }
    }

    fn guard<'a>(&self, guard: MutexGuard<'a, T>) -> OrderedGuard<'a, T> {
        #[cfg(debug_assertions)]
        HELD.with(|held| held.borrow_mut().push((self.rank, self.name)));
        OrderedGuard { guard, #[cfg(debug_assertions)] rank: self.rank, #[cfg(debug_assertions)] name: self.name }
    }
}

pub struct OrderedGuard<'a, T> {
    guard: MutexGuard<'a, T>,
    #[cfg(debug_assertions)]
    rank: u8,
    #[cfg(debug_assertions)]
    name: &'static str,
}

impl<T> std::ops::Deref for OrderedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for OrderedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[cfg(debug_assertions)]
impl<T> Drop for OrderedGuard<'_, T> {
    fn drop(&mut self) {
        HELD.with(|held| {
            let mut held = held.borrow_mut();
            // Guards can be let go in any order: the last entry that is this one's.
            if let Some(at) = held.iter().rposition(|entry| *entry == (self.rank, self.name)) {
                held.remove(at);
            }
        });
    }
}

/// In a debug build, panics when this thread holds a lock the main thread may ask for (every ranked lock but `RUN`, which only
/// threads of their own take), at a place where it is about to wait for the main thread or let another thread do it.
pub fn none_held(doing: &str) {
    #[cfg(debug_assertions)]
    HELD.with(|held| {
        let held: Vec<&str> = held.borrow().iter().filter(|(rank, _)| *rank != RUN).map(|(_, name)| *name).collect();
        assert!(held.is_empty(), "{doing} while holding {held:?}: the main thread may be waiting for one of them");
    });
    #[cfg(not(debug_assertions))]
    let _ = doing;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_taken_twice_by_one_thread_panics_instead_of_waiting() {
        let lock = Ordered::new(STATUS, "status", 1);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _first = lock.lock();
            let _second = lock.lock();
        }));
        assert!(result.is_err());
    }

    #[test]
    fn a_lock_above_the_one_held_is_refused_and_below_it_is_fine() {
        let (status, settings) = (Ordered::new(STATUS, "status", 1), Ordered::new(SETTINGS, "settings", 2));
        {
            let _outer = status.lock();
            let _inner = settings.lock();
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _inner = settings.lock();
            let _outer = status.lock();
        }));
        assert!(result.is_err(), "settings then status is the wrong way round");
    }

    #[test]
    fn the_search_downloads_start_lock_is_outside_the_settings_and_the_leaf_locks_it_asks_for() {
        let (start, settings, leaf) =
            (Ordered::new(SEARCH_START, "search_start", ()), Ordered::new(SETTINGS, "settings", ()), Ordered::new(LEAF, "leaf", ()));
        let _start = start.lock();
        let _settings = settings.lock();
        let _leaf = leaf.lock();
    }

    #[test]
    fn a_lock_let_go_can_be_taken_again_and_the_value_is_there() {
        let lock = Ordered::new(LEAF, "leaf", 5);
        *lock.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        assert_eq!(*lock.lock().unwrap_or_else(PoisonError::into_inner), 6);
    }

    #[test]
    fn none_held_panics_only_while_a_lock_is_held() {
        none_held("nothing held");
        let lock = Ordered::new(LEAF, "leaf", ());
        let run = Ordered::new(RUN, "run", ());
        let _run = run.lock();
        none_held("only the run lock held");
        let _guard = lock.lock();
        assert!(std::panic::catch_unwind(|| none_held("held")).is_err());
    }
}
