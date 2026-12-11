//! Time slept past a rest (timers are coalesced, most of all in a process at utility priority: 25 ms sleeps were
//! measured to last 170 ms there) and time spent between batches count as rest already taken, as a credit.

use governor::*;
use std::time::Duration;

const MB: u64 = 1 << 20;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}
fn clear() -> Readings {
    Readings::all_clear(100 * MB)
}
fn cost(process_ms: u64) -> BatchCost {
    BatchCost {
        wall: ms(process_ms),
        process_time: ms(process_ms),
        tokens: 512,
    }
}
fn balanced() -> Governor {
    Governor::new(Limits {
        share: GraphicsShare::Balanced,
        ..Limits::default()
    })
}
fn go(g: &mut Governor, now: Duration) {
    let d = g.before_batch(&clear(), now, Work::Backlog);
    assert!(matches!(d, Decision::Go { .. }), "{d:?}");
}
fn rest_after(g: &mut Governor, now: Duration) -> Duration {
    match g.before_batch(&clear(), now, Work::Backlog) {
        Decision::Rest {
            duration,
            why: Why::GraphicsShare,
        } => duration,
        other => panic!("{other:?}"),
    }
}

#[test]
fn time_slept_too_long_pays_the_next_rest() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    assert_eq!(rest_after(&mut g, ms(100)), ms(100));
    go(&mut g, ms(260)); // woke 60 ms late
    g.after_batch(cost(100), &clear(), ms(360));
    assert_eq!(rest_after(&mut g, ms(360)), ms(40));
}

#[test]
fn time_spent_between_batches_counts_as_rest_taken() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    // 180 ms of reading and committing: the debt (100 ms) is paid, 80 ms over
    go(&mut g, ms(280));
    g.after_batch(cost(100), &clear(), ms(380));
    assert_eq!(rest_after(&mut g, ms(380)), ms(20));
}

#[test]
fn the_credit_is_capped_at_250_ms() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    go(&mut g, secs(5)); // 4.8 s too late
    let mut now = secs(5);
    let mut rests = Vec::new();
    for _ in 0..3 {
        g.after_batch(cost(100), &clear(), now + ms(100));
        now += ms(100);
        let r = rest_after(&mut g, now);
        rests.push(r);
        now += r;
        go(&mut g, now);
    }
    // 250 ms of credit: 90 ms used each time, a rest is never under 10 ms; then 70 left, 30 used...
    assert_eq!(rests, vec![ms(10), ms(10), ms(30)]);
}

#[test]
fn two_batches_never_run_with_less_than_10_ms_between_them() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    go(&mut g, secs(5));
    g.after_batch(cost(100), &clear(), secs(5) + ms(100));
    assert!(rest_after(&mut g, secs(5) + ms(100)) >= ms(10));
}

#[test]
fn a_rest_owed_that_is_shorter_than_10_ms_is_still_asked_in_full_only() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(4), &clear(), ms(4));
    assert_eq!(rest_after(&mut g, ms(4)), ms(4));
}

#[test]
fn no_credit_builds_while_waiting_for_hours_heat_or_power() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&low, ms(150), Work::Backlog),
        Decision::Wait { .. }
    ));
    // ten minutes later the gate is open
    go(&mut g, secs(600));
    g.after_batch(cost(100), &clear(), secs(600) + ms(100));
    assert_eq!(rest_after(&mut g, secs(600) + ms(100)), ms(100));
}

#[test]
fn credit_from_before_a_wait_does_not_outlive_it() {
    let mut g = balanced();
    go(&mut g, Duration::ZERO);
    g.after_batch(cost(100), &clear(), ms(100));
    go(&mut g, ms(400)); // 300 ms late: 250 of credit
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&low, ms(450), Work::Backlog),
        Decision::Wait { .. }
    ));
    go(&mut g, secs(60));
    g.after_batch(cost(100), &clear(), secs(60) + ms(100));
    assert_eq!(rest_after(&mut g, secs(60) + ms(100)), ms(100));
}

struct Lcg(u64);
impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as f64) / ((1u64 << 31) as f64)
    }
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
}

struct Run {
    busy_share: f64,
    least_gap: Duration,
}

/// A minute of batches of `batch_ms` (low, high) at `fraction` of share; every sleep ends up to `overshoot_ms` late;
/// `between_ms` of other work follows every batch.
fn minute(
    fraction: f64,
    batch_ms: (f64, f64),
    overshoot_ms: f64,
    between_ms: f64,
    seed: u64,
) -> Run {
    let (share, thermal) = match fraction {
        f if f < 0.2 => (GraphicsShare::Quiet, Thermal::Fair), // 0.25 halved
        f if f < 0.4 => (GraphicsShare::Quiet, Thermal::Nominal),
        _ => (GraphicsShare::Balanced, Thermal::Nominal),
    };
    let readings = Readings {
        thermal: Some(thermal),
        ..clear()
    };
    let mut g = Governor::new(Limits {
        share,
        ..Limits::default()
    });
    let mut rng = Lcg(seed);
    let (mut now, mut busy, mut last_end) = (Duration::ZERO, 0.0, None::<Duration>);
    let mut least_gap = Duration::MAX;
    while now < secs(60) {
        match g.before_batch(&readings, now, Work::Backlog) {
            Decision::Go { .. } => {
                if let Some(end) = last_end {
                    least_gap = least_gap.min(now - end);
                }
                let t = Duration::from_secs_f64(rng.between(batch_ms.0, batch_ms.1) / 1000.0);
                busy += t.as_secs_f64();
                now += t;
                g.after_batch(
                    BatchCost {
                        wall: t,
                        process_time: t,
                        tokens: 512,
                    },
                    &readings,
                    now,
                );
                last_end = Some(now);
                now += Duration::from_secs_f64(between_ms / 1000.0);
            }
            Decision::Rest { duration, .. } => {
                now += duration + Duration::from_secs_f64(rng.between(0.0, overshoot_ms) / 1000.0);
            }
            other => panic!("{other:?}"),
        }
    }
    Run {
        busy_share: busy / now.as_secs_f64(),
        least_gap,
    }
}

#[test]
fn a_minute_with_late_sleeps_stays_within_3_points_under_and_1_over() {
    // What a sleep can give: a cycle of one batch and one sleep is never shorter than the batch plus 10 ms plus the
    // average lateness, so where the setting asks for less rest than that, the best possible share is that one.
    let mut worst_under: f64 = 0.0;
    for fraction in [0.125, 0.25, 0.5] {
        for batch in [(50.0, 50.0), (50.0, 300.0), (300.0, 300.0)] {
            for overshoot in [0.0, 40.0, 150.0] {
                let run = minute(fraction, batch, overshoot, 0.0, 11);
                let mean = (batch.0 + batch.1) / 2.0;
                let reachable = mean / (mean + 10.0 + overshoot / 2.0);
                let want = fraction.min(reachable);
                let label = format!(
                    "share {fraction} batch {batch:?} overshoot {overshoot}: {:.4} (want {want:.4})",
                    run.busy_share
                );
                assert!(run.busy_share <= fraction + 0.01, "{label}");
                assert!(run.busy_share >= want - 0.03, "{label}");
                worst_under = worst_under.max(want - run.busy_share);
            }
        }
    }
    assert!(worst_under < 0.03);
}

#[test]
fn other_work_between_batches_is_rest_too() {
    // 40 ms of reading files and committing after every batch of 50 to 300 ms
    for fraction in [0.125, 0.25, 0.5] {
        let run = minute(fraction, (50.0, 300.0), 0.0, 40.0, 5);
        assert!(
            (run.busy_share - fraction).abs() < 0.02,
            "{fraction}: {}",
            run.busy_share
        );
    }
}

#[test]
fn in_a_minute_batches_are_never_closer_than_10_ms() {
    for overshoot in [0.0, 150.0] {
        let run = minute(0.5, (50.0, 300.0), overshoot, 0.0, 3);
        assert!(run.least_gap >= ms(10), "{:?}", run.least_gap);
    }
}
