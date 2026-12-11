//! The audit's findings: a thread cap that is real, a clock that goes back, extreme numbers, a batch never reported.

use governor::*;
use std::time::Duration;

const MB: u64 = 1 << 20;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}
fn clear() -> Readings {
    Readings::all_clear(100 * MB)
}
fn cost(process: Duration) -> BatchCost {
    BatchCost {
        wall: process,
        process_time: process,
        tokens: 512,
    }
}
fn threads_of(decision: Decision) -> u32 {
    match decision {
        Decision::Go { threads, .. } => threads,
        other => panic!("{other:?}"),
    }
}
fn greedy() -> Limits {
    Limits {
        threads: 100,
        ..Limits::default()
    }
}

#[test]
fn threads_are_capped_at_the_performance_cores_given() {
    let mut g = Governor::with_perf_cores(greedy(), 4);
    assert_eq!(
        threads_of(g.before_batch(&clear(), Duration::ZERO, Work::Backlog)),
        4
    );
    let mut g = Governor::restarted_with_perf_cores(greedy(), 6);
    assert_eq!(
        threads_of(g.before_batch(&clear(), Duration::ZERO, Work::Backlog)),
        6
    );
}

#[test]
fn threads_are_capped_at_eight_when_the_cores_are_not_known() {
    let mut g = Governor::new(greedy());
    assert_eq!(
        threads_of(g.before_batch(&clear(), Duration::ZERO, Work::Backlog)),
        8
    );
    let mut g = Governor::restarted(greedy());
    assert_eq!(
        threads_of(g.before_batch(&clear(), Duration::ZERO, Work::Backlog)),
        8
    );
}

#[test]
fn a_clock_that_goes_back_does_not_cause_two_hours_of_rest() {
    let mut g = Governor::new(Limits {
        share: GraphicsShare::Quiet,
        ..Limits::default()
    });
    let late = secs(7200);
    assert!(matches!(
        g.before_batch(&clear(), late, Work::Backlog),
        Decision::Go { .. }
    ));
    g.after_batch(cost(secs(1000)), &clear(), late);
    // The clock jumps back two hours.
    let back = Duration::ZERO;
    let decision = g.before_batch(&clear(), back, Work::Backlog);
    assert!(matches!(decision, Decision::Rest { .. }), "{decision:?}");
    // The debt was never more than MAX_DEBT from the time now.
    assert!(matches!(
        g.before_batch(&clear(), MAX_DEBT + Duration::from_millis(1), Work::Backlog),
        Decision::Go { .. }
    ));
}

#[test]
fn the_largest_times_do_not_panic() {
    let mut g = Governor::new(Limits::default());
    let _ = g.before_batch(&clear(), Duration::MAX, Work::Backlog);
    g.after_batch(cost(Duration::MAX), &clear(), Duration::MAX);
    let _ = g.before_batch(&clear(), Duration::MAX, Work::Backlog);
    let on_battery = Readings {
        power: Some(PowerSource::Battery { percent: Some(5) }),
        ..clear()
    };
    for _ in 0..3 {
        let _ = g.before_batch(&on_battery, Duration::MAX, Work::Fresh);
        g.after_batch(cost(Duration::MAX), &on_battery, Duration::MAX);
    }
    let _ = g.before_batch(&on_battery, Duration::MAX, Work::Fresh);
    g.after_batch(
        BatchCost {
            wall: Duration::MAX,
            process_time: Duration::MAX,
            tokens: u32::MAX,
        },
        &clear(),
        Duration::ZERO,
    );
}

#[test]
fn fresh_work_allowed_through_a_closed_gate_and_never_reported_does_not_run_for_ever() {
    let on_battery = Readings {
        power: Some(PowerSource::Battery { percent: Some(5) }),
        ..clear()
    };
    let mut g = Governor::new(Limits::default());
    let mut first_stop = None;
    for step in 0..6000u64 {
        match g.before_batch(&on_battery, secs(step), Work::Fresh) {
            // A short rest for the graphics chip is not the gate closing: time goes on.
            Decision::Go { .. } | Decision::Rest { .. } => {}
            _ => {
                first_stop = Some(step);
                break;
            }
        }
        // No `after_batch`: the caller lost the batch.
    }
    let step = first_stop.expect("went on for ever");
    assert!(step < 5000, "{step}");
    assert!(g.unfinished_batches() > 100);
}

#[test]
fn a_reported_batch_is_not_counted_as_lost() {
    let mut g = Governor::new(Limits::default());
    for step in 0..10u64 {
        let now = secs(step * 10);
        assert!(matches!(
            g.before_batch(&clear(), now, Work::Backlog),
            Decision::Go { .. }
        ));
        g.after_batch(cost(Duration::from_millis(10)), &clear(), now);
    }
    assert_eq!(g.unfinished_batches(), 0);
}
