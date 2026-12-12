// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Billing intervals and the open edition's Usage feed (CM-T10).
//!
//! `compute_intervals` is the meter: the running time of `billable` rows times the size's rate, with a 60 s
//! minimum per billable start in the cloud (waived for `platform` and `crash` starts, and for a member with no
//! billable row). This module holds the pure rules: a start's `start_kind`, the observed times an interval opens
//! and closes at, and the per-size sums `GET /computes/{c}/usage?since=` answers with. The fenced writes that
//! insert and cut the rows are the reconcile loop's.

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;

use crate::ParseError;
use crate::claims::StartCause;
use crate::compute_state::StopReason;
use crate::sizes::SizeList;

/// `compute_intervals.start_kind`: who the start is billed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartKind {
    /// A person's start: the 60 s minimum applies.
    Person,
    /// The platform's: no minimum.
    Platform,
    /// A crash restart: continues the bill, no minimum.
    Crash,
}

impl StartKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Person, Self::Platform, Self::Crash];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Platform => "platform",
            Self::Crash => "crash",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == word)
            .ok_or_else(|| ParseError::new("start kind", word))
    }

    /// Whether the start pays the minimum.
    #[must_use]
    pub const fn pays_minimum(self) -> bool {
        matches!(self, Self::Person)
    }
}

/// `start_kind` of a start: computed once when the member row is inserted, from its cause and the compute's
/// `stop_reason` at the start (`None` when the compute was not stopped). The two overrides (the first start
/// after a `QueueEviction` or a `Quota` stop) win over the cause rows, except for a crash restart, which cannot
/// follow a stop.
#[must_use]
pub const fn start_kind(cause: StartCause, stop_before: Option<StopReason>) -> StartKind {
    match (cause, stop_before) {
        (StartCause::CrashRestart, _) => StartKind::Crash,
        (_, Some(StopReason::QueueEviction)) => StartKind::Platform,
        (_, Some(StopReason::Quota)) => StartKind::Person,
        (StartCause::PlatformReplace, _) => StartKind::Platform,
        _ => StartKind::Person,
    }
}

/// `compute_intervals.start_path`: how the member started (`cold` on every backend without a pool). Shown,
/// never billed on. Named for the column's meaning, not `StartPath`, which is [`crate::refusal::StartPath`]
/// (on demand or a manual start).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartRoute {
    /// A new machine or process.
    Cold,
    /// A warm pool claim.
    Warm,
    /// A retained machine.
    Retained,
}

impl StartRoute {
    /// Every path.
    pub const ALL: [Self; 3] = [Self::Cold, Self::Warm, Self::Retained];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Warm => "warm",
            Self::Retained => "retained",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == word)
            .ok_or_else(|| ParseError::new("start path", word))
    }
}

/// `compute_intervals.bill_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BillReason {
    /// An ordinary billable stretch.
    Normal,
    /// A replace's overlap (new member before the switch, old member's drain after it): not billable.
    ReplaceOverlap,
    /// A crash restart continuing the bill.
    CrashRestart,
    /// A start no signed-in request followed: not billable.
    UnusedStart,
}

impl BillReason {
    /// Every reason.
    pub const ALL: [Self; 4] = [
        Self::Normal,
        Self::ReplaceOverlap,
        Self::CrashRestart,
        Self::UnusedStart,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::ReplaceOverlap => "replace_overlap",
            Self::CrashRestart => "crash_restart",
            Self::UnusedStart => "unused_start",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|r| r.as_str() == word)
            .ok_or_else(|| ParseError::new("bill reason", word))
    }

    /// Whether rows of this reason are billable.
    #[must_use]
    pub const fn billable(self) -> bool {
        matches!(self, Self::Normal | Self::CrashRestart)
    }

    /// The reason of a member's first interval. A crash restart continues the bill. A person's or the platform's
    /// replace starts the new member beside the old one (`replacement`: the member is inserted with `accepts_new
    /// = false`): its time from ready to the switch is a `replace_overlap` row, so the customer pays for one
    /// member at a time; the writer cuts a `normal` row at the switch. The stop-then-start form of the same
    /// causes has no overlap and opens a `normal` row.
    #[must_use]
    pub const fn first(kind: StartKind, replacement: bool) -> Self {
        match kind {
            StartKind::Crash => Self::CrashRestart,
            StartKind::Person | StartKind::Platform if replacement => Self::ReplaceOverlap,
            StartKind::Person | StartKind::Platform => Self::Normal,
        }
    }
}

/// `started_at` of a member's first interval: the backend's observed ready time where it has one (Kubernetes
/// `Ready`), else the pass whose `/readyz` first succeeded (later than the true moment: in the customer's
/// favour).
#[must_use]
pub fn opened_at(backend_ready_at: Option<Timestamp>, readyz_pass_at: Timestamp) -> Timestamp {
    backend_ready_at.unwrap_or(readyz_pass_at)
}

/// How a member's stop was seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSeen {
    /// A planned stop: the backend's exit time if it reports one (pidfd, Docker `State.FinishedAt`, Kubernetes
    /// `terminated.finishedAt`), else the pass that saw it.
    Planned {
        /// The backend's exit time.
        backend_finished_at: Option<Timestamp>,
        /// The reconcile pass that saw the stop.
        pass_at: Timestamp,
    },
    /// A crash, a lost `platformd` or a member found dead: closes at the last time it was seen running.
    Lost {
        /// `compute_members.last_seen_at`.
        last_seen_at: Timestamp,
    },
}

/// `stopped_at` of the member's open interval, never before it opened (the table's check) and, for a lost
/// member, never after `last_seen_at`.
#[must_use]
pub fn closed_at(seen: StopSeen, started_at: Timestamp) -> Timestamp {
    let at = match seen {
        StopSeen::Planned {
            backend_finished_at,
            pass_at,
        } => backend_finished_at.unwrap_or(pass_at),
        StopSeen::Lost { last_seen_at } => last_seen_at,
    };
    at.max(started_at)
}

/// One `compute_intervals` row, as the Usage feed reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interval {
    /// The member (the minimum is per member).
    pub member_id: String,
    /// The size it ran at.
    pub size: String,
    /// Observed open time.
    pub started_at: Timestamp,
    /// Observed close time; `None` while open.
    pub stopped_at: Option<Timestamp>,
    /// Billable.
    pub billable: bool,
    /// Set on the member's first interval only.
    pub start_kind: Option<StartKind>,
}

/// The edition's billing rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageRules {
    /// The minimum billed per member whose first start pays it, in milliseconds (cloud 60 s, open edition 0).
    pub minimum_ms: u64,
}

impl UsageRules {
    /// The open edition: seconds as run, no minimum.
    pub const OPEN: Self = Self { minimum_ms: 0 };
    /// The cloud: 60 s minimum per billable person start.
    pub const CLOUD: Self = Self { minimum_ms: 60_000 };
}

/// One size's line of the Usage feed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageLine {
    /// Members whose first interval opened in the window.
    pub starts: u64,
    /// Running time of every row in the window.
    pub running_ms: u64,
    /// Running time of billable rows.
    pub billable_ms: u64,
    /// Billable time with the minimum applied.
    pub billed_ms: u64,
    /// The admin's own cost for `billed_ms` (open edition, when the size sets `cost_per_hour`), rounded down.
    pub cost: Option<u64>,
    /// Credits for `billed_ms`, in thousandths, rounded up (cloud, when the size sets `credits_per_hour`).
    pub credits_milli: Option<u64>,
}

/// A size's Usage figures since a time.
pub type Usage = BTreeMap<String, UsageLine>;

/// Why the feed cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError {
    /// The member whose rows overlap.
    pub member_id: String,
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "intervals of member {} overlap", self.member_id)
    }
}

impl std::error::Error for UsageError {}

fn ms_between(from: Timestamp, to: Timestamp) -> u64 {
    u64::try_from(to.as_millisecond().saturating_sub(from.as_millisecond())).unwrap_or(0)
}

/// The Usage feed (`GET /computes/{c}/usage?since=`): per size, the time inside `[since, now]` (open rows run
/// to `now`), and the billed time. The minimum is added for a member whose first interval opened in the window,
/// paid by its `start_kind`, and which has a billable row; a size missing from the list (a removed size's old
/// rows) is reported without cost or credits.
///
/// The caller passes every row of each member that overlaps the window, with the member's first row when it
/// opened inside the window (only that row carries `start_kind`). A member whose first row opened before
/// `since` pays no minimum in this window: the window that holds its start does.
///
/// # Errors
/// [`UsageError`] when a member's rows overlap (the table forbids it; a sign of a broken writer).
pub fn usage(
    intervals: &[Interval],
    since: Timestamp,
    now: Timestamp,
    sizes: &SizeList,
    rules: UsageRules,
) -> Result<Usage, UsageError> {
    let mut by_member: BTreeMap<&str, Vec<&Interval>> = BTreeMap::new();
    for i in intervals {
        by_member.entry(i.member_id.as_str()).or_default().push(i);
    }
    let mut out = Usage::new();
    for (member, mut rows) in by_member {
        // An open row sorts after a closed one that starts at the same instant (a zero-length row).
        rows.sort_by_key(|r| (r.started_at, r.stopped_at.is_none(), r.stopped_at));
        for pair in rows.windows(2) {
            if pair[0]
                .stopped_at
                .is_none_or(|end| end > pair[1].started_at)
            {
                return Err(UsageError {
                    member_id: member.to_owned(),
                });
            }
        }
        let mut member_billable: BTreeMap<&str, u64> = BTreeMap::new();
        let first = rows[0];
        for r in &rows {
            let start = r.started_at.max(since);
            let end = r.stopped_at.unwrap_or(now).min(now);
            let ms = if end > start {
                ms_between(start, end)
            } else {
                0
            };
            let line = out.entry(r.size.clone()).or_default();
            line.running_ms += ms;
            if r.billable {
                line.billable_ms += ms;
                *member_billable.entry(r.size.as_str()).or_default() += ms;
            }
        }
        // Only a member's first interval carries `start_kind`: a later row that opens in the window (the
        // caller passed it without the first one) is no start.
        let opened_in_window =
            first.start_kind.is_some() && first.started_at >= since && first.started_at <= now;
        if opened_in_window {
            out.entry(first.size.clone()).or_default().starts += 1;
        }
        let pays = opened_in_window
            && first.start_kind.is_some_and(StartKind::pays_minimum)
            && !member_billable.is_empty();
        let total: u64 = member_billable.values().sum();
        for (size, ms) in member_billable {
            // The shortfall to the minimum is billed at the first interval's size.
            let topped = if pays && size == first.size.as_str() {
                ms + rules.minimum_ms.saturating_sub(total)
            } else {
                ms
            };
            if let Some(line) = out.get_mut(size) {
                line.billed_ms += topped;
            }
        }
        if pays && !rows.iter().any(|r| r.billable && r.size == first.size) {
            // The first row is not billable but a later one is: the shortfall goes to that size's line.
            if let Some(r) = rows.iter().find(|r| r.billable)
                && let Some(line) = out.get_mut(&r.size)
            {
                line.billed_ms += rules.minimum_ms.saturating_sub(total);
            }
        }
    }
    for (size, line) in &mut out {
        if let Ok(s) = sizes.get(size) {
            let billed = u128::from(line.billed_ms);
            line.cost = s
                .cost_per_hour
                .map(|c| u64::try_from(billed * u128::from(c) / 3_600_000).unwrap_or(u64::MAX));
            line.credits_milli = s.credits_per_hour.map(|c| {
                u64::try_from((billed * u128::from(c)).div_ceil(3_600)).unwrap_or(u64::MAX)
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    use crate::sizes::Size;

    fn t(s: i64) -> Timestamp {
        Timestamp::constant(1_800_000_000 + s, 0)
    }

    fn row(
        member: &str,
        size: &str,
        from: i64,
        to: Option<i64>,
        billable: bool,
        kind: Option<StartKind>,
    ) -> Interval {
        Interval {
            member_id: member.into(),
            size: size.into(),
            started_at: t(from),
            stopped_at: to.map(t),
            billable,
            start_kind: kind,
        }
    }

    fn sizes() -> Result<SizeList, crate::sizes::SizeError> {
        let s = |name: &str, cost, credits| Size {
            name: name.into(),
            cpu: 4,
            memory_bytes: 1,
            local_disk_bytes: 0,
            machines: 1,
            credits_per_hour: credits,
            cost_per_hour: cost,
            available: true,
        };
        SizeList::new(vec![s("XS", Some(360), Some(1)), s("S", None, None)])
    }

    #[test]
    fn words_round_trip() -> TestResult {
        for c in StartCause::ALL {
            assert_eq!(c.as_str().parse::<StartCause>(), Ok(c));
        }
        for k in StartKind::ALL {
            assert_eq!(StartKind::parse(k.as_str()), Ok(k));
        }
        for p in StartRoute::ALL {
            assert_eq!(StartRoute::parse(p.as_str()), Ok(p));
        }
        for r in BillReason::ALL {
            assert_eq!(BillReason::parse(r.as_str()), Ok(r));
        }
        assert!("Start".parse::<StartCause>().is_err());
        assert!(StartKind::parse("").is_err());
        assert!(StartRoute::parse("hot").is_err());
        assert!(BillReason::parse("free").is_err());
        Ok(())
    }

    #[test]
    fn start_kind_table() -> TestResult {
        use StartCause as C;
        // Cause rows, the compute not stopped or stopped by anything but the two overrides.
        for stop in [
            None,
            Some(StopReason::Spec),
            Some(StopReason::IdleStop),
            Some(StopReason::CrashLoop),
        ] {
            for c in [
                C::Start,
                C::Wake,
                C::Statement,
                C::Scheduled,
                C::Restart,
                C::Resize,
                C::Upgrade,
            ] {
                assert_eq!(start_kind(c, stop), StartKind::Person, "{c:?} {stop:?}");
            }
            assert_eq!(start_kind(C::PlatformReplace, stop), StartKind::Platform);
            assert_eq!(start_kind(C::CrashRestart, stop), StartKind::Crash);
        }
        // Overrides win over the cause rows; never over a crash restart.
        for c in StartCause::ALL {
            let eviction = start_kind(c, Some(StopReason::QueueEviction));
            let quota = start_kind(c, Some(StopReason::Quota));
            if c == C::CrashRestart {
                assert_eq!((eviction, quota), (StartKind::Crash, StartKind::Crash));
            } else {
                assert_eq!(eviction, StartKind::Platform, "{c:?}");
                assert_eq!(quota, StartKind::Person, "{c:?}");
            }
        }
        assert!(StartKind::Person.pays_minimum());
        assert!(!StartKind::Platform.pays_minimum());
        assert!(!StartKind::Crash.pays_minimum());
        Ok(())
    }

    #[test]
    fn bill_reasons() -> TestResult {
        assert!(BillReason::Normal.billable());
        assert!(BillReason::CrashRestart.billable());
        assert!(!BillReason::ReplaceOverlap.billable());
        assert!(!BillReason::UnusedStart.billable());
        for replacement in [false, true] {
            assert_eq!(
                BillReason::first(StartKind::Crash, replacement),
                BillReason::CrashRestart
            );
        }
        for kind in [StartKind::Person, StartKind::Platform] {
            assert_eq!(BillReason::first(kind, false), BillReason::Normal);
            assert_eq!(BillReason::first(kind, true), BillReason::ReplaceOverlap);
            assert!(!BillReason::first(kind, true).billable());
        }
        Ok(())
    }

    #[test]
    fn observed_times() -> TestResult {
        assert_eq!(opened_at(Some(t(1)), t(5)), t(1));
        assert_eq!(opened_at(None, t(5)), t(5));
        let planned = |b, p| StopSeen::Planned {
            backend_finished_at: b,
            pass_at: p,
        };
        assert_eq!(closed_at(planned(Some(t(9)), t(12)), t(0)), t(9));
        assert_eq!(closed_at(planned(None, t(12)), t(0)), t(12));
        assert_eq!(closed_at(StopSeen::Lost { last_seen_at: t(7) }, t(0)), t(7));
        // Never before the interval opened.
        assert_eq!(
            closed_at(
                StopSeen::Lost {
                    last_seen_at: t(-3)
                },
                t(0)
            ),
            t(0)
        );
        Ok(())
    }

    #[test]
    fn usage_open_edition_counts_seconds_and_cost() -> TestResult {
        let rows = [
            row("m1", "XS", 0, Some(30), true, Some(StartKind::Person)),
            row("m2", "XS", 100, None, true, Some(StartKind::Person)),
            row("m3", "S", 0, Some(40), false, Some(StartKind::Person)),
        ];
        let u = usage(&rows, t(0), t(130), &sizes()?, UsageRules::OPEN)?;
        let xs = &u["XS"];
        assert_eq!(
            (xs.starts, xs.running_ms, xs.billable_ms, xs.billed_ms),
            (2, 60_000, 60_000, 60_000)
        );
        // 360 an hour for 60 s.
        assert_eq!(xs.cost, Some(6));
        assert_eq!(xs.credits_milli, Some(17));
        let s = &u["S"];
        assert_eq!(
            (s.running_ms, s.billable_ms, s.billed_ms, s.cost),
            (40_000, 0, 0, None)
        );
        Ok(())
    }

    #[test]
    fn cloud_minimum_per_person_start() -> TestResult {
        let rules = UsageRules::CLOUD;
        let list = sizes()?;
        let one = |kind, billable| {
            usage(
                &[row("m", "XS", 0, Some(20), billable, Some(kind))],
                t(0),
                t(100),
                &list,
                rules,
            )
        };
        assert_eq!(one(StartKind::Person, true)?["XS"].billed_ms, 60_000);
        assert_eq!(one(StartKind::Platform, true)?["XS"].billed_ms, 20_000);
        assert_eq!(one(StartKind::Crash, true)?["XS"].billed_ms, 20_000);
        // A member with no billable row gets no minimum.
        assert_eq!(one(StartKind::Person, false)?["XS"].billed_ms, 0);
        // Over the minimum: billed as run.
        let long = usage(
            &[row("m", "XS", 0, Some(90), true, Some(StartKind::Person))],
            t(0),
            t(100),
            &sizes()?,
            rules,
        )?;
        assert_eq!(long["XS"].billed_ms, 90_000);
        // A member that opened before the window pays no minimum in it.
        let before = usage(
            &[row("m", "XS", -50, Some(10), true, Some(StartKind::Person))],
            t(0),
            t(100),
            &sizes()?,
            rules,
        )?;
        assert_eq!((before["XS"].starts, before["XS"].billed_ms), (0, 10_000));
        Ok(())
    }

    #[test]
    fn cut_rows_and_replace_overlap() -> TestResult {
        let rules = UsageRules::CLOUD;
        // An unused start's row, then (after a cut) billable rows at another size: the shortfall goes there.
        let rows = [
            row("m", "XS", 0, Some(5), false, Some(StartKind::Person)),
            row("m", "S", 5, Some(15), true, None),
        ];
        let u = usage(&rows, t(0), t(100), &sizes()?, rules)?;
        assert_eq!(u["XS"].billed_ms, 0);
        assert_eq!(u["S"].billed_ms, 60_000);
        // Rows of one member cut at the same instant: the minimum counts both billable rows.
        let rows = [
            row("m", "XS", 0, Some(30), true, Some(StartKind::Person)),
            row("m", "XS", 30, Some(40), false, None),
            row("m", "S", 40, Some(60), true, None),
        ];
        let u = usage(&rows, t(0), t(100), &sizes()?, rules)?;
        assert_eq!(u["XS"].billed_ms, 40_000);
        assert_eq!(u["XS"].running_ms, 40_000);
        assert_eq!(u["S"].billed_ms, 20_000);
        // The window clips rows; open rows end at `now`; rows after `now` count nothing.
        let rows = [
            row("a", "XS", -10, Some(10), true, None),
            row("b", "XS", 90, None, true, Some(StartKind::Person)),
            row("c", "XS", 200, None, true, Some(StartKind::Person)),
            // A later row of a member whose first row ended before the window: no start.
            row("d", "XS", 50, Some(60), true, None),
        ];
        let u = usage(&rows, t(0), t(100), &sizes()?, rules)?;
        assert_eq!((u["XS"].running_ms, u["XS"].starts), (30_000, 1));
        Ok(())
    }

    #[test]
    fn zero_length_row_before_a_row_at_the_same_instant() -> TestResult {
        // The open row comes first in the input; sorted by end, the zero-length row goes first: no overlap.
        let rows = [
            row("m", "XS", 5, None, true, None),
            row("m", "XS", 5, Some(5), false, Some(StartKind::Person)),
        ];
        let u = usage(&rows, t(0), t(10), &sizes()?, UsageRules::OPEN)?;
        assert_eq!(u["XS"].running_ms, 5_000);
        Ok(())
    }

    #[test]
    fn overlapping_rows_and_unknown_sizes() -> TestResult {
        let rows = [
            row("m", "XS", 0, Some(30), true, Some(StartKind::Person)),
            row("m", "XS", 20, Some(40), true, None),
        ];
        let err = usage(&rows, t(0), t(100), &sizes()?, UsageRules::OPEN)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.to_string(), "intervals of member m overlap");
        let open_then_more = [
            row("m", "XS", 0, None, true, Some(StartKind::Person)),
            row("m", "XS", 20, Some(40), true, None),
        ];
        assert!(usage(&open_then_more, t(0), t(100), &sizes()?, UsageRules::OPEN).is_err());
        let gone = usage(
            &[row("m", "old", 0, Some(10), true, None)],
            t(0),
            t(100),
            &sizes()?,
            UsageRules::OPEN,
        )?;
        assert_eq!(
            (
                gone["old"].billed_ms,
                gone["old"].cost,
                gone["old"].credits_milli
            ),
            (10_000, None, None)
        );
        Ok(())
    }
}
