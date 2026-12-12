//! The question put before files are read and cut (`before_words`): the same gates as a batch for the encoder, and no
//! share of the graphics chip.

use governor::*;
use std::time::Duration;

const MB: u64 = 1 << 20;

fn clear() -> Readings {
    Readings::all_clear(100 * MB)
}

fn is_go(d: Decision) -> bool {
    matches!(d, Decision::Go { .. })
}

#[test]
fn reading_files_is_never_made_to_rest_for_the_graphics_chip() {
    let mut g = Governor::new(Limits::default());
    let now = Duration::from_secs(10);
    assert!(is_go(g.before_batch(&clear(), now, Work::Backlog)));
    g.after_batch(
        BatchCost {
            wall: Duration::from_secs(1),
            process_time: Duration::from_secs(1),
            tokens: 512,
        },
        &clear(),
        now + Duration::from_secs(1),
    );
    // The batch owes the chip a rest; files may be read through it.
    let soon = now + Duration::from_millis(1100);
    assert!(matches!(
        g.before_batch(&clear(), soon, Work::Backlog),
        Decision::Rest { .. }
    ));
    for _ in 0..100 {
        assert!(is_go(g.before_words(&clear(), soon, Work::Backlog)));
    }
}

#[test]
fn reading_files_leaves_the_encoders_debt_and_batch_size_alone() {
    let mut g = Governor::new(Limits::default());
    let now = Duration::from_secs(10);
    assert!(is_go(g.before_batch(&clear(), now, Work::Backlog)));
    g.after_batch(
        BatchCost {
            wall: Duration::from_millis(100),
            process_time: Duration::from_millis(100),
            tokens: 512,
        },
        &clear(),
        now,
    );
    let owed = g.before_batch(&clear(), now, Work::Backlog);
    for _ in 0..10 {
        let _ = g.before_words(&clear(), now, Work::Backlog);
    }
    assert_eq!(g.before_batch(&clear(), now, Work::Backlog), owed);
}

#[test]
fn the_hours_low_power_battery_and_heat_still_apply_to_reading_files() {
    let wait = |r: Readings, limits: Limits| {
        let mut g = Governor::new(limits);
        matches!(
            g.before_words(&r, Duration::from_secs(5), Work::Backlog),
            Decision::Wait { .. }
        )
    };
    assert!(wait(
        Readings {
            low_power: Some(true),
            ..clear()
        },
        Limits::default()
    ));
    assert!(wait(
        Readings {
            thermal: Some(Thermal::Serious),
            ..clear()
        },
        Limits::default()
    ));
    assert!(wait(
        Readings {
            power: Some(PowerSource::Battery { percent: Some(80) }),
            ..clear()
        },
        Limits {
            index_on_battery: false,
            ..Limits::default()
        }
    ));
    // `clear()` is noon, outside the night hours.
    assert!(wait(
        clear(),
        Limits {
            index_hours_on: true,
            index_hours: Hours::NIGHT,
            ..Limits::default()
        }
    ));
}

#[test]
fn a_fresh_file_passes_the_soft_gates_for_words_and_spends_none_of_the_hours_budget() {
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    let mut g = Governor::new(Limits::default());
    for _ in 0..1000 {
        assert!(is_go(g.before_words(
            &low,
            Duration::from_secs(5),
            Work::Fresh
        )));
    }
    // The budget for batches is whole: a fresh batch still gets through the closed gate.
    assert!(is_go(g.before_batch(
        &low,
        Duration::from_secs(5),
        Work::Fresh
    )));
}

#[test]
fn heat_stops_a_fresh_file_too() {
    let mut g = Governor::new(Limits::default());
    let hot = Readings {
        thermal: Some(Thermal::Critical),
        ..clear()
    };
    assert!(matches!(
        g.before_words(&hot, Duration::from_secs(5), Work::Fresh),
        Decision::Wait { why: Why::Hot, .. }
    ));
}

#[test]
fn over_the_memory_limit_is_a_restart_for_words_too() {
    let mut g = Governor::new(Limits::default());
    let r = Readings::all_clear(900 * MB);
    assert!(matches!(
        g.before_words(&r, Duration::from_secs(5), Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn the_thread_limit_is_the_same() {
    let mut g = Governor::new(Limits::default());
    match g.before_words(&clear(), Duration::ZERO, Work::Backlog) {
        Decision::Go { threads, .. } => assert_eq!(threads, 2),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_restarted_process_that_went_over_while_reading_words_is_restarted_if_words_were_committed() {
    let over = Readings::all_clear(900 * MB);
    let mut g = Governor::restarted(Limits::default());
    g.words_committed(MIN_FILES_BEFORE_RESTART as usize);
    assert!(matches!(
        g.before_words(&over, Duration::from_secs(5), Work::Backlog),
        Decision::Restart { .. }
    ));
    // One short of the number, and it is a loop: stopped for good.
    let mut g = Governor::restarted(Limits::default());
    g.words_committed(MIN_FILES_BEFORE_RESTART as usize - 1);
    assert!(matches!(
        g.before_words(&over, Duration::from_secs(5), Work::Backlog),
        Decision::Stop { .. }
    ));
}

#[test]
fn words_committed_do_not_excuse_a_restart_loop_in_the_encoders_gate() {
    // The limit is met with the encoder loaded and no vector committed: a restart would start from the same place.
    let over = Readings::all_clear(900 * MB);
    let mut g = Governor::restarted(Limits::default());
    g.words_committed(1000);
    assert!(matches!(
        g.before_batch(&over, Duration::from_secs(5), Work::Backlog),
        Decision::Stop { .. }
    ));
}

#[test]
fn words_committed_and_vectors_committed_add_up_while_reading() {
    let over = Readings::all_clear(900 * MB);
    let mut g = Governor::restarted(Limits::default());
    g.words_committed(6);
    for _ in 0..4 {
        g.file_finished();
    }
    assert!(matches!(
        g.before_words(&over, Duration::from_secs(5), Work::Backlog),
        Decision::Restart { .. }
    ));
}
