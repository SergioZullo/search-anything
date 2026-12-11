//! A thread at background priority: what its own threads get. Measured on macOS 26 (examples/qos_inherit.rs): a std
//! thread and a plain pthread made from a thread at background or utility start at the default class, 0x15. So
//! `lower_priority` has to be called on each thread that works, and threads made by a C library (llama.cpp's)
//! are not lowered by it.
#![cfg(target_os = "macos")]

use governor::{Scope, current_qos_class, lower_priority, qos_of_new_pthread};

const BACKGROUND: u32 = 0x09;
const DEFAULT: u32 = 0x15;

#[test]
fn lowering_a_thread_sets_its_class() {
    std::thread::spawn(|| {
        lower_priority(Scope::Thread).unwrap();
        assert_eq!(current_qos_class(), Some(BACKGROUND));
    })
    .join()
    .unwrap();
}

#[test]
fn threads_made_from_a_lowered_thread_do_not_inherit_it() {
    // If this ever fails the system started to inherit: change the docs of `Scope` and `lower_priority`.
    std::thread::spawn(|| {
        lower_priority(Scope::Thread).unwrap();
        let child = std::thread::spawn(current_qos_class).join().unwrap();
        assert_eq!(child, Some(DEFAULT));
        assert_eq!(qos_of_new_pthread(), Some(DEFAULT));
    })
    .join()
    .unwrap();
}
