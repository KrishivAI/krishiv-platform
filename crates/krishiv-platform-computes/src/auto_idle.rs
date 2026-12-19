// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Auto's rule for the idle timeout (T8 RT2-a1), without the store: which
//! of a compute's interval rows are its idle stops, whether someone came back after each, and the move that follows.
//!
//! **A compute's idle stop** is an interval that ended with `IdleStop` while no other interval of the compute was open,
//! so a compute with two members counts the stop of the last one only. **A return** is the first later interval of a
//! new member that a person started (`start_kind = 'person'`, not a replacement's overlap): a crash restart or a start
//! of the platform's is no one coming back. A stop is **returned** when that start came within `T + S` (the timeout in
//! effect and the cold-start allowance), **unused** when it came later or not at all once `T + S` has passed, and
//! **pending** before then; a pending stop is no evidence yet.
//!
//! One returned stop lengthens the timeout by a half; three unused ones shorten it by a quarter; lengthen wins. The
//! loop keeps only the stops after the reset point, so each change needs new evidence.

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::auto::Bounds;
use crate::settings::IDLE_MIN_SECONDS;

/// Unused stops in a row that shorten the timeout.
pub const UNUSED_TO_SHORTEN: usize = 3;

/// One `compute_intervals` row, as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interval {
    /// The member.
    pub member_id: Uuid,
    /// When the member was ready.
    pub started_at: Timestamp,
    /// When its process ended, after its drain; `None` while open.
    pub stopped_at: Option<Timestamp>,
    /// It ended with `IdleStop`.
    pub idle_stop: bool,
    /// A person asked for this start (`start_kind = 'person'`).
    pub person_start: bool,
    /// A replacement's overlapping row (`bill_reason = 'replace_overlap'`).
    pub replace_overlap: bool,
}

/// What became of an idle stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// `T + S` has not passed and no one came back yet: no evidence.
    Pending,
    /// No one came back within `T + S`.
    Unused,
    /// Someone came back within `T + S`.
    Returned,
}

/// Why Auto changed the idle timeout: the stored `reason` word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Three unused stops: shorter.
    Unused,
    /// A returned stop: longer.
    Returned,
    /// Auto's value was above the install's lowered maximum.
    InstallMax,
}

impl Reason {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unused => "idle_unused",
            Self::Returned => "idle_returned",
            Self::InstallMax => "install_max",
        }
    }
}

/// The compute's idle stops after `since`, oldest first, each with its outcome as of `now`. `timeout` is `T`, the
/// timeout in effect (the reset point makes it the same for every stop counted), `allowance` is `S`.
#[must_use]
pub fn stops(
    rows: &[Interval],
    since: Timestamp,
    timeout: SignedDuration,
    allowance: SignedDuration,
    now: Timestamp,
) -> Vec<(Timestamp, Outcome)> {
    let mut out: Vec<(Timestamp, Outcome)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(stop) = row.stopped_at.filter(|at| row.idle_stop && *at > since) else {
            continue;
        };
        // Another interval still open at the stop: a member stopped, not the compute.
        let open_beside = rows.iter().enumerate().any(|(j, o)| {
            j != i && o.started_at <= stop && o.stopped_at.is_none_or(|end| end > stop)
        });
        // Two members that stopped at the same instant are one stop.
        if open_beside || out.iter().any(|(at, _)| *at == stop) {
            continue;
        }
        let back = rows
            .iter()
            .filter(|o| {
                o.started_at > stop
                    && o.person_start
                    && !o.replace_overlap
                    && o.member_id != row.member_id
            })
            .map(|o| o.started_at)
            .min();
        let deadline = stop
            .checked_add(timeout.saturating_add(allowance))
            .unwrap_or(Timestamp::MAX);
        let outcome = match back {
            Some(at) if at <= deadline => Outcome::Returned,
            Some(_) => Outcome::Unused,
            None if now > deadline => Outcome::Unused,
            None => Outcome::Pending,
        };
        out.push((stop, outcome));
    }
    out.sort_by_key(|(at, _)| *at);
    out
}

/// The moves the outcomes ask of the timeout in effect `timeout` (seconds), before the bounds, in the order to try
/// them: longer by a half after a returned stop, then shorter by a quarter after [`UNUSED_TO_SHORTEN`] unused ones in a
/// row since the last return. Pending stops are skipped. Lengthen wins; the loop tries the shortening only when the
/// bounds leave no room to lengthen, so a return at the ceiling does not block the unused stops after it (review of
/// #158, P3 1).
#[must_use]
pub fn wanted(timeout: u32, outcomes: &[Outcome]) -> Vec<(u32, Reason)> {
    let counted: Vec<Outcome> = outcomes
        .iter()
        .copied()
        .filter(|o| *o != Outcome::Pending)
        .collect();
    let mut moves = Vec::new();
    if counted.contains(&Outcome::Returned) {
        moves.push((timeout.saturating_add(timeout / 2), Reason::Returned));
    }
    let unused_in_a_row = counted
        .iter()
        .rev()
        .take_while(|o| **o == Outcome::Unused)
        .count();
    if unused_in_a_row >= UNUSED_TO_SHORTEN {
        moves.push((timeout - timeout / 4, Reason::Unused));
    }
    moves
}

/// A value of Auto's within the compute's bounds, then under the install's maximum, which wins when the two cross:
/// `min(max(min(v, most), least), install_max)`. `most` is `idle_timeout_max_s`, else the compute's own timeout
/// `own`, so Auto never goes above what was asked for without a bound that allows it.
#[must_use]
pub fn clamp(value: u32, bounds: &Bounds, own: u32, install_max: u32) -> u32 {
    let most = bounds.idle_timeout_max_s.unwrap_or(own);
    let least = bounds.idle_timeout_min_s.unwrap_or(IDLE_MIN_SECONDS);
    value.min(most).max(least).min(install_max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: SignedDuration = SignedDuration::from_secs(600);
    const S: SignedDuration = SignedDuration::from_secs(120);

    fn at(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn member(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// A person's start of member `m` at `from`, ended by an idle stop at `to`.
    fn idle(m: u128, from: i64, to: i64) -> Interval {
        Interval {
            member_id: member(m),
            started_at: at(from),
            stopped_at: Some(at(to)),
            idle_stop: true,
            person_start: true,
            replace_overlap: false,
        }
    }

    fn open(m: u128, from: i64) -> Interval {
        Interval {
            stopped_at: None,
            idle_stop: false,
            ..idle(m, from, from)
        }
    }

    fn outcomes(rows: &[Interval], now: i64) -> Vec<Outcome> {
        stops(rows, at(0), T, S, at(now))
            .into_iter()
            .map(|(_, o)| o)
            .collect()
    }

    #[test]
    fn a_return_within_the_timeout_and_the_allowance_is_returned() {
        // Stop at 1000; T + S = 720 s: back at 1720 is returned, at 1721 it is not.
        let rows = [idle(1, 10, 1000), open(2, 1720)];
        assert_eq!(outcomes(&rows, 5000), [Outcome::Returned]);
        let rows = [idle(1, 10, 1000), open(2, 1721)];
        assert_eq!(outcomes(&rows, 5000), [Outcome::Unused]);
    }

    #[test]
    fn a_stop_within_the_timeout_and_the_allowance_is_pending() {
        let rows = [idle(1, 10, 1000)];
        assert_eq!(outcomes(&rows, 1720), [Outcome::Pending]);
        assert_eq!(outcomes(&rows, 1721), [Outcome::Unused]);
    }

    #[test]
    fn a_crash_restart_a_platform_start_or_an_overlap_is_no_return() {
        let crash = Interval {
            person_start: false,
            ..open(2, 1100)
        };
        let overlap = Interval {
            replace_overlap: true,
            ..open(3, 1100)
        };
        let same_member = open(1, 1100);
        for later in [crash, overlap, same_member] {
            let rows = [idle(1, 10, 1000), later];
            assert_eq!(outcomes(&rows, 5000), [Outcome::Unused]);
        }
    }

    #[test]
    fn two_members_idle_stopping_count_as_one_stop() {
        // Member 1 stops while member 2 runs: not the compute's stop. Member 2's stop is.
        let rows = [idle(1, 10, 900), idle(2, 20, 1000)];
        assert_eq!(
            stops(&rows, at(0), T, S, at(5000)),
            [(at(1000), Outcome::Unused)]
        );
        // Both at the same instant: one stop.
        let rows = [idle(1, 10, 1000), idle(2, 20, 1000)];
        assert_eq!(outcomes(&rows, 5000), [Outcome::Unused]);
    }

    #[test]
    fn only_stops_after_the_reset_point_count() {
        let rows = [idle(1, 10, 1000), idle(2, 2000, 3000)];
        assert_eq!(
            stops(&rows, at(1000), T, S, at(9000)),
            [(at(3000), Outcome::Unused)]
        );
    }

    #[test]
    fn three_unused_stops_shorten_and_one_return_lengthens() {
        use Outcome::{Pending, Returned, Unused};
        assert_eq!(wanted(600, &[Unused, Unused]), vec![]);
        assert_eq!(
            wanted(600, &[Unused, Unused, Unused]),
            vec![(450, Reason::Unused)]
        );
        // A pending stop is skipped, not a break in the row.
        assert_eq!(
            wanted(600, &[Unused, Unused, Pending, Unused]),
            vec![(450, Reason::Unused)]
        );
        assert_eq!(wanted(600, &[Returned]), vec![(900, Reason::Returned)]);
        // Lengthen first; the unused stops before the return are no row.
        assert_eq!(
            wanted(600, &[Unused, Unused, Unused, Returned]),
            vec![(900, Reason::Returned)]
        );
        // Three unused after a return: shortening is the second choice.
        assert_eq!(
            wanted(600, &[Returned, Unused, Unused, Unused]),
            vec![(900, Reason::Returned), (450, Reason::Unused)]
        );
        assert_eq!(wanted(600, &[Pending]), vec![]);
    }

    #[test]
    fn the_bounds_apply_first_and_the_install_maximum_last() {
        let none = Bounds::default();
        // Without a maximum of its own Auto stays at or under the compute's own timeout.
        assert_eq!(clamp(900, &none, 600, 3600), 600);
        assert_eq!(clamp(30, &none, 600, 3600), IDLE_MIN_SECONDS);
        let bounds = Bounds {
            idle_timeout_min_s: Some(1200),
            idle_timeout_max_s: Some(2400),
            ..Bounds::default()
        };
        // Above `idle_timeout_max_s`: cut to it before the install's maximum applies.
        assert_eq!(clamp(3000, &bounds, 600, 3600), 2400);
        assert_eq!(clamp(3000, &bounds, 600, 2000), 2000);
        // The install's maximum wins over `idle_timeout_min_s` when the two cross.
        assert_eq!(clamp(1300, &bounds, 600, 900), 900);
    }
}
