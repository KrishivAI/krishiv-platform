// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The split of a member's hour: the cases of the rule one by one, then its invariants over generated inputs,
//! compared with a slow reference that looks at one microsecond at a time.

use krishiv_platform_records::split::{
    ByFlag, MemberHour, Party, Query, Running, Share, Span, late, rate, split,
};
use proptest::prelude::*;

const SECOND: i64 = 1_000_000;
const HOUR: Span = Span {
    from: 0,
    to: 3_600 * SECOND,
};

fn span(from: i64, to: i64) -> Span {
    Span { from, to }
}

fn seconds(from: i64, to: i64) -> Span {
    span(from * SECOND, to * SECOND)
}

const ALL_HOUR: &[Running] = &[Running {
    span: HOUR,
    billable: true,
}];

/// An hour the member ran through, that was read to its end and where nothing ran.
fn quiet<'a>() -> MemberHour<'a> {
    MemberHour {
        hour: HOUR,
        running: ALL_HOUR,
        up_from: HOUR.from,
        read_through: Some(HOUR.to),
        gaps: &[],
        queries: &[],
    }
}

/// A query of one core, in seconds.
fn query(id: &str, started: i64, ended: Option<i64>) -> Query<'_> {
    Query {
        session: "s",
        query: id,
        started: started * SECOND,
        ended: ended.map(|e| e * SECOND),
        rate: Some(1_000_000),
    }
}

/// What a party has, billable or not.
fn of(shares: &[Share], party: Party) -> i64 {
    shares
        .iter()
        .filter(|s| s.party == party)
        .map(|s| s.micros)
        .sum()
}

#[test]
fn a_rate_is_in_millionths_of_a_core() {
    assert_eq!(rate(Some(6_000), Some(1_000)), Some(6_000_000));
    assert_eq!(rate(Some(0), Some(1_000)), Some(0));
    assert_eq!(rate(Some(1), Some(0)), None);
    assert_eq!(rate(None, Some(1)), None);
    assert_eq!(rate(Some(1), None), None);
    assert_eq!(rate(Some(-1), Some(1)), None);
    // Passes 64 bits before the division, and after it.
    assert_eq!(rate(Some(i64::MAX), Some(i64::MAX)), Some(1_000_000));
    assert_eq!(rate(Some(i64::MAX), Some(1)), Some(u64::MAX));
}

#[test]
fn an_hour_where_nothing_ran_is_idle_and_only_where_it_was_read() {
    assert_eq!(of(&split(&quiet()), Party::Idle), HOUR.to);
    let unread = MemberHour {
        read_through: None,
        ..quiet()
    };
    assert_eq!(of(&split(&unread), Party::NotAttributed), HOUR.to);
    let half = MemberHour {
        read_through: Some(1_800 * SECOND),
        up_from: 60 * SECOND,
        ..quiet()
    };
    let shares = split(&half);
    assert_eq!(of(&shares, Party::Idle), 1_740 * SECOND);
    assert_eq!(of(&shares, Party::NotAttributed), 1_860 * SECOND);
}

/// What is left of an hour's `not_attributed`, all of it billable, in seconds.
fn left(seconds: i64) -> ByFlag {
    ByFlag {
        billable: seconds * SECOND,
        not_billable: 0,
    }
}

#[test]
fn a_late_record_is_worth_what_no_other_record_covers() {
    // Covered: 100 to 300 (two that overlap) and 400 to 500, so 50 to 600 has 250 s of its own.
    let queries = [
        query("c", 400, Some(500)),
        query("a", 100, Some(250)),
        query("b", 200, Some(300)),
        query("inside", 210, Some(220)),
    ];
    let hour = MemberHour {
        queries: &queries,
        ..quiet()
    };
    assert_eq!(late(&hour, seconds(50, 600), left(3_600)), left(250));
    assert_eq!(late(&hour, seconds(120, 290), left(3_600)), left(0));
    // Cut to the hour, and nothing for a window that is empty or in another hour.
    assert_eq!(late(&hour, seconds(3_500, 9_000), left(3_600)), left(100));
    assert_eq!(late(&hour, seconds(700, 600), left(3_600)), left(0));
    assert_eq!(late(&hour, seconds(3_600, 3_700), left(3_600)), left(0));
}

#[test]
fn a_late_record_never_takes_more_than_is_left() {
    assert_eq!(late(&quiet(), seconds(0, 600), left(40)), left(40));
    assert_eq!(late(&quiet(), seconds(0, 600), left(0)), left(0));
    assert_eq!(late(&quiet(), seconds(0, 600), left(-5)), left(0));
}

#[test]
fn a_late_record_is_paid_under_the_flag_its_time_ran_under() {
    let running = [
        Running {
            span: seconds(0, 100),
            billable: false,
        },
        Running {
            span: seconds(200, 3_600),
            billable: true,
        },
    ];
    let hour = MemberHour {
        running: &running,
        ..quiet()
    };
    let all = ByFlag {
        billable: 1_000 * SECOND,
        not_billable: 1_000 * SECOND,
    };
    // The member did not run from 100 to 200.
    let paid = ByFlag {
        billable: 50 * SECOND,
        not_billable: 70 * SECOND,
    };
    assert_eq!(late(&hour, seconds(30, 250), all), paid);
    // What is left under one flag does not pay for the other.
    assert_eq!(late(&hour, seconds(30, 250), left(1_000)), left(50));
}

#[test]
fn the_end_record_of_a_running_query_takes_only_what_it_was_not_charged() {
    // Read through 1,000 s; the query ran on to 1,500.
    let queries = [query("stream", 0, None)];
    let hour = MemberHour {
        read_through: Some(1_000 * SECOND),
        queries: &queries,
        ..quiet()
    };
    let not_attributed = of(&split(&hour), Party::NotAttributed);
    assert_eq!(not_attributed, 2_600 * SECOND);
    assert_eq!(late(&hour, seconds(0, 1_500), left(2_600)), left(500));
}

#[test]
fn two_queries_side_by_side_are_charged_by_their_cpu() {
    let mut big = query("big", 0, Some(700));
    big.rate = Some(6_000_000);
    let queries = [big, query("small", 0, Some(700))];
    let shares = split(&MemberHour {
        queries: &queries,
        ..quiet()
    });
    assert_eq!(of(&shares, Party::Query(0)), 600 * SECOND);
    assert_eq!(of(&shares, Party::Query(1)), 100 * SECOND);
    assert!(shares.iter().all(|s| s.wall_micros == 0));
}

#[test]
fn one_query_without_a_rate_puts_its_stretch_on_wall_time_and_no_other() {
    let mut big = query("big", 0, Some(200));
    big.rate = Some(3_000_000);
    let mut unknown = query("unknown", 100, Some(200));
    unknown.rate = None;
    let queries = [big, unknown];
    let shares = split(&MemberHour {
        queries: &queries,
        ..quiet()
    });
    assert_eq!(
        shares[0],
        Share {
            party: Party::Query(0),
            billable: true,
            micros: 150 * SECOND,
            wall_micros: 50 * SECOND,
        }
    );
    assert_eq!(of(&shares, Party::Query(1)), 50 * SECOND);
}

#[test]
fn queries_that_all_used_no_cpu_share_by_wall_time() {
    let mut queries = [query("a", 0, Some(100)), query("b", 0, Some(100))];
    for q in &mut queries {
        q.rate = Some(0);
    }
    let shares = split(&MemberHour {
        queries: &queries,
        ..quiet()
    });
    assert_eq!(of(&shares, Party::Query(0)), 50 * SECOND);
    assert_eq!(of(&shares, Party::Query(1)), 50 * SECOND);
}

#[test]
fn what_division_leaves_goes_to_the_smaller_key() {
    let mut queries = [
        query("b", 0, None),
        query("c", 0, None),
        query("a", 0, None),
    ];
    for q in &mut queries {
        q.ended = Some(11);
    }
    let shares = split(&MemberHour {
        queries: &queries,
        ..quiet()
    });
    // 11 microseconds among three: 3 each, and the 2 left go to `a` and `b`.
    assert_eq!(of(&shares, Party::Query(2)), 4);
    assert_eq!(of(&shares, Party::Query(0)), 4);
    assert_eq!(of(&shares, Party::Query(1)), 3);
}

#[test]
fn a_member_clock_90_s_off_never_adds_time() {
    let running = [Running {
        span: seconds(100, 200),
        billable: true,
    }];
    let queries = [query("early", 10, Some(110)), query("late", 190, Some(290))];
    let shares = split(&MemberHour {
        running: &running,
        queries: &queries,
        ..quiet()
    });
    assert_eq!(of(&shares, Party::Query(0)), 10 * SECOND);
    assert_eq!(of(&shares, Party::Query(1)), 10 * SECOND);
    assert_eq!(of(&shares, Party::Idle), 80 * SECOND);
}

#[test]
fn time_that_is_not_billable_is_split_and_kept_apart() {
    let running = [
        Running {
            span: seconds(0, 60),
            billable: false,
        },
        Running {
            span: seconds(60, 3_600),
            billable: true,
        },
    ];
    let queries = [query("q", 0, Some(100))];
    let shares = split(&MemberHour {
        running: &running,
        queries: &queries,
        ..quiet()
    });
    let part = |billable| {
        shares
            .iter()
            .find(|s| s.party == Party::Query(0) && s.billable == billable)
            .map(|s| s.micros)
    };
    assert_eq!(part(false), Some(60 * SECOND));
    assert_eq!(part(true), Some(40 * SECOND));
}

#[test]
fn a_running_query_is_charged_only_what_was_read() {
    let queries = [query("q", 600, None)];
    let outage = MemberHour {
        read_through: Some(1_000 * SECOND),
        queries: &queries,
        ..quiet()
    };
    let shares = split(&outage);
    assert_eq!(of(&shares, Party::Query(0)), 400 * SECOND);
    assert_eq!(of(&shares, Party::NotAttributed), 2_600 * SECOND);
    // Its end record comes: its real window, and nothing of the outage.
    let ended = [query("q", 600, Some(1_200))];
    let shares = split(&MemberHour {
        queries: &ended,
        ..outage
    });
    assert_eq!(of(&shares, Party::Query(0)), 600 * SECOND);
    assert_eq!(of(&shares, Party::NotAttributed), 2_400 * SECOND);
    // Without a reader nothing of a running query is known.
    let shares = split(&MemberHour {
        read_through: None,
        ..outage
    });
    assert_eq!(of(&shares, Party::NotAttributed), HOUR.to);
}

#[test]
fn a_lost_stretch_is_never_idle_and_cuts_a_query_without_an_end() {
    let gaps = [seconds(1_000, 1_500)];
    let queries = [
        query("before", 900, None),
        query("inside", 1_200, None),
        query("ended", 1_300, Some(1_400)),
        query("after", 1_600, Some(1_700)),
    ];
    let shares = split(&MemberHour {
        gaps: &gaps,
        queries: &queries,
        ..quiet()
    });
    assert_eq!(of(&shares, Party::Query(0)), 100 * SECOND);
    assert_eq!(of(&shares, Party::Query(1)), 0);
    assert_eq!(of(&shares, Party::Query(2)), 100 * SECOND);
    assert_eq!(of(&shares, Party::Query(3)), 100 * SECOND);
    assert_eq!(of(&shares, Party::NotAttributed), 400 * SECOND);
    assert_eq!(of(&shares, Party::Idle), 2_900 * SECOND);
}

#[test]
fn a_window_that_ends_before_it_starts_costs_nothing() {
    let queries = [query("q", 200, Some(100))];
    let shares = split(&MemberHour {
        queries: &queries,
        ..quiet()
    });
    assert_eq!(of(&shares, Party::Query(0)), 0);
    assert_eq!(of(&shares, Party::Idle), HOUR.to);
}

/// A member's hour of 100 microseconds, with times outside it too.
#[derive(Debug, Clone)]
struct Case {
    running: Vec<Running>,
    up_from: i64,
    read_through: Option<i64>,
    gaps: Vec<Span>,
    queries: Vec<(String, i64, Option<i64>, Option<u64>)>,
}

const SMALL: Span = Span { from: 0, to: 100 };

fn case() -> impl Strategy<Value = Case> {
    let time = -20_i64..120;
    let rates = prop_oneof![
        Just(None),
        Just(Some(0)),
        (1_u64..8_000_000).prop_map(Some),
        Just(Some(u64::MAX)),
    ];
    let queries =
        prop::collection::vec((time.clone(), prop::option::of(time.clone()), rates), 0..8);
    (
        // Cuts of the time, each piece running or not: one member's intervals never overlap.
        prop::collection::vec((1_i64..50, prop::option::of(any::<bool>())), 0..6),
        time.clone(),
        prop::option::of(time.clone()),
        prop::collection::vec((time.clone(), time), 0..3),
        queries,
    )
        .prop_map(|(pieces, up_from, read_through, gaps, queries)| {
            let mut at = -20;
            let mut running = Vec::new();
            for (length, billable) in pieces {
                if let Some(billable) = billable {
                    running.push(Running {
                        span: span(at, at + length),
                        billable,
                    });
                }
                at += length;
            }
            Case {
                running,
                up_from,
                read_through,
                gaps: gaps.into_iter().map(|(from, to)| span(from, to)).collect(),
                queries: queries
                    .into_iter()
                    .enumerate()
                    .map(|(n, (from, to, rate))| (format!("q{n}"), from, to, rate))
                    .collect(),
            }
        })
}

fn queries(case: &Case) -> Vec<Query<'_>> {
    case.queries
        .iter()
        .map(|(id, started, ended, rate)| Query {
            session: "s",
            query: id,
            started: *started,
            ended: *ended,
            rate: *rate,
        })
        .collect()
}

/// Whether the rule knows the query to run at `t`, read off the rule's text.
fn runs_at(case: &Case, q: &Query<'_>, t: i64) -> bool {
    if t < q.started {
        return false;
    }
    match q.ended {
        Some(ended) => t < ended,
        None => {
            case.read_through.is_some_and(|read| t < read)
                && case
                    .gaps
                    .iter()
                    .all(|g| g.to <= g.from || q.started >= g.to || t < g.from)
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2_000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_microsecond_goes_to_one_party(case in case()) {
        let queries = queries(&case);
        let shares = split(&MemberHour {
            hour: SMALL,
            running: &case.running,
            up_from: case.up_from,
            read_through: case.read_through,
            gaps: &case.gaps,
            queries: &queries,
        });
        for billable in [true, false] {
            let (mut idle, mut unknown, mut covered) = (0, 0, 0);
            let mut alone = vec![0_i64; queries.len()];
            let mut running = vec![0_i64; queries.len()];
            for r in case.running.iter().filter(|r| r.billable == billable) {
                for t in r.span.from.max(SMALL.from)..r.span.to.min(SMALL.to) {
                    let now: Vec<usize> = (0..queries.len())
                        .filter(|n| runs_at(&case, &queries[*n], t))
                        .collect();
                    for n in &now {
                        running[*n] += 1;
                    }
                    if let [only] = now[..] {
                        alone[only] += 1;
                    }
                    let lost = case.gaps.iter().any(|g| g.from <= t && t < g.to);
                    let read = case.read_through.is_some_and(|read| t < read);
                    if !now.is_empty() {
                        covered += 1;
                    } else if read && !lost && t >= case.up_from {
                        idle += 1;
                    } else {
                        unknown += 1;
                    }
                }
            }
            let part = |party| {
                shares
                    .iter()
                    .filter(|s| s.party == party && s.billable == billable)
                    .map(|s| s.micros)
                    .sum::<i64>()
            };
            prop_assert_eq!(part(Party::Idle), idle);
            prop_assert_eq!(part(Party::NotAttributed), unknown);
            let parts: Vec<i64> = (0..queries.len()).map(|n| part(Party::Query(n))).collect();
            prop_assert_eq!(parts.iter().sum::<i64>(), covered);
            for (n, part) in parts.iter().enumerate() {
                prop_assert!(alone[n] <= *part && *part <= running[n], "query {}", n);
            }
        }
        for s in &shares {
            prop_assert!(s.micros > 0 && (0..=s.micros).contains(&s.wall_micros));
        }
    }

    #[test]
    fn the_order_of_the_input_changes_nothing(case in case()) {
        let ask = |queries: &[Query<'_>], running: &[Running]| {
            split(&MemberHour {
                hour: SMALL,
                running,
                up_from: case.up_from,
                read_through: case.read_through,
                gaps: &case.gaps,
                queries,
            })
        };
        let forward = queries(&case);
        let mut backward = forward.clone();
        backward.reverse();
        let mut running = case.running.clone();
        running.reverse();
        let last = forward.len().saturating_sub(1);
        let mut turned: Vec<Share> = ask(&backward, &running)
            .into_iter()
            .map(|s| Share {
                party: match s.party {
                    Party::Query(n) => Party::Query(last - n),
                    other => other,
                },
                ..s
            })
            .collect();
        turned.sort_by_key(|s| (s.party, s.billable));
        prop_assert_eq!(ask(&forward, &case.running), turned);
    }

    /// Late records one after another, as the caller applies them: each gets the microseconds that are new, as far
    /// as `not_attributed` lasts, so together they never take one twice and never take it below 0.
    #[test]
    fn late_records_share_what_was_there_once(
        case in case(),
        records in prop::collection::vec((-10_i64..110, -10_i64..110), 0..6),
    ) {
        let mut known = queries(&case);
        let hour = |known: &[Query<'_>]| split(&MemberHour {
            hour: SMALL,
            running: &case.running,
            up_from: case.up_from,
            read_through: case.read_through,
            gaps: &case.gaps,
            queries: known,
        });
        let first = hour(&known);
        let of = |billable| first
            .iter()
            .filter(|s| s.party == Party::NotAttributed && s.billable == billable)
            .map(|s| s.micros)
            .sum::<i64>();
        let mut left = [of(true), of(false)];
        for (from, to) in records {
            let paid = late(
                &MemberHour {
                    hour: SMALL,
                    running: &case.running,
                    up_from: case.up_from,
                    read_through: case.read_through,
                    gaps: &case.gaps,
                    queries: &known,
                },
                span(from, to),
                ByFlag { billable: left[0], not_billable: left[1] },
            );
            for (n, (billable, paid)) in [(true, paid.billable), (false, paid.not_billable)].into_iter().enumerate() {
                let new: i64 = case
                    .running
                    .iter()
                    .filter(|r| r.billable == billable)
                    .flat_map(|r| r.span.from.max(SMALL.from)..r.span.to.min(SMALL.to))
                    .filter(|t| (from..to).contains(t))
                    .filter(|t| !known.iter().any(|q| runs_at(&case, q, *t)))
                    .map(|_| 1)
                    .sum();
                prop_assert_eq!(paid, new.min(left[n]));
                left[n] -= paid;
                prop_assert!(left[n] >= 0);
            }
            known.push(Query { session: "late", query: "q", started: from, ended: Some(to), rate: None });
        }
    }
}
