//! Do threads made by a thread at QoS background inherit it? llama.cpp makes its own pthreads from the thread that
//! calls it. Prints the QoS class (0x09 background, 0x11 utility, 0x15 default, 0x19 user initiated) of this thread,
//! of a std thread and of a plain pthread made from it, before and after `lower_priority`.

use governor::{Scope, current_qos_class, lower_priority, qos_of_new_pthread};

fn show(label: &str) {
    let std_thread = std::thread::spawn(current_qos_class).join().ok().flatten();
    println!(
        "{label:<28} this thread {:?}   std thread made from it {:?}   pthread made from it {:?}",
        current_qos_class(),
        std_thread,
        qos_of_new_pthread()
    );
}

fn main() -> std::io::Result<()> {
    // From the main thread, then from a worker, the way indexing runs.
    std::thread::spawn(|| -> std::io::Result<()> {
        show("worker, normal");
        lower_priority(Scope::ThreadUtility)?;
        show("worker, utility");
        lower_priority(Scope::Thread)?;
        show("worker, background");
        Ok(())
    })
    .join()
    .map_err(|_| std::io::Error::other("worker panicked"))?
}
