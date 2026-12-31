// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rule without a database: the load of a member, the step to the next size, the counts and the amounts.

use proptest::prelude::*;

use super::*;

const GIB: u64 = 1 << 30;
const SECOND_US: i64 = 1_000_000;

/// The first ten minutes after the epoch.
fn window() -> Window {
    Window {
        first: Date::constant(1970, 1, 1),
        last: Date::constant(1970, 1, 1),
        from_us: 0,
        to_us: 10 * MINUTE_US,
    }
}

/// A run from `from` to `to`, in seconds.
fn run(from: i64, to: i64, peak_bytes: u64, cpu_seconds: u64) -> Run {
    Run {
        started_us: from * SECOND_US,
        ended_us: to * SECOND_US,
        peak_bytes,
        cpu_ns: cpu_seconds * 1_000_000_000,
    }
}

fn size(name: &str, cores: u32, gib: u64, available: bool) -> SizeStep {
    SizeStep {
        name: name.to_owned(),
        cores,
        memory_bytes: gib * GIB,
        available,
    }
}

fn enough() -> Facts {
    Facts {
        rows: 100,
        queries: 100,
        measured: 100,
        days: 5,
        ..Facts::default()
    }
}

#[test]
fn peaks_are_added_only_while_the_queries_run_together() {
    let peak = |runs: &[Run]| Load::of(runs, &window()).peak_bytes;
    assert_eq!(peak(&[run(0, 20, 5, 0), run(10, 30, 7, 0)]), 12);
    // The same minute, but one after the other; the second starts at the moment the first ends.
    assert_eq!(peak(&[run(0, 20, 5, 0), run(20, 30, 7, 0)]), 7);
    // A run of no length still had its peak.
    assert_eq!(peak(&[run(0, 20, 5, 0), run(10, 10, 7, 0)]), 12);
    // One that ended before the window or starts after it is not in it.
    assert_eq!(peak(&[run(-20, 0, 5, 0), run(600, 700, 7, 0)]), 0);
}

#[test]
fn cpu_is_spread_evenly_over_the_run() {
    let cpu = |runs: &[Run]| Load::of(runs, &window()).minute_cpu_ns / 1_000_000_000;
    // 240 s over four minutes: 60 s in each full one, and 30 s in the halves at both ends.
    assert_eq!(cpu(&[run(30, 270, 0, 240)]), 60);
    // A second one of 20 s inside a full minute adds to it, one in the first half does so there only.
    assert_eq!(cpu(&[run(30, 270, 0, 240), run(70, 80, 0, 20)]), 80);
    assert_eq!(cpu(&[run(30, 270, 0, 240), run(40, 50, 0, 20)]), 60);
    // Only the part in the window counts: 2 of 4 minutes, 60 s each.
    assert_eq!(cpu(&[run(-120, 120, 0, 240)]), 60);
}

#[test]
fn a_load_fits_up_to_seventy_percent() {
    let small = size("S", 1, 100, true);
    let load = |gib: u64, cpu_seconds: u128| Load {
        peak_bytes: u128::from(gib * GIB),
        minute_cpu_ns: cpu_seconds * 1_000_000_000,
    };
    assert!(load(70, 42).fits(&small));
    assert!(!load(71, 42).fits(&small));
    assert!(!load(70, 43).fits(&small));
}

#[test]
fn the_step_is_to_the_next_available_size() {
    let sizes = [
        size("S", 2, 8, true),
        size("M", 4, 16, false),
        size("L", 8, 32, true),
        size("odd", 4, 16, true),
    ];
    let next = |from: &str, way| step(&sizes, from, way).map(|s| s.name.as_str());
    assert_eq!(next("S", SizeDirection::Larger), Some("L"));
    assert_eq!(next("L", SizeDirection::Smaller), Some("S"));
    assert_eq!(next("S", SizeDirection::Smaller), None);
    // The next one in the list is not larger, and one that the list no longer has has no next one.
    assert_eq!(next("L", SizeDirection::Larger), None);
    assert_eq!(next("odd", SizeDirection::Smaller), None);
    assert_eq!(next("gone", SizeDirection::Larger), None);
}

#[test]
fn facts_that_would_mislead_are_not_usable() {
    assert!(enough().usable());
    let cases = [
        (
            "few queries",
            Facts {
                measured: 99,
                queries: 99,
                ..enough()
            },
        ),
        (
            "few days",
            Facts {
                days: 4,
                ..enough()
            },
        ),
        (
            "too many",
            Facts {
                rows: MOST_QUERIES + 1,
                ..enough()
            },
        ),
        (
            "its own word",
            Facts {
                self_reported: true,
                ..enough()
            },
        ),
        (
            "no member",
            Facts {
                unplaced: true,
                ..enough()
            },
        ),
        (
            "6 of 106 without figures",
            Facts {
                queries: 106,
                ..enough()
            },
        ),
    ];
    for (why, facts) in cases {
        assert!(!facts.usable(), "{why}");
    }
    assert!(
        Facts {
            queries: 105,
            ..enough()
        }
        .usable()
    );
}

#[test]
fn an_amount_is_for_30_days_like_the_window() {
    // 14 hours in 14 days are 30 in 30 days.
    assert_eq!(over_30_days(50, 30, 14 * HOUR), Some(600));
    assert_eq!(over_30_days(30, 30, 14 * HOUR), None);
    assert_eq!(over_30_days(20, 30, 14 * HOUR), None);
    assert_eq!(over_30_days(u64::MAX, 0, u64::MAX), Some(u64::MAX));
}

#[test]
fn the_window_is_the_last_14_full_days() -> Result<(), Box<dyn std::error::Error>> {
    let window = Window::before("2026-12-30T23:59:59Z".parse()?)?;
    assert_eq!(
        (window.first.to_string(), window.last.to_string()),
        ("2026-12-16".to_owned(), "2026-12-29".to_owned())
    );
    assert_eq!(window.to_us - window.from_us, 14 * 24 * 60 * MINUTE_US);
    Ok(())
}

proptest! {
    /// The load is that of a plain look at every moment a run starts and at every minute.
    #[test]
    fn the_load_is_that_of_a_plain_count(
        runs in prop::collection::vec((-90_i64..690, 0_i64..400, 0_u64..100, 0_u64..500), 0..12)
    ) {
        let runs: Vec<Run> = runs.into_iter().map(|(from, len, peak, cpu)| run(from, from + len, peak, cpu)).collect();
        let window = window();
        let load = Load::of(&runs, &window);
        let spans: Vec<(i64, i64, &Run)> = runs
            .iter()
            .map(|r| (r.started_us, r.ended_us.max(r.started_us + 1), r))
            .collect();
        let peak = spans
            .iter()
            .map(|(start, ..)| (*start).max(0))
            .filter(|at| *at < window.to_us)
            .map(|at| spans.iter().filter(|(a, b, _)| *a <= at && at < *b).map(|(.., r)| u128::from(r.peak_bytes)).sum())
            .max()
            .unwrap_or(0_u128);
        prop_assert_eq!(load.peak_bytes, peak);
        let busiest = (0..10)
            .map(|m| (m * MINUTE_US, (m + 1) * MINUTE_US))
            .map(|(lo, hi)| {
                spans
                    .iter()
                    .map(|(a, b, r)| {
                        let inside = u128::from(((*b).min(hi) - (*a).max(lo)).max(0).unsigned_abs());
                        (u128::from(r.cpu_ns) * inside).div_ceil(u128::from((b - a).unsigned_abs()))
                    })
                    .sum()
            })
            .max()
            .unwrap_or(0_u128);
        prop_assert_eq!(load.minute_cpu_ns, busiest);
    }
}
