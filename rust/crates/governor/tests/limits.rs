use governor::{GraphicsShare, Hours, Limits};

#[test]
fn defaults_are_what_the_architecture_says() {
    let d = Limits::default();
    assert_eq!((d.memory_mb, d.threads), (400, 2));
    assert_eq!(d.share, GraphicsShare::Balanced);
    assert!(
        d.pause_on_low_power
            && d.index_on_battery
            && !d.index_hours_on
            && !d.quiet_when_person_active
    );
}

#[test]
fn defaults_fit_their_own_ranges() {
    let c = Limits::default().clamped(8);
    assert!(c.changes.is_empty(), "{:?}", c.changes);
}

#[test]
fn memory_below_what_the_model_needs_is_raised_and_reported() {
    let c = Limits {
        memory_mb: 100,
        ..Limits::default()
    }
    .clamped(8);
    assert_eq!(c.limits.memory_mb, 300);
    assert_eq!(c.changes.len(), 1);
    assert_eq!(c.changes[0].field, "memoryMb");
}

#[test]
fn memory_above_the_most_is_lowered() {
    assert_eq!(
        Limits {
            memory_mb: 100_000,
            ..Limits::default()
        }
        .clamped(8)
        .limits
        .memory_mb,
        4096
    );
}

#[test]
fn threads_are_held_to_the_performance_cores() {
    let c = Limits {
        threads: 8,
        ..Limits::default()
    }
    .clamped(4);
    assert_eq!(c.limits.threads, 4);
    assert_eq!(c.changes[0].field, "threads");
}

#[test]
fn zero_threads_become_one() {
    assert_eq!(
        Limits {
            threads: 0,
            ..Limits::default()
        }
        .clamped(4)
        .limits
        .threads,
        1
    );
}

#[test]
fn default_threads_fit_a_one_core_machine() {
    let c = Limits::default().clamped(1);
    assert_eq!(c.limits.threads, 1);
    assert_eq!(c.changes.len(), 1);
}

#[test]
fn battery_percent_past_the_most_is_lowered() {
    assert_eq!(
        Limits {
            min_battery_percent: 100,
            ..Limits::default()
        }
        .clamped(8)
        .limits
        .min_battery_percent,
        95
    );
}

#[test]
fn hours_past_a_day_wrap_and_are_reported() {
    let c = Limits {
        index_hours: Hours {
            start: 1500,
            end: 60,
        },
        ..Limits::default()
    }
    .clamped(8);
    assert_eq!(c.limits.index_hours, Hours { start: 60, end: 60 });
    assert_eq!(c.changes[0].field, "indexHours.start");
}

#[test]
fn an_empty_settings_object_gives_the_defaults() {
    assert_eq!(
        serde_json::from_str::<Limits>("{}").unwrap(),
        Limits::default()
    );
}

#[test]
fn settings_use_the_shells_camel_case_names() {
    let l: Limits = serde_json::from_str(
        r#"{"memoryMb":600,"share":"quiet","indexHoursOn":true,"indexHours":{"start":1,"end":2}}"#,
    )
    .unwrap();
    assert_eq!(
        (l.memory_mb, l.share, l.index_hours_on, l.index_hours),
        (600, GraphicsShare::Quiet, true, Hours { start: 1, end: 2 })
    );
}

#[test]
fn a_misspelled_setting_is_an_error_not_a_default() {
    assert!(serde_json::from_str::<Limits>(r#"{"memoryMB":600}"#).is_err());
}
