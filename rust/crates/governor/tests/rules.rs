//! Every rule, with a clock that is only a number.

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
fn limits(share: GraphicsShare) -> Limits {
    Limits {
        share,
        ..Limits::default()
    }
}
fn is_go(d: Decision) -> bool {
    matches!(d, Decision::Go { .. })
}

// ---- the gates ----

#[test]
fn goes_when_all_is_clear() {
    let mut g = Governor::new(Limits::default());
    match g.before_batch(&clear(), Duration::ZERO, Work::Backlog) {
        Decision::Go {
            max_tokens_in_batch,
            threads,
        } => {
            assert_eq!(threads, 2);
            assert!((256..=2048).contains(&max_tokens_in_batch));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn low_power_mode_waits() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::LowPowerMode,
            ..
        }
    ));
}

#[test]
fn low_power_mode_is_ignored_when_the_rule_is_off() {
    let mut g = Governor::new(Limits {
        pause_on_low_power: false,
        ..Limits::default()
    });
    let r = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(is_go(g.before_batch(&r, Duration::ZERO, Work::Backlog)));
}

#[test]
fn battery_waits_when_not_allowed() {
    let mut g = Governor::new(Limits {
        index_on_battery: false,
        ..Limits::default()
    });
    let r = Readings {
        power: Some(PowerSource::Battery { percent: Some(90) }),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::OnBattery,
            ..
        }
    ));
}

#[test]
fn battery_is_fine_when_allowed_and_charged() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        power: Some(PowerSource::Battery { percent: Some(80) }),
        ..clear()
    };
    assert!(is_go(g.before_batch(&r, Duration::ZERO, Work::Backlog)));
}

#[test]
fn battery_below_the_minimum_waits() {
    let mut g = Governor::new(Limits {
        min_battery_percent: 30,
        ..Limits::default()
    });
    let r = Readings {
        power: Some(PowerSource::Battery { percent: Some(29) }),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::BatteryLow {
                percent: 29,
                min: 30
            },
            ..
        }
    ));
}

#[test]
fn a_low_charge_does_not_matter_on_a_charger() {
    let mut g = Governor::new(Limits {
        min_battery_percent: 30,
        ..Limits::default()
    });
    assert!(is_go(g.before_batch(
        &clear(),
        Duration::ZERO,
        Work::Backlog
    )));
}

#[test]
fn serious_and_critical_heat_wait() {
    for t in [Thermal::Serious, Thermal::Critical] {
        let mut g = Governor::new(Limits::default());
        let r = Readings {
            thermal: Some(t),
            ..clear()
        };
        assert!(
            matches!(
                g.before_batch(&r, Duration::ZERO, Work::Backlog),
                Decision::Wait { why: Why::Hot, .. }
            ),
            "{t:?}"
        );
    }
}

#[test]
fn fair_heat_halves_the_share() {
    // Balanced is 50%: a 100 ms batch is followed by 100 ms of rest. Halved to 25%: 300 ms.
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    let hot = Readings {
        thermal: Some(Thermal::Fair),
        ..clear()
    };
    g.after_batch(cost(100), &hot, Duration::ZERO);
    assert_eq!(
        g.before_batch(&hot, Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: ms(300),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn critical_memory_pressure_waits() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        pressure: Some(Pressure::Critical),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::MemoryPressureCritical,
            ..
        }
    ));
}

#[test]
fn memory_pressure_warning_rests_once_before_each_batch() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        pressure: Some(Pressure::Warning),
        ..clear()
    };
    let first = g.before_batch(&r, Duration::ZERO, Work::Backlog);
    let Decision::Rest {
        duration,
        why: Why::MemoryPressure,
    } = first
    else {
        panic!("{first:?}")
    };
    assert!(duration >= secs(1));
    assert!(is_go(g.before_batch(&r, duration, Work::Backlog)));
    g.after_batch(cost(100), &r, duration + ms(100));
    // the next batch is preceded by a rest again
    assert!(matches!(
        g.before_batch(&r, secs(10), Work::Backlog),
        Decision::Rest {
            why: Why::MemoryPressure,
            ..
        }
    ));
}

// ---- readings that fail ----

#[test]
fn an_unreadable_footprint_stops_work_rather_than_switching_the_limit_off() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        footprint_bytes: None,
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::Unreadable(Reading::Footprint),
            ..
        }
    ));
}

#[test]
fn an_unreadable_temperature_works_at_half_share_and_says_so() {
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    let r = Readings {
        thermal: None,
        ..clear()
    };
    assert!(is_go(g.before_batch(&r, Duration::ZERO, Work::Backlog)));
    assert!(g.unreadable().contains(Reading::Thermal));
    g.after_batch(cost(100), &r, Duration::ZERO);
    assert_eq!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: ms(300),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn nothing_is_unreadable_when_everything_is_read() {
    let mut g = Governor::new(Limits::default());
    g.before_batch(&clear(), Duration::ZERO, Work::Backlog);
    assert!(g.unreadable().is_empty());
}

#[test]
fn an_unreadable_power_source_waits_when_battery_is_not_allowed() {
    let mut g = Governor::new(Limits {
        index_on_battery: false,
        ..Limits::default()
    });
    let r = Readings {
        power: None,
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&r, Duration::ZERO, Work::Backlog),
        Decision::Wait {
            why: Why::Unreadable(Reading::Power),
            ..
        }
    ));
}

// ---- memory limit and restarts ----

fn over() -> Readings {
    Readings::all_clear(401 * MB)
}

#[test]
fn over_the_memory_limit_after_a_batch_means_restart() {
    let mut g = Governor::new(Limits::default());
    g.after_batch(cost(100), &over(), Duration::ZERO);
    assert!(matches!(
        g.before_batch(&clear(), secs(1), Work::Backlog),
        Decision::Restart {
            why: Why::OverMemoryLimit,
            ..
        }
    ));
}

#[test]
fn at_the_limit_exactly_is_not_over() {
    let mut g = Governor::new(Limits::default());
    g.after_batch(cost(100), &Readings::all_clear(400 * MB), Duration::ZERO);
    assert!(!matches!(
        g.before_batch(&Readings::all_clear(400 * MB), secs(5), Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn restart_is_asked_even_when_the_footprint_is_only_seen_before_the_batch() {
    let mut g = Governor::new(Limits::default());
    assert!(matches!(
        g.before_batch(&over(), Duration::ZERO, Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn restart_comes_before_the_hours_wait() {
    let mut g = Governor::new(Limits {
        index_hours_on: true,
        ..Limits::default()
    });
    assert!(matches!(
        g.before_batch(&over(), Duration::ZERO, Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn a_fresh_process_that_goes_over_after_few_files_does_not_loop() {
    let mut g = Governor::restarted(Limits::default());
    for _ in 0..3 {
        g.file_finished();
    }
    assert_eq!(
        g.before_batch(&over(), Duration::ZERO, Work::Backlog),
        Decision::Stop {
            why: Why::RestartLoop
        }
    );
}

#[test]
fn the_stop_is_sticky() {
    let mut g = Governor::restarted(Limits::default());
    g.before_batch(&over(), Duration::ZERO, Work::Backlog);
    assert!(matches!(
        g.before_batch(&clear(), secs(100), Work::Backlog),
        Decision::Stop {
            why: Why::RestartLoop
        }
    ));
}

#[test]
fn a_fresh_process_that_got_through_enough_files_may_restart_again() {
    let mut g = Governor::restarted(Limits::default());
    for _ in 0..MIN_FILES_BEFORE_RESTART {
        g.file_finished();
    }
    assert!(matches!(
        g.before_batch(&over(), Duration::ZERO, Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn the_first_process_may_restart_after_any_number_of_files() {
    let mut g = Governor::new(Limits::default());
    assert!(matches!(
        g.before_batch(&over(), Duration::ZERO, Work::Backlog),
        Decision::Restart { .. }
    ));
}

#[test]
fn restart_carries_a_batch_size_to_finish_the_file_with() {
    let mut g = Governor::new(Limits::default());
    let Decision::Restart {
        finish_with_tokens, ..
    } = g.before_batch(&over(), Duration::ZERO, Work::Backlog)
    else {
        panic!()
    };
    assert!((256..=2048).contains(&finish_with_tokens));
}

// ---- graphics share ----

#[test]
fn rest_after_a_batch_is_its_time_times_one_minus_share_over_share() {
    for (share, rest) in [
        (GraphicsShare::Quiet, 300),
        (GraphicsShare::Balanced, 100),
        (GraphicsShare::Full, 0),
    ] {
        let mut g = Governor::new(limits(share));
        g.after_batch(cost(100), &clear(), Duration::ZERO);
        let d = g.before_batch(&clear(), Duration::ZERO, Work::Backlog);
        if rest == 0 {
            assert!(is_go(d), "{share:?}");
        } else {
            assert_eq!(
                d,
                Decision::Rest {
                    duration: ms(rest),
                    why: Why::GraphicsShare
                },
                "{share:?}"
            );
        }
    }
}

#[test]
fn time_that_has_passed_pays_the_rest() {
    let mut g = Governor::new(limits(GraphicsShare::Quiet));
    g.after_batch(cost(100), &clear(), Duration::ZERO);
    assert_eq!(
        g.before_batch(&clear(), ms(120), Work::Backlog),
        Decision::Rest {
            duration: ms(180),
            why: Why::GraphicsShare
        }
    );
    assert!(is_go(g.before_batch(&clear(), ms(300), Work::Backlog)));
}

#[test]
fn a_single_rest_is_capped_and_the_rest_is_carried_over() {
    let mut g = Governor::new(limits(GraphicsShare::Quiet));
    g.after_batch(
        BatchCost {
            wall: secs(5),
            process_time: secs(5),
            tokens: 512,
        },
        &clear(),
        Duration::ZERO,
    );
    // owes 15 s
    assert_eq!(
        g.before_batch(&clear(), Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: secs(10),
            why: Why::GraphicsShare
        }
    );
    assert_eq!(
        g.before_batch(&clear(), secs(10), Work::Backlog),
        Decision::Rest {
            duration: secs(5),
            why: Why::GraphicsShare
        }
    );
    assert!(is_go(g.before_batch(&clear(), secs(15), Work::Backlog)));
}

#[test]
fn debt_is_forgiven_by_waiting_for_another_reason() {
    let mut g = Governor::new(limits(GraphicsShare::Quiet));
    g.after_batch(
        BatchCost {
            wall: secs(5),
            process_time: secs(5),
            tokens: 512,
        },
        &clear(),
        Duration::ZERO,
    );
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&low, secs(1), Work::Backlog),
        Decision::Wait { .. }
    ));
    // an hour later nothing is owed
    assert!(is_go(g.before_batch(&clear(), secs(3600), Work::Backlog)));
}

#[test]
fn a_short_wait_does_not_wipe_real_debt() {
    let mut g = Governor::new(limits(GraphicsShare::Quiet));
    g.after_batch(
        BatchCost {
            wall: secs(5),
            process_time: secs(5),
            tokens: 512,
        },
        &clear(),
        Duration::ZERO,
    );
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        g.before_batch(&low, ms(10), Work::Backlog),
        Decision::Wait { .. }
    ));
    assert!(matches!(
        g.before_batch(&clear(), ms(20), Work::Backlog),
        Decision::Rest {
            why: Why::GraphicsShare,
            ..
        }
    ));
}

/// Tiny deterministic random numbers, so a failure can be repeated.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as f64) / ((1u64 << 31) as f64)
    }
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next()
    }
}

/// An hour of batches of random length, resting as told. Returns the share of the hour the chip was busy.
fn busy_share(share: GraphicsShare, thermal: Thermal) -> f64 {
    let mut g = Governor::new(limits(share));
    let r = Readings {
        thermal: Some(thermal),
        ..clear()
    };
    let mut rng = Lcg(7);
    let (mut now, mut busy) = (Duration::ZERO, 0.0);
    while now < secs(3600) {
        match g.before_batch(&r, now, Work::Backlog) {
            Decision::Go { .. } => {
                let t = Duration::from_secs_f64(rng.between(0.02, 0.9));
                busy += t.as_secs_f64();
                now += t;
                g.after_batch(
                    BatchCost {
                        wall: t,
                        process_time: t,
                        tokens: 512,
                    },
                    &r,
                    now,
                );
            }
            Decision::Rest { duration, .. } => now += duration,
            other => panic!("{other:?}"),
        }
    }
    busy / now.as_secs_f64()
}

#[test]
fn over_an_hour_the_busy_share_is_within_2_points_of_the_setting() {
    for (share, want) in [
        (GraphicsShare::Quiet, 0.25),
        (GraphicsShare::Balanced, 0.5),
        (GraphicsShare::Full, 1.0),
    ] {
        let got = busy_share(share, Thermal::Nominal);
        assert!(
            (got - want).abs() < 0.02,
            "{share:?}: {got:.4} against {want}"
        );
    }
}

#[test]
fn over_an_hour_fair_heat_halves_the_busy_share() {
    for (share, want) in [
        (GraphicsShare::Quiet, 0.125),
        (GraphicsShare::Balanced, 0.25),
        (GraphicsShare::Full, 0.5),
    ] {
        let got = busy_share(share, Thermal::Fair);
        assert!(
            (got - want).abs() < 0.02,
            "{share:?}: {got:.4} against {want}"
        );
    }
}

#[test]
fn a_person_at_the_keyboard_gets_the_quiet_share_when_the_rule_is_on() {
    let l = Limits {
        quiet_when_person_active: true,
        ..limits(GraphicsShare::Balanced)
    };
    let active = Readings {
        idle: Some(ms(500)),
        ..clear()
    };
    let mut g = Governor::new(l);
    g.after_batch(cost(100), &active, Duration::ZERO);
    assert_eq!(
        g.before_batch(&active, Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: ms(300),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn a_person_who_has_been_away_for_2_seconds_does_not_count() {
    let l = Limits {
        quiet_when_person_active: true,
        ..limits(GraphicsShare::Balanced)
    };
    let away = Readings {
        idle: Some(secs(2)),
        ..clear()
    };
    let mut g = Governor::new(l);
    g.after_batch(cost(100), &away, Duration::ZERO);
    assert_eq!(
        g.before_batch(&away, Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: ms(100),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn the_person_rule_is_off_by_default() {
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    let active = Readings {
        idle: Some(ms(10)),
        ..clear()
    };
    g.after_batch(cost(100), &active, Duration::ZERO);
    assert_eq!(
        g.before_batch(&active, Duration::ZERO, Work::Backlog),
        Decision::Rest {
            duration: ms(100),
            why: Why::GraphicsShare
        }
    );
}

// ---- batch size follows the speed of the chip ----

/// Runs `n` batches on a chip doing `rate` tokens a second (each batch +-`noise` of it), returns the size asked for
/// before each.
fn run(
    g: &mut Governor,
    now: &mut Duration,
    rate: f64,
    noise: f64,
    rng: &mut Lcg,
    n: usize,
) -> Vec<u32> {
    let r = clear();
    let mut sizes = Vec::new();
    while sizes.len() < n {
        match g.before_batch(&r, *now, Work::Backlog) {
            Decision::Go {
                max_tokens_in_batch,
                ..
            } => {
                sizes.push(max_tokens_in_batch);
                let t = Duration::from_secs_f64(
                    f64::from(max_tokens_in_batch) / (rate * rng.between(1.0 - noise, 1.0 + noise)),
                );
                *now += t;
                g.after_batch(
                    BatchCost {
                        wall: t,
                        process_time: t,
                        tokens: max_tokens_in_batch,
                    },
                    &r,
                    *now,
                );
            }
            Decision::Rest { duration, .. } => *now += duration,
            other => panic!("{other:?}"),
        }
    }
    sizes
}

fn changes(sizes: &[u32]) -> usize {
    sizes.windows(2).filter(|w| w[0] != w[1]).count()
}

#[test]
fn batch_size_settles_on_the_target_time_and_stays_put_with_noisy_timing() {
    let (mut g, mut now, mut rng) = (
        Governor::new(limits(GraphicsShare::Balanced)),
        Duration::ZERO,
        Lcg(1),
    );
    let sizes = run(&mut g, &mut now, 8000.0, 0.10, &mut rng, 200);
    let settled = &sizes[30..];
    assert_eq!(changes(settled), 0, "{settled:?}");
    let time = f64::from(settled[0]) / 8000.0;
    assert!(
        (0.100..=0.150).contains(&time),
        "a batch of {} takes {time:.3} s",
        settled[0]
    );
}

#[test]
fn batch_size_follows_a_chip_that_slows_down_without_swinging() {
    let (mut g, mut now, mut rng) = (
        Governor::new(limits(GraphicsShare::Balanced)),
        Duration::ZERO,
        Lcg(2),
    );
    run(&mut g, &mut now, 16000.0, 0.10, &mut rng, 60);
    let down = run(&mut g, &mut now, 3000.0, 0.10, &mut rng, 60);
    assert!(
        down.windows(2).all(|w| w[1] <= w[0]),
        "went up while slowing: {down:?}"
    );
    assert_eq!(changes(&down[20..]), 0, "{down:?}");
    let time = f64::from(down[59]) / 3000.0;
    assert!((0.100..=0.150).contains(&time), "{time}");
}

#[test]
fn batch_size_follows_a_chip_that_speeds_up_without_swinging() {
    let (mut g, mut now, mut rng) = (
        Governor::new(limits(GraphicsShare::Balanced)),
        Duration::ZERO,
        Lcg(3),
    );
    run(&mut g, &mut now, 3000.0, 0.10, &mut rng, 60);
    let up = run(&mut g, &mut now, 12000.0, 0.10, &mut rng, 60);
    assert!(
        up.windows(2).all(|w| w[1] >= w[0]),
        "went down while speeding up: {up:?}"
    );
    assert_eq!(changes(&up[20..]), 0, "{up:?}");
}

#[test]
fn batch_size_stays_between_256_and_2048() {
    let (mut g, mut now, mut rng) = (
        Governor::new(limits(GraphicsShare::Balanced)),
        Duration::ZERO,
        Lcg(4),
    );
    let slow = run(&mut g, &mut now, 100.0, 0.1, &mut rng, 40);
    assert_eq!(*slow.last().unwrap(), 256);
    let fast = run(&mut g, &mut now, 1_000_000.0, 0.1, &mut rng, 40);
    assert_eq!(*fast.last().unwrap(), 2048);
}

#[test]
fn a_chip_that_alternates_quickly_between_speeds_does_not_make_the_size_alternate() {
    let (mut g, mut now, mut rng) = (
        Governor::new(limits(GraphicsShare::Balanced)),
        Duration::ZERO,
        Lcg(5),
    );
    run(&mut g, &mut now, 8000.0, 0.1, &mut rng, 40);
    let mut sizes = Vec::new();
    for i in 0..60 {
        sizes.extend(run(
            &mut g,
            &mut now,
            if i % 2 == 0 { 6000.0 } else { 10000.0 },
            0.05,
            &mut rng,
            1,
        ));
    }
    assert!(changes(&sizes) <= 2, "{sizes:?}");
}

#[test]
fn threads_are_the_limit() {
    let mut g = Governor::new(Limits {
        threads: 3,
        ..Limits::default()
    });
    assert!(matches!(
        g.before_batch(&clear(), Duration::ZERO, Work::Backlog),
        Decision::Go { threads: 3, .. }
    ));
}

#[test]
fn every_reason_has_words() {
    for why in [
        Why::GraphicsShare,
        Why::MemoryPressure,
        Why::MemoryPressureCritical,
        Why::LowPowerMode,
        Why::OnBattery,
        Why::BatteryLow {
            percent: 10,
            min: 20,
        },
        Why::Hot,
        Why::OutsideHours,
        Why::OverMemoryLimit,
        Why::RestartLoop,
        Why::Unreadable(Reading::Power),
    ] {
        assert!(!why.to_string().is_empty());
    }
}

// ---- fresh work and backlog ----

fn fresh(g: &mut Governor, r: &Readings, now: Duration) -> Decision {
    g.before_batch(r, now, Work::Fresh)
}

/// Each gate that Fresh work passes: (name, limits, readings that close it, the reason Backlog is told).
fn soft_gates() -> Vec<(&'static str, Limits, Readings, Why)> {
    vec![
        (
            "hours",
            Limits {
                index_hours_on: true,
                ..Limits::default()
            },
            Readings {
                local_minute: Some(12 * 60),
                ..clear()
            },
            Why::OutsideHours,
        ),
        (
            "low power",
            Limits::default(),
            Readings {
                low_power: Some(true),
                ..clear()
            },
            Why::LowPowerMode,
        ),
        (
            "battery not allowed",
            Limits {
                index_on_battery: false,
                ..Limits::default()
            },
            Readings {
                power: Some(PowerSource::Battery { percent: Some(90) }),
                ..clear()
            },
            Why::OnBattery,
        ),
        (
            "battery low",
            Limits {
                min_battery_percent: 30,
                ..Limits::default()
            },
            Readings {
                power: Some(PowerSource::Battery { percent: Some(10) }),
                ..clear()
            },
            Why::BatteryLow {
                percent: 10,
                min: 30,
            },
        ),
    ]
}

#[test]
fn backlog_waits_at_every_soft_gate_and_fresh_work_passes_it() {
    for (name, l, r, why) in soft_gates() {
        let mut backlog = Governor::new(l);
        assert!(
            matches!(backlog.before_batch(&r, Duration::ZERO, Work::Backlog), Decision::Wait { why: w, .. } if w == why),
            "{name}"
        );
        let mut g = Governor::new(l);
        assert!(is_go(fresh(&mut g, &r, Duration::ZERO)), "{name}");
    }
}

#[test]
fn fresh_work_through_a_closed_gate_runs_at_the_quiet_share() {
    for (name, l, r, _) in soft_gates() {
        let mut g = Governor::new(Limits {
            share: GraphicsShare::Full,
            ..l
        });
        assert!(is_go(fresh(&mut g, &r, Duration::ZERO)), "{name}");
        g.after_batch(cost(100), &r, Duration::ZERO);
        assert_eq!(
            fresh(&mut g, &r, Duration::ZERO),
            Decision::Rest {
                duration: ms(300),
                why: Why::GraphicsShare
            },
            "{name}"
        );
    }
}

#[test]
fn fresh_work_through_a_closed_gate_never_runs_faster_than_a_quieter_chosen_share() {
    let mut g = Governor::new(limits(GraphicsShare::Quiet));
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(is_go(fresh(&mut g, &low, Duration::ZERO)));
    g.after_batch(cost(100), &low, Duration::ZERO);
    assert_eq!(
        fresh(&mut g, &low, Duration::ZERO),
        Decision::Rest {
            duration: ms(300),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn fresh_work_with_all_gates_open_keeps_the_chosen_share() {
    let mut g = Governor::new(limits(GraphicsShare::Full));
    assert!(is_go(fresh(&mut g, &clear(), Duration::ZERO)));
    g.after_batch(cost(100), &clear(), Duration::ZERO);
    assert!(is_go(fresh(&mut g, &clear(), Duration::ZERO)));
}

#[test]
fn fresh_work_never_passes_heat_critical_pressure_or_the_memory_limit() {
    let cases = [
        Readings {
            thermal: Some(Thermal::Serious),
            ..clear()
        },
        Readings {
            thermal: Some(Thermal::Critical),
            ..clear()
        },
        Readings {
            pressure: Some(Pressure::Critical),
            ..clear()
        },
    ];
    for r in cases {
        let mut g = Governor::new(Limits::default());
        assert!(
            matches!(fresh(&mut g, &r, Duration::ZERO), Decision::Wait { .. }),
            "{r:?}"
        );
    }
    let mut g = Governor::new(Limits::default());
    assert!(matches!(
        fresh(&mut g, &over(), Duration::ZERO),
        Decision::Restart { .. }
    ));
}

#[test]
fn heat_wins_over_a_closed_soft_gate_for_fresh_work() {
    let mut g = Governor::new(Limits::default());
    let r = Readings {
        thermal: Some(Thermal::Serious),
        low_power: Some(true),
        ..clear()
    };
    assert!(matches!(
        fresh(&mut g, &r, Duration::ZERO),
        Decision::Wait { why: Why::Hot, .. }
    ));
}

#[test]
fn fresh_work_past_its_budget_while_a_gate_is_closed_waits_like_backlog() {
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    let mut g = Governor::new(Limits {
        share: GraphicsShare::Full,
        ..Limits::default()
    });
    let mut now = Duration::ZERO;
    let mut used = Duration::ZERO;
    while used < FRESH_BUDGET {
        match fresh(&mut g, &low, now) {
            Decision::Go { .. } => {
                g.after_batch(
                    BatchCost {
                        wall: secs(10),
                        process_time: secs(10),
                        tokens: 512,
                    },
                    &low,
                    now + secs(10),
                );
                used += secs(10);
                now += secs(10);
            }
            Decision::Rest { duration, .. } => now += duration,
            other => panic!("budget not yet used up, got {other:?}"),
        }
    }
    assert!(matches!(
        fresh(&mut g, &low, now + secs(600)),
        Decision::Wait {
            why: Why::LowPowerMode,
            ..
        }
    ));
}

#[test]
fn the_budget_does_not_apply_while_no_gate_is_closed() {
    let mut g = Governor::new(limits(GraphicsShare::Full));
    for i in 0..50u64 {
        assert!(is_go(fresh(&mut g, &clear(), secs(i * 20))));
        g.after_batch(
            BatchCost {
                wall: secs(10),
                process_time: secs(10),
                tokens: 512,
            },
            &clear(),
            secs(i * 20 + 10),
        );
    }
}

#[test]
fn the_budget_comes_back_as_the_hour_rolls_on() {
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    let mut g = Governor::new(Limits {
        share: GraphicsShare::Full,
        ..Limits::default()
    });
    assert!(is_go(fresh(&mut g, &low, Duration::ZERO)));
    g.after_batch(
        BatchCost {
            wall: FRESH_BUDGET,
            process_time: FRESH_BUDGET,
            tokens: 512,
        },
        &low,
        secs(1),
    );
    assert!(matches!(
        fresh(&mut g, &low, secs(60)),
        Decision::Wait { .. }
    ));
    assert!(is_go(fresh(&mut g, &low, secs(3700))));
}

#[test]
fn backlog_batches_do_not_use_the_fresh_budget() {
    let mut g = Governor::new(limits(GraphicsShare::Full));
    g.after_batch(
        BatchCost {
            wall: secs(500),
            process_time: secs(500),
            tokens: 512,
        },
        &clear(),
        secs(500),
    );
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    assert!(is_go(fresh(&mut g, &low, secs(501))));
}

#[test]
fn one_graphics_debt_serves_both_kinds_of_work() {
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    // fresh batch, then the backlog is asked: it rests
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    assert!(is_go(fresh(&mut g, &low, Duration::ZERO)));
    g.after_batch(cost(100), &low, Duration::ZERO);
    assert!(matches!(
        g.before_batch(&clear(), Duration::ZERO, Work::Backlog),
        Decision::Rest {
            why: Why::GraphicsShare,
            ..
        }
    ));
    // backlog batch, then fresh is asked: it rests too, and the debt is not reset
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    g.after_batch(cost(100), &clear(), Duration::ZERO);
    assert_eq!(
        fresh(&mut g, &low, ms(40)),
        Decision::Rest {
            duration: ms(60),
            why: Why::GraphicsShare
        }
    );
    assert_eq!(
        g.before_batch(&clear(), ms(70), Work::Backlog),
        Decision::Rest {
            duration: ms(30),
            why: Why::GraphicsShare
        }
    );
}

#[test]
fn switching_between_kinds_loses_no_debt() {
    let low = Readings {
        low_power: Some(true),
        ..clear()
    };
    let mut g = Governor::new(limits(GraphicsShare::Balanced));
    // alternate kinds, every batch 100 ms
    let (mut now, mut busy) = (Duration::ZERO, Duration::ZERO);
    for i in 0..40 {
        let (work, r) = if i % 2 == 0 {
            (Work::Fresh, &low)
        } else {
            (Work::Backlog, &clear())
        };
        loop {
            match g.before_batch(r, now, work) {
                Decision::Rest { duration, .. } => now += duration,
                Decision::Go { .. } => break,
                Decision::Wait { .. } => break,
                other => panic!("{other:?}"),
            }
        }
        busy += ms(100);
        now += ms(100);
        g.after_batch(cost(100), r, now);
    }
    // Per pair: fresh (through a closed gate: Quiet) owes 300 ms, backlog (Balanced) owes 100 ms, busy 200 ms:
    // 200 / (200 + 400) = one third. Any debt lost at a switch would show as more.
    let share = busy.as_secs_f64() / now.as_secs_f64();
    assert!((share - 1.0 / 3.0).abs() < 0.01, "{share}");
}

// ---- texts longer than a batch ----

#[test]
fn a_single_long_text_makes_a_batch_bigger_than_asked_and_steering_copes() {
    let mut g = Governor::new(limits(GraphicsShare::Full));
    let Decision::Go {
        max_tokens_in_batch: asked,
        ..
    } = g.before_batch(&clear(), Duration::ZERO, Work::Backlog)
    else {
        panic!()
    };
    assert_eq!(asked, 512);
    // one text of 4000 tokens, run alone, at 16000 tokens a second
    let long = BatchCost {
        wall: ms(250),
        process_time: ms(250),
        tokens: 4000,
    };
    g.after_batch(long, &clear(), secs(1));
    let Decision::Go {
        max_tokens_in_batch: next,
        ..
    } = g.before_batch(&clear(), secs(1), Work::Backlog)
    else {
        panic!()
    };
    assert!((MIN_BATCH_TOKENS..=MAX_BATCH_TOKENS).contains(&next));
    assert!(
        next > asked,
        "a fast long batch should raise the size: {next}"
    );
}

#[test]
fn long_texts_on_a_slow_chip_lower_the_size_without_going_under_the_floor() {
    let mut g = Governor::new(limits(GraphicsShare::Full));
    let mut now = Duration::ZERO;
    for _ in 0..30 {
        now += secs(2);
        g.after_batch(
            BatchCost {
                wall: secs(2),
                process_time: secs(2),
                tokens: 2048,
            },
            &clear(),
            now,
        );
        now += secs(2);
    }
    let Decision::Go {
        max_tokens_in_batch,
        ..
    } = g.before_batch(&clear(), now + secs(100), Work::Backlog)
    else {
        panic!()
    };
    assert_eq!(max_tokens_in_batch, 256);
}
