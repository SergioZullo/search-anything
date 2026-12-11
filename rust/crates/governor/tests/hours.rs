//! The hours rules, against what `IndexHours.swift` answers. The expectations below were produced by compiling that
//! file with a small main and asking it, with Europe/Zurich as the calendar, for 2026-03-29 (02:00 jumps to 03:00)
//! and 2026-10-25 (03:00 falls back to 02:00). Swift only looks at the clock's face, so a night is a list of minutes.

use governor::{Decision, Governor, Hours, Limits, Readings, Why, Work};
use std::time::Duration;

fn h(hh: u32, mm: u32) -> u32 {
    hh * 60 + mm
}

fn answers(hours: Hours, minutes: &[u32]) -> Vec<bool> {
    minutes.iter().map(|m| hours.contains(*m)).collect()
}

#[test]
fn night_crosses_midnight() {
    let night = Hours::NIGHT;
    assert!(!night.contains(h(0, 59)));
    assert!(night.contains(h(1, 0)));
    assert!(night.contains(h(6, 59)));
    assert!(!night.contains(h(7, 0)));
}

#[test]
fn hours_over_midnight_include_both_sides() {
    let late = Hours {
        start: h(22, 0),
        end: h(6, 0),
    };
    assert_eq!(
        answers(
            late,
            &[h(21, 59), h(22, 0), h(23, 59), 0, h(5, 59), h(6, 0)]
        ),
        [false, true, true, true, true, false]
    );
}

#[test]
fn same_start_and_end_is_all_day() {
    let all = Hours {
        start: 300,
        end: 300,
    };
    assert_eq!(answers(all, &[0, 299, 300, 1439]), [true; 4]);
    assert_eq!(all.minutes_until_change(10), None);
}

#[test]
fn numbers_wrap_into_a_day_as_swift_does() {
    assert_eq!(
        Hours::new(-60, 1500),
        Hours {
            start: 1380,
            end: 60
        }
    );
    assert!(
        Hours {
            start: 1500,
            end: 1560
        }
        .contains(h(1, 30)),
        "25:00-26:00 is 01:00-02:00"
    );
}

#[test]
fn spring_forward_skipped_start_counts_once_the_clock_has_passed_it() {
    // 02:30-07:00; the clock goes 01:30 -> 03:00. Swift: false x4 (00:00 to 01:30), then true.
    let night = Hours {
        start: h(2, 30),
        end: h(7, 0),
    };
    let clock = [0, 30, 60, 90, h(3, 0), h(3, 30), h(6, 30)];
    assert_eq!(
        answers(night, &clock),
        [false, false, false, false, true, true, true]
    );
}

#[test]
fn spring_forward_skipped_end_counts_as_ended() {
    // 01:00-02:30; 01:00 and 01:30 are true, then 03:00 is false.
    let short = Hours {
        start: h(1, 0),
        end: h(2, 30),
    };
    assert_eq!(
        answers(short, &[0, 30, 60, 90, h(3, 0), h(3, 30)]),
        [false, false, true, true, false, false]
    );
}

#[test]
fn fall_back_repeated_half_hour_counts_both_times() {
    // 02:30-07:00; the clock reads 02:00 and 02:30 twice. Swift: f f f t | f t t.
    let night = Hours {
        start: h(2, 30),
        end: h(7, 0),
    };
    let clock = [
        h(1, 0),
        h(1, 30),
        h(2, 0),
        h(2, 30),
        h(2, 0),
        h(2, 30),
        h(3, 0),
    ];
    assert_eq!(
        answers(night, &clock),
        [false, false, false, true, false, true, true]
    );
}

#[test]
fn fall_back_repeated_hour_inside_the_hours() {
    // 02:00-03:00 on a night with two 02:xx: Swift says true for all four, false at 03:00 and after.
    let hour = Hours {
        start: h(2, 0),
        end: h(3, 0),
    };
    let clock = [
        h(1, 0),
        h(1, 30),
        h(2, 0),
        h(2, 30),
        h(2, 0),
        h(2, 30),
        h(3, 0),
        h(3, 30),
    ];
    assert_eq!(
        answers(hour, &clock),
        [false, false, true, true, true, true, false, false]
    );
}

#[test]
fn minutes_until_change_counts_the_clock_face() {
    let night = Hours::NIGHT;
    assert_eq!(night.minutes_until_change(0), Some(60));
    assert_eq!(night.minutes_until_change(h(3, 0)), Some(h(4, 0)));
    assert_eq!(night.minutes_until_change(h(8, 0)), Some(h(17, 0)));
}

fn with_hours(minute: Option<u32>) -> (Governor, Readings) {
    let limits = Limits {
        index_hours_on: true,
        ..Limits::default()
    };
    let readings = Readings {
        local_minute: minute,
        ..Readings::all_clear(100 << 20)
    };
    (Governor::new(limits), readings)
}

#[test]
fn governor_waits_outside_the_hours_and_rechecks_within_a_minute() {
    let (mut g, r) = with_hours(Some(h(12, 0)));
    match g.before_batch(&r, Duration::ZERO, Work::Backlog) {
        Decision::Wait {
            recheck,
            why: Why::OutsideHours,
        } => assert!(recheck <= Duration::from_secs(60)),
        other => panic!("expected a wait for the hours, got {other:?}"),
    }
}

#[test]
fn governor_goes_inside_the_hours() {
    let (mut g, r) = with_hours(Some(h(3, 0)));
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Go { .. }
    ));
}

#[test]
fn governor_goes_when_hours_are_off_at_any_time() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        local_minute: Some(h(12, 0)),
        ..Readings::all_clear(100 << 20)
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Go { .. }
    ));
}

#[test]
fn governor_does_not_guess_the_time_when_the_clock_is_unreadable() {
    let (mut g, r) = with_hours(None);
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::Unreadable(governor::Reading::Clock),
            ..
        }
    ));
}
