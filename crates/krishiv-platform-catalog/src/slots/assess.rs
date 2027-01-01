// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alert lines of a slot. A burst of writes between two checks can pass every line, so the bound on the source
//! (`max_slot_wal_keep_size`) is the protection, and these are the warning.

use std::time::Duration;

use jiff::Timestamp;

/// How often a slot is checked.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);

/// How far back the checks of a slot count, from the newest one with an answer: ten checks at [`CHECK_EVERY`]. It is a
/// time, so extra checks do not shorten it. Checks without an answer after that one do not push it out, so a long
/// outage keeps what was last seen.
pub const KEPT_FOR: Duration = Duration::from_mins(10);

/// This many checks in a row without an answer, and the slot counts as not seen.
const UNREAD_CHECKS: usize = 3;

/// The same without any check at all (no monitor runs): three intervals, and half of one for a late check.
const UNREAD_FOR: Duration = Duration::from_secs(210);

/// How long a slot may have no reader while its pipeline should run.
const INACTIVE_FOR: Duration = Duration::from_mins(5);

const WARNING_LEFT: Duration = Duration::from_hours(2);
const CRITICAL_LEFT: Duration = Duration::from_mins(30);
const WARNING_PERCENT: u128 = 50;
const CRITICAL_PERCENT: u128 = 25;

/// The lines of a source that sets no bound, in the unit Postgres calls GB.
const WARNING_RETAINED: u64 = 10 << 30;
const CRITICAL_RETAINED: u64 = 40 << 30;

/// `pg_replication_slots.wal_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalStatus {
    /// The retained log is within `max_wal_size`.
    Reserved,
    /// Past `max_wal_size`, and still kept.
    Extended,
    /// No longer kept: the next checkpoint may remove it.
    Unreserved,
    /// Removed. The slot cannot be read any more.
    Lost,
}

/// What the source said of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// A reader is connected to the slot.
    pub active: bool,
    /// The state of the log the slot needs; none (NULL at the source) while the slot keeps no log yet.
    pub wal_status: Option<WalStatus>,
    /// The source says that the slot cannot be used any more, for any reason (`invalidation_reason`, from version 17;
    /// false before).
    pub invalidated: bool,
    /// The bytes that can still be written before the slot is lost. The source gives none without a bound, and none
    /// for a lost slot; it can be negative just before the loss.
    pub safe_wal_size: Option<i64>,
    /// The bytes of log the source may keep for a slot; none when it sets no bound.
    pub bound: Option<u64>,
    /// The bytes of log kept for the slot: from its `restart_lsn` to the write position, zero without the first.
    pub retained: u64,
    /// The source's write position (`pg_current_wal_lsn()`), as a byte count.
    pub written: u64,
}

/// What came of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The source answered, and has the slot.
    Read(Reading),
    /// The source answered, and has no such slot.
    Gone,
    /// No answer: not reachable from the monitor, refused, or too slow. It says nothing about the slot.
    Unread,
}

/// One check of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Check {
    /// When it was made.
    pub at: Timestamp,
    /// What came of it.
    pub outcome: Outcome,
}

/// What the platform itself knows of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    /// Since when the slot is checked.
    pub watched_since: Timestamp,
    /// Since when a pipeline of ours should be reading it; none while that is paused or stopped, and for a slot
    /// that another program reads.
    pub wanted_since: Option<Timestamp>,
}

/// How urgent an alert is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Someone should look today.
    Warning,
    /// Someone should look now.
    Critical,
}

/// Something wrong with a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    /// The slot is gone, or its log is. Changes are missing until a new copy is made.
    Lost,
    /// The source is close to its bound, after which the slot is lost.
    RoomLeft {
        /// How close.
        severity: Severity,
        /// The bytes left; zero when there are none.
        bytes: u64,
        /// The time left at the present write rate; none when nothing is written or the rate is not known.
        time: Option<Duration>,
    },
    /// The source sets no bound, and keeps much for the slot: its disk can fill.
    Unbounded {
        /// How much is too much.
        severity: Severity,
        /// The bytes kept.
        retained: u64,
    },
    /// Nobody reads the slot, though its pipeline should.
    Inactive {
        /// Since then at least: the first of the kept checks that saw no reader, or when the pipeline should have
        /// started. A longer idle time is not known here, as [`KEPT_FOR`] bounds how far back this looks.
        since: Timestamp,
    },
    /// We cannot see this slot. The other alerts then speak of the last time it was seen.
    Unseen {
        /// When it was last seen; none when it never was.
        last: Option<Timestamp>,
    },
}

impl Alert {
    /// How urgent it is.
    #[must_use]
    pub const fn severity(self) -> Severity {
        match self {
            Self::Lost => Severity::Critical,
            Self::RoomLeft { severity, .. } | Self::Unbounded { severity, .. } => severity,
            Self::Inactive { .. } | Self::Unseen { .. } => Severity::Warning,
        }
    }
}

/// What the last checks of a slot mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    /// What is wrong.
    pub alerts: Vec<Alert>,
    /// The bytes the source writes in a second, where the checks tell.
    pub write_rate: Option<u64>,
    /// The newest check got an answer.
    pub current: bool,
}

impl Assessment {
    /// Nothing is wrong, and the newest check says so. A slot we have not just seen is never healthy.
    #[must_use]
    pub const fn healthy(&self) -> bool {
        self.current && self.alerts.is_empty()
    }
}

/// What `checks` (oldest first) mean at `now`. The caller passes at least those of the [`KEPT_FOR`] up to
/// the newest one with an answer, and the first three after it: more of those change nothing.
#[must_use]
pub fn assess(slot: &Slot, checks: &[Check], now: Timestamp) -> Assessment {
    let (checks, unread) = last(checks);
    let seen = checks.last();
    let write_rate = write_rate(checks);
    let mut alerts = Vec::new();
    match seen.map(|check| check.outcome) {
        Some(Outcome::Gone) => alerts.push(Alert::Lost),
        Some(Outcome::Read(reading))
            if reading.invalidated || reading.wal_status == Some(WalStatus::Lost) =>
        {
            alerts.push(Alert::Lost);
        }
        Some(Outcome::Read(reading)) => {
            alerts.extend(room(&reading, write_rate));
            alerts.extend(inactive(slot, checks, now));
        }
        Some(Outcome::Unread) | None => {}
    }
    let last = seen.map(|check| check.at);
    if unread >= UNREAD_CHECKS || since(last.unwrap_or(slot.watched_since), now) >= UNREAD_FOR {
        alerts.push(Alert::Unseen { last });
    }
    Assessment {
        alerts,
        write_rate,
        current: unread == 0 && seen.is_some(),
    }
}

/// The bytes the source writes in a second, on average over the [`KEPT_FOR`] of `checks` (oldest first) up to the
/// newest answer. None with fewer than two answers. A write position that goes back is another server (a failover, a restore):
/// the rate starts again there.
#[must_use]
pub fn write_rate(checks: &[Check]) -> Option<u64> {
    let mut first: Option<(Timestamp, u64)> = None;
    let mut newest: Option<(Timestamp, u64)> = None;
    for check in last(checks).0 {
        let Outcome::Read(reading) = check.outcome else {
            continue;
        };
        let point = (check.at, reading.written);
        if first.is_none() || newest.is_some_and(|(_, written)| reading.written < written) {
            first = Some(point);
        }
        newest = Some(point);
    }
    let ((from, start), (to, end)) = (first?, newest?);
    end.checked_sub(start)?
        .checked_div(since(from, to).as_secs())
}

/// The checks of the [`KEPT_FOR`] up to the newest one with an answer, and how many without one came after it.
fn last(checks: &[Check]) -> (&[Check], usize) {
    let end = checks
        .iter()
        .rposition(|check| !matches!(check.outcome, Outcome::Unread))
        .map_or(0, |newest| newest + 1);
    let (seen, unread) = checks.split_at(end);
    let start = seen.last().map_or(0, |newest| {
        seen.partition_point(|check| since(check.at, newest.at) >= KEPT_FOR)
    });
    (&seen[start..], unread.len())
}

/// The time from `from` to `to`; zero when `to` is earlier.
fn since(from: Timestamp, to: Timestamp) -> Duration {
    Duration::try_from(to.duration_since(from)).unwrap_or_default()
}

/// The room alert of a slot that still has its log.
fn room(reading: &Reading, write_rate: Option<u64>) -> Option<Alert> {
    let Some(bound) = reading.bound else {
        let severity = match reading.retained {
            kept if kept > CRITICAL_RETAINED => Severity::Critical,
            kept if kept > WARNING_RETAINED => Severity::Warning,
            _ => return None,
        };
        return Some(Alert::Unbounded {
            severity,
            retained: reading.retained,
        });
    };
    let bytes = reading.safe_wal_size.map_or_else(
        || bound.saturating_sub(reading.retained),
        |left| u64::try_from(left).unwrap_or(0),
    );
    let time = write_rate
        .and_then(|rate| bytes.checked_div(rate))
        .map(Duration::from_secs);
    let under = |percent: u128, line: Duration| {
        bytes == 0
            || u128::from(bytes) * 100 < u128::from(bound) * percent
            || time.is_some_and(|time| time < line)
    };
    let ending = reading.wal_status == Some(WalStatus::Unreserved);
    let severity = if ending || under(CRITICAL_PERCENT, CRITICAL_LEFT) {
        Severity::Critical
    } else if under(WARNING_PERCENT, WARNING_LEFT) {
        Severity::Warning
    } else {
        return None;
    };
    Some(Alert::RoomLeft {
        severity,
        bytes,
        time,
    })
}

/// The alert of a slot without a reader. A check without an answer neither starts nor ends that time, and it counts
/// from the moment the pipeline should run, so a resumed one has its five minutes.
fn inactive(slot: &Slot, checks: &[Check], now: Timestamp) -> Option<Alert> {
    let wanted = slot.wanted_since?;
    let mut idle_from = None;
    let mut idle_to = None;
    for check in checks.iter().rev() {
        match check.outcome {
            Outcome::Read(reading) if !reading.active => {
                idle_from = Some(check.at);
                idle_to = idle_to.or(idle_from);
            }
            Outcome::Unread => {}
            Outcome::Read(_) | Outcome::Gone => break,
        }
    }
    let from = idle_from?.max(wanted);
    // Up to the last check that saw it idle: what happened after that is not known.
    let to = idle_to?.min(now);
    (since(from, to) >= INACTIVE_FOR).then_some(Alert::Inactive { since: from })
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "test code: a failed expectation is the failure"
    )]

    use super::*;

    const GIB: u64 = 1 << 30;
    const START: i64 = 1_800_000_000;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(START + minutes * 60).expect("a valid time")
    }

    fn slot() -> Slot {
        Slot {
            watched_since: at(0),
            wanted_since: Some(at(0)),
        }
    }

    /// An active slot with a bound of 100 GiB, all of it left, on a source that writes nothing.
    fn reading() -> Reading {
        Reading {
            active: true,
            wal_status: Some(WalStatus::Reserved),
            invalidated: false,
            safe_wal_size: Some(100 << 30),
            bound: Some(100 * GIB),
            retained: 0,
            written: 500 * GIB,
        }
    }

    fn read(minute: i64, reading: Reading) -> Check {
        Check {
            at: at(minute),
            outcome: Outcome::Read(reading),
        }
    }

    fn check(minute: i64, outcome: Outcome) -> Check {
        Check {
            at: at(minute),
            outcome,
        }
    }

    fn alerts(checks: &[Check]) -> Vec<Alert> {
        assess(&slot(), checks, checks.last().expect("a check").at).alerts
    }

    fn room_of(reading: Reading) -> Option<Severity> {
        alerts(&[read(0, reading)])
            .first()
            .map(|alert| alert.severity())
    }

    #[test]
    fn a_read_slot_with_room_is_healthy() {
        let found = assess(&slot(), &[read(0, reading())], at(0));
        assert_eq!(found.alerts, []);
        assert!(found.healthy());
    }

    #[test]
    fn room_warns_under_half_and_is_critical_under_a_quarter() {
        let left = |bytes: i64| {
            room_of(Reading {
                safe_wal_size: Some(bytes),
                ..reading()
            })
        };
        assert_eq!(left(50 << 30), None);
        assert_eq!(left((50 << 30) - 1), Some(Severity::Warning));
        assert_eq!(left(25 << 30), Some(Severity::Warning));
        assert_eq!(left((25 << 30) - 1), Some(Severity::Critical));
        assert_eq!(left(-1), Some(Severity::Critical));
    }

    #[test]
    fn room_counts_what_is_kept_when_the_source_gives_no_figure() {
        let kept = |retained| {
            room_of(Reading {
                safe_wal_size: None,
                retained,
                ..reading()
            })
        };
        assert_eq!(kept(50 * GIB), None);
        assert_eq!(kept(60 * GIB), Some(Severity::Warning));
        assert_eq!(kept(200 * GIB), Some(Severity::Critical));
    }

    #[test]
    fn a_log_that_is_not_kept_any_more_is_critical_and_one_not_yet_kept_is_fine() {
        let of = |wal_status| {
            room_of(Reading {
                wal_status,
                ..reading()
            })
        };
        assert_eq!(of(Some(WalStatus::Unreserved)), Some(Severity::Critical));
        assert_eq!(of(Some(WalStatus::Extended)), None);
        assert_eq!(of(None), None);
    }

    #[test]
    fn room_counts_the_time_left_at_the_present_rate() {
        // 1 GiB a minute; the bound is far, so only the time can raise the alert.
        let after = |left: i64| {
            let of = |written| Reading {
                bound: Some(150 * GIB),
                safe_wal_size: Some(left << 30),
                written,
                ..reading()
            };
            alerts(&[read(0, of(0)), read(1, of(GIB))])
        };
        assert_eq!(after(130), []);
        let warned = after(119);
        assert!(
            matches!(warned[..], [Alert::RoomLeft { severity: Severity::Warning, time: Some(time), .. }]
                if time < WARNING_LEFT && time > Duration::from_mins(118)),
            "{warned:?}"
        );
        let mut small = reading();
        small.bound = Some(30 * GIB);
        small.safe_wal_size = Some(29 << 30);
        let mut later = small;
        later.written += GIB;
        assert_eq!(
            alerts(&[read(0, small), read(1, later)])[0].severity(),
            Severity::Critical
        );
    }

    #[test]
    fn a_source_without_a_bound_warns_over_ten_and_is_critical_over_forty() {
        let kept = |retained| {
            room_of(Reading {
                safe_wal_size: None,
                bound: None,
                retained,
                ..reading()
            })
        };
        assert_eq!(kept(10 * GIB), None);
        assert_eq!(kept(10 * GIB + 1), Some(Severity::Warning));
        assert_eq!(kept(40 * GIB), Some(Severity::Warning));
        assert_eq!(kept(40 * GIB + 1), Some(Severity::Critical));
    }

    #[test]
    fn a_gone_or_lost_slot_is_critical_at_once_and_says_nothing_else() {
        let lost = Reading {
            active: false,
            wal_status: Some(WalStatus::Lost),
            safe_wal_size: None,
            ..reading()
        };
        // Invalidated for another reason than its log.
        let invalidated = Reading {
            wal_status: None,
            invalidated: true,
            ..lost
        };
        for outcome in [
            Outcome::Gone,
            Outcome::Read(lost),
            Outcome::Read(invalidated),
        ] {
            let found = alerts(&[read(0, reading()), check(1, outcome)]);
            assert_eq!(found, [Alert::Lost]);
            assert_eq!(found[0].severity(), Severity::Critical);
        }
    }

    #[test]
    fn three_unread_checks_are_an_alert_and_none_is_ever_healthy() {
        let mut checks = vec![read(0, reading())];
        for minute in 1..=2 {
            checks.push(check(minute, Outcome::Unread));
            let found = assess(&slot(), &checks, at(minute));
            assert_eq!(found.alerts, []);
            assert!(!found.healthy());
        }
        checks.push(check(3, Outcome::Unread));
        assert_eq!(alerts(&checks), [Alert::Unseen { last: Some(at(0)) }]);
        checks.push(read(4, reading()));
        assert!(assess(&slot(), &checks, at(4)).healthy());
    }

    #[test]
    fn an_unseen_slot_keeps_the_alert_it_had() {
        let low = Reading {
            safe_wal_size: Some(GIB.cast_signed()),
            ..reading()
        };
        let unread = |minute| check(minute, Outcome::Unread);
        let found = alerts(&[read(0, low), unread(1), unread(2), unread(3)]);
        assert!(
            matches!(
                found[..],
                [
                    Alert::RoomLeft {
                        severity: Severity::Critical,
                        ..
                    },
                    Alert::Unseen { .. }
                ]
            ),
            "{found:?}"
        );
    }

    #[test]
    fn a_long_outage_keeps_the_alert_and_the_time_last_seen() {
        let low = Reading {
            safe_wal_size: Some(GIB.cast_signed()),
            ..reading()
        };
        for (outcome, critical) in [
            (Outcome::Read(low), "room left"),
            (Outcome::Gone, "slot gone"),
        ] {
            let mut checks = vec![check(0, outcome)];
            checks.extend((1..=60).map(|minute| check(minute, Outcome::Unread)));
            let found = alerts(&checks);
            assert_eq!(found.len(), 2, "{critical}: {found:?}");
            assert_eq!(found[0].severity(), Severity::Critical, "{critical}");
            assert_eq!(found[1], Alert::Unseen { last: Some(at(0)) }, "{critical}");
        }
        // A slot that never answered has nothing to keep.
        let never: Vec<Check> = (0..=60)
            .map(|minute| check(minute, Outcome::Unread))
            .collect();
        assert_eq!(alerts(&never), [Alert::Unseen { last: None }]);
    }

    #[test]
    fn a_monitor_that_stopped_is_an_alert_too() {
        let checks = [read(0, reading())];
        assert_eq!(assess(&slot(), &checks, at(3)).alerts, []);
        assert_eq!(
            assess(&slot(), &checks, at(4)).alerts,
            [Alert::Unseen { last: Some(at(0)) }]
        );
        assert_eq!(assess(&slot(), &[], at(3)).alerts, []);
        assert!(!assess(&slot(), &[], at(0)).healthy());
        assert_eq!(
            assess(&slot(), &[], at(4)).alerts,
            [Alert::Unseen { last: None }]
        );
    }

    #[test]
    fn a_slot_nobody_reads_warns_after_five_minutes() {
        let idle = Reading {
            active: false,
            ..reading()
        };
        let mut checks: Vec<Check> = (0..5).map(|minute| read(minute, idle)).collect();
        assert_eq!(alerts(&checks), []);
        checks.push(read(5, idle));
        assert_eq!(alerts(&checks), [Alert::Inactive { since: at(0) }]);

        let paused = Slot {
            wanted_since: None,
            ..slot()
        };
        assert_eq!(assess(&paused, &checks, at(5)).alerts, []);
        let resumed = Slot {
            wanted_since: Some(at(3)),
            ..slot()
        };
        assert_eq!(assess(&resumed, &checks, at(5)).alerts, []);

        // An unread check does not end the time; a reader does.
        checks[2].outcome = Outcome::Unread;
        assert_eq!(alerts(&checks), [Alert::Inactive { since: at(0) }]);
        checks[2].outcome = Outcome::Read(reading());
        assert_eq!(alerts(&checks), []);
    }

    #[test]
    fn extra_checks_do_not_hide_a_slot_nobody_reads() {
        let idle = Outcome::Read(Reading {
            active: false,
            ..reading()
        });
        // Every ten seconds, for five minutes.
        let checks: Vec<Check> = (0..=30)
            .map(|step| Check {
                at: Timestamp::from_second(START + step * 10).expect("a valid time"),
                outcome: idle,
            })
            .collect();
        assert_eq!(alerts(&checks), [Alert::Inactive { since: at(0) }]);
    }

    #[test]
    fn the_write_rate_covers_the_last_ten_minutes() {
        let written = |minute: i64, written| {
            read(
                minute,
                Reading {
                    written,
                    ..reading()
                },
            )
        };
        assert_eq!(write_rate(&[]), None);
        assert_eq!(write_rate(&[written(0, 0)]), None);
        assert_eq!(write_rate(&[written(0, 0), written(0, 9)]), None);
        assert_eq!(write_rate(&[written(0, 0), written(1, 6_000)]), Some(100));
        assert_eq!(
            write_rate(&[written(0, 0), check(1, Outcome::Unread), written(2, 12_000)]),
            Some(100)
        );
        // A burst before the last ten minutes no longer counts.
        let mut checks = vec![written(0, 0)];
        checks.extend((1..=10).map(|minute| written(minute, 1_000_000)));
        assert_eq!(write_rate(&checks), Some(0));
    }

    #[test]
    fn the_write_rate_starts_again_on_another_server() {
        let of = |minute: i64, written| {
            read(
                minute,
                Reading {
                    written,
                    ..reading()
                },
            )
        };
        assert_eq!(write_rate(&[of(0, 900_000), of(1, 1_000)]), None);
        assert_eq!(
            write_rate(&[of(0, 900_000), of(1, 1_000), of(2, 7_000)]),
            Some(100)
        );
    }
}
