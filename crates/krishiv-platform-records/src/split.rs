// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The split of one member's running time in one hour among the queries that ran on it, `idle` and
//! `not_attributed`. Pure: no clock, no database, integers only, and the same
//! input in any order gives the same answer on every replica.
//!
//! **All times are microseconds since the epoch.** The caller has taken the safety margin off
//! [`MemberHour::read_through`] and has widened [`MemberHour::gaps`] by it, since the member, the collector and the
//! database each have a clock of their own.
//!
//! **What a query's window is.** An ended query's is its start to its end. Of a query without an end record only
//! what was read is known: its window ends at `read_through`, and at the start of the first gap whose end is after
//! the query's start, since its end may have been in what was lost. Every window is cut to the member's running
//! intervals, so a member's wrong clock never adds time.
//!
//! **How a stretch is shared.** The running set is constant between two window edges. Each query weighs its CPU rate
//! ([`rate`]); when a query in the stretch has no rate, or all rates are 0, every query in it weighs the same (by
//! wall time), never a mix. The largest remainder method gives out what integer division leaves, a tie going to
//! the smaller `(session, query)`.
//!
//! **What no query covers** is `idle` only where the member was up and its events were read; else it is
//! `not_attributed`.
//!
//! **The invariant:** the rows of a flag add up to the running time under that flag, to the microsecond.
//!
//! **After an hour is final** its shares never change. [`late`] says what a record that comes then is worth, and
//! the caller writes that as a pair of rows that adds up to zero.

use std::collections::{BTreeMap, BTreeSet};

/// The weight of a whole core, and of every query in a stretch that is split by wall time.
const CORE: u64 = 1_000_000;

/// A stretch of time, `from` in it and `to` not. Empty when `to` is not after `from`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Its first microsecond.
    pub from: i64,
    /// The microsecond after its last.
    pub to: i64,
}

impl Span {
    /// The part of this span that is in `other` too.
    fn within(self, other: Self) -> Self {
        Self {
            from: self.from.max(other.from),
            to: self.to.min(other.to),
        }
    }

    fn is_empty(self) -> bool {
        self.to <= self.from
    }
}

/// One running interval of the member. A caller passes an open one with the present time as its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Running {
    /// When the member ran.
    pub span: Span,
    /// Whether the time costs.
    pub billable: bool,
}

/// One query of the member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    /// Its session. Query ids are unique only inside one.
    pub session: &'a str,
    /// Its id.
    pub query: &'a str,
    /// When it began to run; its time in a queue is before this.
    pub started: i64,
    /// When it ended, `None` without an end record.
    pub ended: Option<i64>,
    /// Its CPU rate ([`rate`]), `None` when it is not known.
    pub rate: Option<u64>,
}

/// What is known of one member in one hour.
#[derive(Debug, Clone, Copy)]
pub struct MemberHour<'a> {
    /// The hour.
    pub hour: Span,
    /// The member's running intervals; parts outside the hour are left out.
    pub running: &'a [Running],
    /// When the member was up: before it, time that no query covers is start-up and not `idle`.
    pub up_from: i64,
    /// The time through which the member's events were read; `None` for a member that has no reader.
    pub read_through: Option<i64>,
    /// Stretches whose events were lost.
    pub gaps: &'a [Span],
    /// The member's queries, in any order.
    pub queries: &'a [Query<'a>],
}

/// Who a part of the time goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Party {
    /// The query at this place of [`MemberHour::queries`].
    Query(usize),
    /// Nobody: the member was up and ran nothing.
    Idle,
    /// Nobody that is known.
    NotAttributed,
}

/// The part of one party under one flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    /// Who it goes to.
    pub party: Party,
    /// Whether the time costs.
    pub billable: bool,
    /// The running time, in microseconds; never 0.
    pub micros: i64,
    /// The part of `micros` that was shared by wall time, not by CPU; 0 for the parties that are no query.
    pub wall_micros: i64,
}

/// A query's CPU rate over its window, in millionths of a core. `None` when there is none: a missing or negative
/// figure, or a wall time of 0.
#[must_use]
pub fn rate(cpu_ns: Option<i64>, wall_ns: Option<i64>) -> Option<u64> {
    let cpu = u128::try_from(cpu_ns?).ok()?;
    let wall = u128::try_from(wall_ns?).ok()?;
    let rate = (cpu * u128::from(CORE)).checked_div(wall)?;
    Some(u64::try_from(rate).unwrap_or(u64::MAX))
}

impl MemberHour<'_> {
    /// The window of `query` as far as it is known (module doc); may be empty.
    fn window(&self, query: &Query<'_>) -> Span {
        let known_to = || {
            let read = self.read_through.unwrap_or(query.started);
            self.gaps
                .iter()
                .filter(|gap| !gap.is_empty() && query.started < gap.to)
                .fold(read, |to, gap| to.min(gap.from))
        };
        Span {
            from: query.started,
            to: query.ended.unwrap_or_else(known_to),
        }
    }

    /// Who a stretch that no query covers goes to. No edge of what is known lies inside `stretch`.
    fn uncovered(&self, stretch: Span) -> Party {
        let read = self.read_through.is_some_and(|read| stretch.to <= read);
        let up = self.up_from <= stretch.from;
        let lost = self.gaps.iter().any(|gap| !gap.within(stretch).is_empty());
        if read && up && !lost {
            Party::Idle
        } else {
            Party::NotAttributed
        }
    }
}

/// Splits the member's running time in the hour. The shares are in order of party, then of the flag, at most one
/// for each pair.
#[must_use]
pub fn split(input: &MemberHour<'_>) -> Vec<Share> {
    // Queries by rank: the order of their keys, which decides ties. The place comes last, so that even two queries
    // of one key have an order.
    let mut by_key: Vec<usize> = (0..input.queries.len()).collect();
    let key = |place: &usize| {
        input
            .queries
            .get(*place)
            .map(|q| (q.session.as_bytes(), q.query.as_bytes(), q.started, q.ended))
    };
    by_key.sort_by_key(|place| (key(place), *place));
    let ranked: Vec<(usize, Option<u64>, Span)> = by_key
        .into_iter()
        .filter_map(|place| {
            let query = input.queries.get(place)?;
            Some((place, query.rate, input.window(query).within(input.hour)))
        })
        .filter(|(_, _, window)| !window.is_empty())
        .collect();

    let mut shares: BTreeMap<(Party, bool), (i64, i64)> = BTreeMap::new();
    for running in input.running {
        let span = running.span.within(input.hour);
        if span.is_empty() {
            continue;
        }
        for (stretch, set) in stretches(input, span, &ranked) {
            let length = stretch.to - stretch.from;
            if set.is_empty() {
                let party = input.uncovered(stretch);
                shares.entry((party, running.billable)).or_default().0 += length;
                continue;
            }
            let members: Vec<(usize, Option<u64>)> = set
                .iter()
                .filter_map(|rank| ranked.get(*rank))
                .map(|(place, rate, _)| (*place, *rate))
                .collect();
            let (parts, by_wall) = share(length, &members);
            for ((place, _), part) in members.iter().zip(parts) {
                let sum = shares
                    .entry((Party::Query(*place), running.billable))
                    .or_default();
                sum.0 += part;
                if by_wall {
                    sum.1 += part;
                }
            }
        }
    }
    shares
        .into_iter()
        .filter(|(_, (micros, _))| *micros > 0)
        .map(|((party, billable), (micros, wall_micros))| Share {
            party,
            billable,
            micros,
            wall_micros,
        })
        .collect()
}

/// The time in the hour that the queries were charged for or ran in, merged and in order. As ended queries, these
/// spans stand for the hour's own ones in [`late`].
#[must_use]
pub fn covered(input: &MemberHour<'_>) -> Vec<Span> {
    let windows = input.queries.iter().map(|q| input.window(q));
    merged(windows.map(|w| w.within(input.hour)).collect())
}

/// `spans` in order, those that touch as one, without the empty ones.
#[must_use]
pub fn merged(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|span| !span.is_empty());
    spans.sort_unstable_by_key(|span| span.from);
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        match out.last_mut() {
            Some(last) if span.from <= last.to => last.to = last.to.max(span.to),
            _ => out.push(span),
        }
    }
    out
}

/// Running time, kept apart by whether it costs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ByFlag {
    /// Microseconds that cost.
    pub billable: i64,
    /// Microseconds that do not.
    pub not_billable: i64,
}

/// What a record that came after its hour was final takes from the hour's `not_attributed`, per flag: the part of
/// `window` in the hour's running time that no record in `known` covers, at most what is `left`.
///
/// - `known` is the hour **as its last split read it**, with that split's `read_through` and `gaps`, so that a query
///   without an end record keeps the window it was charged for. Each late record already paid in the hour is added to
///   its queries as an ended one. The late query's own row of that split stays in it: it paid for that part then.
/// - `left` is the hour's `not_attributed` less the corrections already written against it. Below 0 counts as 0.
///
/// Two calls for one hour must not run side by side: the second needs the first one's record and its `left`. A part
/// of the window that was `idle` counts as uncovered, as the rule has it, so it too is paid from `not_attributed`.
#[must_use]
pub fn late(known: &MemberHour<'_>, window: Span, left: ByFlag) -> ByFlag {
    let mut covered: Vec<Span> = known.queries.iter().map(|q| known.window(q)).collect();
    covered.sort_unstable_by_key(|span| span.from);
    let mut open = ByFlag::default();
    for running in known.running {
        let part = running.span.within(known.hour).within(window);
        if part.is_empty() {
            continue;
        }
        let sum = if running.billable {
            &mut open.billable
        } else {
            &mut open.not_billable
        };
        // Everything of `part` before `at` is counted or covered.
        let mut at = part.from;
        for span in &covered {
            let span = span.within(part);
            if !span.is_empty() {
                *sum += (span.from - at).max(0);
                at = at.max(span.to);
            }
        }
        *sum += part.to - at;
    }
    ByFlag {
        billable: open.billable.min(left.billable).max(0),
        not_billable: open.not_billable.min(left.not_billable).max(0),
    }
}

/// `span` cut at every edge inside it, each stretch with the ranks of the queries that run through it. The
/// stretches cover `span` without a hole.
fn stretches(
    input: &MemberHour<'_>,
    span: Span,
    ranked: &[(usize, Option<u64>, Span)],
) -> Vec<(Span, BTreeSet<usize>)> {
    // At each edge: the ranks that begin there and those that end there.
    let mut edges: BTreeMap<i64, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    edges.entry(span.from).or_default();
    for (rank, (_, _, window)) in ranked.iter().enumerate() {
        let window = window.within(span);
        if !window.is_empty() {
            edges.entry(window.from).or_default().0.push(rank);
            edges.entry(window.to).or_default().1.push(rank);
        }
    }
    let gaps = input.gaps.iter().flat_map(|gap| [gap.from, gap.to]);
    for edge in gaps.chain([input.up_from]).chain(input.read_through) {
        if span.from < edge && edge < span.to {
            edges.entry(edge).or_default();
        }
    }
    edges.entry(span.to).or_default();

    let mut found = Vec::with_capacity(edges.len());
    let mut set = BTreeSet::new();
    let mut from = span.from;
    for (at, (begin, end)) in edges {
        if from < at {
            found.push((Span { from, to: at }, set.clone()));
        }
        for rank in end {
            set.remove(&rank);
        }
        set.extend(begin);
        from = at;
    }
    found
}

/// Shares `length` microseconds among `members` (in the order that decides ties): one part for each, and whether it
/// was shared by wall time. The parts add up to `length`.
fn share(length: i64, members: &[(usize, Option<u64>)]) -> (Vec<i64>, bool) {
    let rates: Option<Vec<u64>> = members.iter().map(|(_, rate)| *rate).collect();
    let (weights, by_wall) = match rates {
        Some(rates) if rates.iter().any(|rate| *rate > 0) => (rates, false),
        _ => (vec![CORE; members.len()], true),
    };
    let sum: u128 = weights.iter().map(|w| u128::from(*w)).sum();
    let whole = u128::from(length.unsigned_abs());
    let mut parts = Vec::with_capacity(weights.len());
    let mut rests = Vec::with_capacity(weights.len());
    let mut given = 0_i64;
    for (at, weight) in weights.iter().enumerate() {
        let product = whole * u128::from(*weight);
        // The weights are not all 0, and a part is at most `length`.
        let part = product.checked_div(sum).unwrap_or(0);
        let part = i64::try_from(part).unwrap_or(length);
        given += part;
        parts.push(part);
        rests.push((std::cmp::Reverse(product.checked_rem(sum).unwrap_or(0)), at));
    }
    // What is left is less than the number of parts with a remainder, so a weight of 0 gets nothing.
    rests.sort_unstable();
    let left = usize::try_from(length - given).unwrap_or(0);
    for (_, at) in rests.into_iter().take(left) {
        if let Some(part) = parts.get_mut(at) {
            *part += 1;
        }
    }
    (parts, by_wall)
}
