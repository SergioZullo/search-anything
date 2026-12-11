use governor::{Decision, StopSignal, Waited, Why, wait_on};
use std::time::{Duration, Instant};

#[test]
fn a_stop_wakes_a_long_rest_at_once() {
    let stop = StopSignal::new();
    let other = stop.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        other.stop();
        Instant::now()
    });
    let decision = Decision::Rest {
        duration: Duration::from_secs(10),
        why: Why::GraphicsShare,
    };
    let outcome = wait_on(&decision, &stop);
    let returned = Instant::now();
    let set_at = setter.join().unwrap();
    assert_eq!(outcome, Waited::Stopped);
    assert!(
        returned.duration_since(set_at) < Duration::from_millis(100),
        "took {:?}",
        returned.duration_since(set_at)
    );
}

/// Background priority can coalesce timers, so a stop must not depend on a timer firing in time. A notified wake-up is
/// not a timer, and this checks it with the priority lowered.
#[test]
fn a_stop_wakes_a_long_rest_at_once_from_a_thread_at_background_priority() {
    let stop = StopSignal::new();
    let other = stop.clone();
    let waiter = std::thread::spawn(move || {
        governor::lower_priority(governor::Scope::Thread).unwrap();
        let outcome = wait_on(
            &Decision::Rest {
                duration: Duration::from_secs(10),
                why: Why::GraphicsShare,
            },
            &other,
        );
        (outcome, Instant::now())
    });
    std::thread::sleep(Duration::from_millis(50));
    let set_at = Instant::now();
    stop.stop();
    let (outcome, returned) = waiter.join().unwrap();
    assert_eq!(outcome, Waited::Stopped);
    assert!(
        returned.duration_since(set_at) < Duration::from_millis(100),
        "took {:?}",
        returned.duration_since(set_at)
    );
}

#[test]
fn a_stop_wakes_a_long_wait_at_once_from_a_thread_at_background_priority() {
    let stop = StopSignal::new();
    let other = stop.clone();
    let waiter = std::thread::spawn(move || {
        governor::lower_priority(governor::Scope::Thread).unwrap();
        let outcome = wait_on(
            &Decision::Wait {
                recheck: Duration::from_secs(60),
                why: Why::OutsideHours,
            },
            &other,
        );
        (outcome, Instant::now())
    });
    std::thread::sleep(Duration::from_millis(50));
    let set_at = Instant::now();
    stop.stop();
    let (outcome, returned) = waiter.join().unwrap();
    assert_eq!(outcome, Waited::Stopped);
    assert!(
        returned.duration_since(set_at) < Duration::from_millis(100),
        "took {:?}",
        returned.duration_since(set_at)
    );
}

#[test]
fn a_stop_already_given_is_seen_at_once() {
    let stop = StopSignal::new();
    stop.stop();
    assert!(stop.is_stopped());
    let started = Instant::now();
    assert_eq!(
        wait_on(
            &Decision::Wait {
                recheck: Duration::from_secs(60),
                why: Why::Hot
            },
            &stop
        ),
        Waited::Stopped
    );
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn wait_on_takes_its_time_when_not_stopped() {
    let stop = StopSignal::new();
    let started = Instant::now();
    let outcome = wait_on(
        &Decision::Rest {
            duration: Duration::from_millis(120),
            why: Why::GraphicsShare,
        },
        &stop,
    );
    assert_eq!(outcome, Waited::Done);
    assert!(started.elapsed() >= Duration::from_millis(120));
    assert!(!stop.is_stopped());
}

#[test]
fn wait_on_does_not_sleep_for_go() {
    let started = Instant::now();
    let go = Decision::Go {
        max_tokens_in_batch: 512,
        threads: 2,
    };
    assert_eq!(wait_on(&go, &StopSignal::new()), Waited::Done);
    assert!(started.elapsed() < Duration::from_millis(5));
}
