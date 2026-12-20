// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one cron evaluator: the Trigger loop and the
//! fires list both ask it, so no client evaluates cron and the two never disagree.
//!
//! Five fields (minute, hour, day of month, month, day of week), or six with the seconds first. A field is `*`, a
//! value, a range `a-b`, a step `*/n`, `a/n` or `a-b/n`, or a comma list of these; months and days of the week also
//! take their three-letter English names, and Sunday is 0 or 7. When both day fields are restricted (neither starts
//! with `*`) a day matches either of them, as in every Unix cron; otherwise it must match both.
//!
//! The zone is an IANA name from the database built into the binary, so every copy computes the same fires whatever
//! its image has installed. Daylight saving: a local time in a gap fires once, at the first valid instant after it
//! ([`Dst::GapMoved`]); a local time in an overlap fires once, at its first reading ([`Dst::OverlapFirst`]).

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{AmbiguousOffset, TimeZone, TimeZoneDatabase};
use jiff::{Span, Timestamp};
use serde::Serialize;

/// The longest search for a matching day. 29 February on a given weekday can be 40 years away (2088 to 2128, past
/// the year 2100, which has none); a schedule with no match in this span never fires.
const SEARCH_YEARS: i16 = 41;

/// The local times one schedule matches: one bit per value of each field.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fields {
    seconds: u64,
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// Both day fields are restricted: a day matches either.
    either_day: bool,
}

/// A parsed schedule in its zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    fields: Fields,
    zone: TimeZone,
}

/// How a fire met a daylight-saving change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dst {
    /// No change at this fire.
    None,
    /// The asked local time did not exist; the fire is the first valid instant after the gap.
    GapMoved,
    /// The asked local time existed twice; the fire is the first.
    OverlapFirst,
}

/// One fire of a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fire {
    /// The instant (UTC); a run's `fire_time`.
    pub at: Timestamp,
    /// How it met a daylight-saving change.
    pub dst: Dst,
    /// The local time the schedule asked for and the zone skipped; only with [`Dst::GapMoved`].
    pub asked: Option<DateTime>,
}

/// Why a schedule is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    /// The expression has neither five nor six fields.
    #[error("a cron expression has five fields, or six with the seconds first")]
    FieldCount,
    /// A field is not valid; `field` is its 0-based position.
    #[error("field {} of the cron expression is not valid: {reason}", .field + 1)]
    Field {
        /// The field's position.
        field: usize,
        /// What is wrong.
        reason: &'static str,
    },
    /// Every field is valid but no date matches, as 30 February.
    #[error("no date matches the cron expression, so it would never fire")]
    NeverFires,
    /// The zone is not an IANA name this build knows.
    #[error("unknown time zone")]
    Zone,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// What one field accepts.
struct Kind {
    min: u32,
    max: u32,
    /// Names of the values, from `min` up.
    names: &'static [&'static str],
}

const fn numbers(min: u32, max: u32) -> Kind {
    Kind {
        min,
        max,
        names: &[],
    }
}

impl Kind {
    fn value(&self, text: &str) -> Result<u32, &'static str> {
        if let Some((_, v)) = self
            .names
            .iter()
            .zip(self.min..)
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
        {
            return Ok(v);
        }
        // `parse` alone would also take a leading `+`.
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err("not a number");
        }
        text.parse()
            .ok()
            .filter(|v| (self.min..=self.max).contains(v))
            .ok_or("out of range")
    }

    /// The field's values, one bit each.
    fn parse(&self, text: &str) -> Result<u64, &'static str> {
        let mut bits = 0;
        for part in text.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(step)),
                None => (part, None),
            };
            let (from, to) = if range == "*" {
                (self.min, self.max)
            } else if let Some((from, to)) = range.split_once('-') {
                (self.value(from)?, self.value(to)?)
            } else {
                let from = self.value(range)?;
                (from, if step.is_some() { self.max } else { from })
            };
            if from > to {
                return Err("the range ends before it starts");
            }
            let step = match step {
                None => 1,
                Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => n
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("the step is out of range")?,
                Some(_) => return Err("the step is not a number"),
            };
            for v in (from..=to).step_by(step) {
                bits |= 1 << v;
            }
        }
        Ok(bits)
    }
}

/// The smallest value of `bits` that is at least `from`.
fn at_least(bits: u64, from: i8) -> Option<i8> {
    let from = u32::try_from(from).ok()?;
    let left = bits.checked_shr(from)?;
    if left == 0 {
        return None;
    }
    i8::try_from(from + left.trailing_zeros()).ok()
}

fn has(bits: u64, value: i8) -> bool {
    u32::try_from(value).is_ok_and(|v| bits.checked_shr(v).is_some_and(|b| b & 1 == 1))
}

impl Fields {
    fn parse(expression: &str) -> Result<Self, CronError> {
        let texts: Vec<&str> = expression.split_ascii_whitespace().collect();
        let (seconds, five, shift) = match *texts.as_slice() {
            [m, h, d, mo, w] => ("0", [m, h, d, mo, w], 0),
            [s, m, h, d, mo, w] => (s, [m, h, d, mo, w], 1),
            _ => return Err(CronError::FieldCount),
        };
        let field = |kind: Kind, text: &str, field: usize| {
            kind.parse(text)
                .map_err(|reason| CronError::Field { field, reason })
        };
        let [minutes, hours, days, months, weekdays] = five;
        let months_kind = Kind {
            min: 1,
            max: 12,
            names: &MONTHS,
        };
        let weekdays_kind = Kind {
            min: 0,
            max: 7,
            names: &WEEKDAYS,
        };
        let fields = Self {
            seconds: field(numbers(0, 59), seconds, 0)?,
            minutes: field(numbers(0, 59), minutes, shift)?,
            hours: field(numbers(0, 23), hours, shift + 1)?,
            days: field(numbers(1, 31), days, shift + 2)?,
            months: field(months_kind, months, shift + 3)?,
            weekdays: {
                let bits = field(weekdays_kind, weekdays, shift + 4)?;
                // 7 is Sunday too.
                (bits | (bits >> 7)) & 0x7f
            },
            either_day: !days.starts_with('*') && !weekdays.starts_with('*'),
        };
        // 2000 is a leap year and starts a full 400-year calendar cycle.
        fields
            .next_day(Date::constant(2000, 1, 1))
            .map(|_| fields)
            .ok_or(CronError::NeverFires)
    }

    fn day_matches(&self, date: Date) -> bool {
        let day = has(self.days, date.day());
        let weekday = has(self.weekdays, date.weekday().to_sunday_zero_offset());
        has(self.months, date.month())
            && if self.either_day {
                day || weekday
            } else {
                day && weekday
            }
    }

    /// The first matching day, `from` included.
    fn next_day(&self, from: Date) -> Option<Date> {
        let last = from.saturating_add(Span::new().years(SEARCH_YEARS));
        let mut date = from;
        while date <= last {
            if self.day_matches(date) {
                return Some(date);
            }
            date = if has(self.months, date.month()) {
                date.tomorrow().ok()?
            } else {
                date.last_of_month().tomorrow().ok()?
            };
        }
        None
    }

    /// The first matching time of a day that is at least `from`.
    fn next_time(&self, from: Time) -> Option<Time> {
        let first_minute = at_least(self.minutes, 0)?;
        let first_second = at_least(self.seconds, 0)?;
        let hour = at_least(self.hours, from.hour())?;
        if hour == from.hour() {
            if let Some(minute) = at_least(self.minutes, from.minute()) {
                if minute > from.minute() {
                    return Time::new(hour, minute, first_second, 0).ok();
                }
                if let Some(second) = at_least(self.seconds, from.second()) {
                    return Time::new(hour, minute, second, 0).ok();
                }
                if let Some(minute) = at_least(self.minutes, minute + 1) {
                    return Time::new(hour, minute, first_second, 0).ok();
                }
            }
            let hour = at_least(self.hours, hour + 1)?;
            return Time::new(hour, first_minute, first_second, 0).ok();
        }
        Time::new(hour, first_minute, first_second, 0).ok()
    }

    /// The first matching local time that is at least `from` (a whole second).
    fn next_local(&self, from: DateTime) -> Option<DateTime> {
        if self.day_matches(from.date())
            && let Some(time) = self.next_time(from.time())
        {
            return Some(from.date().to_datetime(time));
        }
        let day = self.next_day(from.date().tomorrow().ok()?)?;
        Some(day.to_datetime(self.next_time(Time::midnight())?))
    }

    fn matches(&self, at: DateTime) -> bool {
        at.subsec_nanosecond() == 0 && self.next_local(at) == Some(at)
    }
}

impl Schedule {
    /// Parses an expression in a zone.
    ///
    /// # Errors
    /// Every [`CronError`]: a wrong number of fields, a field that is not valid, a date that never comes, or a zone
    /// this build does not know.
    pub fn parse(expression: &str, time_zone: &str) -> Result<Self, CronError> {
        Ok(Self {
            fields: Fields::parse(expression)?,
            // The built-in database only: two copies on hosts with different zone files fire at the same instants,
            // and no file is read in an async request.
            zone: TimeZoneDatabase::bundled()
                .get(time_zone)
                .map_err(|_| CronError::Zone)?,
        })
    }

    /// The first fire strictly after `after`; `None` only at the end of the calendar.
    #[must_use]
    pub fn next_after(&self, after: Timestamp) -> Option<Fire> {
        // A later local time never has an earlier fire, so no local time up to `after`'s own can fire after it. The
        // reverse does not hold: `after` may lie in the second reading of an overlap, and the local times that
        // follow it there fired at their first one. The loop passes over them.
        let mut local = self
            .zone
            .to_datetime(after)
            .with()
            .subsec_nanosecond(0)
            .build()
            .ok()?;
        loop {
            let second_later = local.checked_add(Span::new().seconds(1)).ok()?;
            local = self.fields.next_local(second_later)?;
            let fire = self.fire_at(local)?;
            if fire.at > after {
                return Some(fire);
            }
        }
    }

    /// The fire of a matching local time.
    fn fire_at(&self, local: DateTime) -> Option<Fire> {
        let ambiguous = self.zone.to_ambiguous_timestamp(local);
        let (at, dst, asked) = match ambiguous.offset() {
            AmbiguousOffset::Unambiguous { offset } => {
                (offset.to_timestamp(local).ok()?, Dst::None, None)
            }
            AmbiguousOffset::Fold { before, .. } => {
                (before.to_timestamp(local).ok()?, Dst::OverlapFirst, None)
            }
            AmbiguousOffset::Gap { after, .. } => {
                // Read with the later offset, a time in the gap lies before the change, and the change is the next.
                let before_gap = after.to_timestamp(local).ok()?;
                let end = self.zone.following(before_gap).next()?.timestamp();
                // A schedule that asks for the gap's end itself (`*/5`) has its usual fire there, not a moved one.
                if self.fields.matches(self.zone.to_datetime(end)) {
                    (end, Dst::None, None)
                } else {
                    (end, Dst::GapMoved, Some(local))
                }
            }
        };
        Some(Fire { at, dst, asked })
    }

    /// An instant as the zone's local time with its offset then (RFC 3339), so the two readings of an overlap
    /// differ.
    #[must_use]
    pub fn local_text(&self, at: Timestamp) -> String {
        at.to_zoned(self.zone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Result<T = (), E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

    /// The first `n` fires after `after`, in UTC.
    fn fires(expression: &str, zone: &str, after: &str, n: usize) -> Result<Vec<(String, Dst)>> {
        let schedule = Schedule::parse(expression, zone)?;
        let mut at: Timestamp = after.parse()?;
        let mut all = Vec::new();
        while all.len() < n {
            let fire = schedule.next_after(at).ok_or("no fire")?;
            at = fire.at;
            all.push((at.to_string(), fire.dst));
        }
        Ok(all)
    }

    fn check(expression: &str, zone: &str, after: &str, want: &[(&str, Dst)]) -> Result {
        let got = fires(expression, zone, after, want.len())?;
        let want: Vec<_> = want
            .iter()
            .map(|(at, dst)| ((*at).to_owned(), *dst))
            .collect();
        assert_eq!(got, want, "{expression} in {zone} after {after}");
        Ok(())
    }

    #[test]
    fn a_daily_fire_moves_with_daylight_saving_in_five_zones() -> Result {
        // Berlin, 2027-03-28: 02:00 does not exist. 2026-10-25: it exists twice.
        check(
            "0 2 * * *",
            "Europe/Berlin",
            "2027-03-27T12:00:00Z",
            &[
                ("2027-03-28T01:00:00Z", Dst::GapMoved),
                ("2027-03-29T00:00:00Z", Dst::None),
            ],
        )?;
        check(
            "0 2 * * *",
            "Europe/Berlin",
            "2026-10-24T12:00:00Z",
            &[
                ("2026-10-25T00:00:00Z", Dst::OverlapFirst),
                ("2026-10-26T01:00:00Z", Dst::None),
            ],
        )?;
        // New York, 2026-03-08: 02:30 moves to 03:00, not to 03:30. 2026-11-01: 01:30 exists twice.
        check(
            "30 2 * * *",
            "America/New_York",
            "2026-03-07T12:00:00Z",
            &[
                ("2026-03-08T07:00:00Z", Dst::GapMoved),
                ("2026-03-09T06:30:00Z", Dst::None),
            ],
        )?;
        check(
            "30 1 * * *",
            "America/New_York",
            "2026-10-31T12:00:00Z",
            &[
                ("2026-11-01T05:30:00Z", Dst::OverlapFirst),
                ("2026-11-02T06:30:00Z", Dst::None),
            ],
        )?;
        // Lord Howe changes by half an hour (2026-10-04, 02:00 to 02:30).
        check(
            "15 2 * * *",
            "Australia/Lord_Howe",
            "2026-10-03T12:00:00Z",
            &[
                ("2026-10-03T15:30:00Z", Dst::GapMoved),
                ("2026-10-04T15:15:00Z", Dst::None),
            ],
        )?;
        // Apia had no 2011-12-30 at all.
        check(
            "0 12 30 12 *",
            "Pacific/Apia",
            "2011-12-01T00:00:00Z",
            &[("2011-12-30T10:00:00Z", Dst::GapMoved)],
        )?;
        // Kolkata has no daylight saving.
        check(
            "0 9 * * 1-5",
            "Asia/Kolkata",
            "2026-12-11T04:00:00Z",
            &[("2026-12-14T03:30:00Z", Dst::None)],
        )
    }

    #[test]
    fn several_times_in_one_gap_or_overlap_fire_once_each() -> Result {
        // 02:00, 02:20 and 02:40 all move to 03:00, which the schedule asks for anyway: one usual fire.
        check(
            "*/20 * * * *",
            "Europe/Berlin",
            "2027-03-28T00:40:00Z",
            &[
                ("2027-03-28T01:00:00Z", Dst::None),
                ("2027-03-28T01:20:00Z", Dst::None),
            ],
        )?;
        // Two times in the gap and none at its end: one moved fire.
        check(
            "20,40 2 * * *",
            "Europe/Berlin",
            "2027-03-27T12:00:00Z",
            &[
                ("2027-03-28T01:00:00Z", Dst::GapMoved),
                ("2027-03-29T00:20:00Z", Dst::None),
            ],
        )?;
        // The second reading of 02:00 to 03:00 has no fires, also when the search starts inside it.
        let after_overlap = ("2026-10-25T02:00:00Z", Dst::None);
        check(
            "*/30 * * * *",
            "Europe/Berlin",
            "2026-10-25T00:00:00Z",
            &[("2026-10-25T00:30:00Z", Dst::OverlapFirst), after_overlap],
        )?;
        check(
            "*/30 * * * *",
            "Europe/Berlin",
            "2026-10-25T01:10:00Z",
            &[after_overlap],
        )
    }

    #[test]
    fn fields_take_lists_ranges_steps_names_and_seconds() -> Result {
        let from = "2026-12-12T10:07:30.5Z"; // a Saturday
        let one = |expression, want| check(expression, "UTC", from, &[(want, Dst::None)]);
        one("* * * * *", "2026-12-12T10:08:00Z")?;
        one("5,10-12 * * * *", "2026-12-12T10:10:00Z")?;
        one("3/20 * * * *", "2026-12-12T10:23:00Z")?;
        one("0-30/15 9 * * *", "2026-12-13T09:00:00Z")?;
        one("0 0 * * 7", "2026-12-13T00:00:00Z")?;
        one("0 0 * * 0", "2026-12-13T00:00:00Z")?;
        one("0 0 * * Mon-Fri", "2026-12-14T00:00:00Z")?;
        one("0 0 1 JAN,jul *", "2027-01-01T00:00:00Z")?;
        one("*/10 * * * * *", "2026-12-12T10:07:40Z")?;
        one("5 7 10 * * *", "2026-12-13T10:07:05Z")?;
        // Minute and hour roll over together.
        one("7 10,23 * * *", "2026-12-12T23:07:00Z")?;
        one("59 59 23 31 12 *", "2026-12-31T23:59:59Z")
    }

    #[test]
    fn two_restricted_day_fields_match_either_day() -> Result {
        let after = "2026-12-12T00:00:00Z"; // a Saturday
        check(
            "0 0 15 * 1",
            "UTC",
            after,
            &[
                ("2026-12-14T00:00:00Z", Dst::None),
                ("2026-12-15T00:00:00Z", Dst::None),
                ("2026-12-21T00:00:00Z", Dst::None),
            ],
        )?;
        // A field that starts with `*` restricts: odd days that are Mondays.
        check(
            "0 0 */2 * 1",
            "UTC",
            after,
            &[("2026-12-21T00:00:00Z", Dst::None)],
        )
    }

    #[test]
    fn rare_dates_are_found_and_dates_that_never_come_are_refused() -> Result {
        check(
            "0 0 29 2 *",
            "UTC",
            "2096-03-01T00:00:00Z",
            &[("2104-02-29T00:00:00Z", Dst::None)],
        )?;
        // 29 February on a Sunday, across 2100: the longest wait there is.
        check(
            "0 0 29 2 */7",
            "UTC",
            "2088-03-01T00:00:00Z",
            &[("2128-02-29T00:00:00Z", Dst::None)],
        )?;
        for never in ["0 0 30 2 *", "0 0 31 4,6,9,11 *"] {
            assert_eq!(Schedule::parse(never, "UTC"), Err(CronError::NeverFires));
        }
        // Either day field may match, so the Mondays of February fire.
        assert!(Schedule::parse("0 0 30 2 1", "UTC").is_ok());
        Ok(())
    }

    #[test]
    fn bad_fields_and_zones_are_refused() {
        for (expression, field, reason) in [
            ("61 * * * *", 0, "out of range"),
            ("* 24 * * *", 1, "out of range"),
            ("* * 0 * *", 2, "out of range"),
            ("* * * 13 *", 3, "out of range"),
            ("* * * * 8", 4, "out of range"),
            ("* * * * * 8", 5, "out of range"),
            ("99999999999 * * * *", 0, "out of range"),
            ("1, * * * *", 0, "not a number"),
            ("+5 * * * *", 0, "not a number"),
            ("-5 * * * *", 0, "not a number"),
            ("* * * mon *", 3, "not a number"),
            ("30-10 * * * *", 0, "the range ends before it starts"),
            ("*/0 * * * *", 0, "the step is out of range"),
            ("*/x * * * *", 0, "the step is not a number"),
        ] {
            assert_eq!(
                Schedule::parse(expression, "UTC"),
                Err(CronError::Field { field, reason }),
                "{expression}"
            );
        }
        for expression in ["", "* * * *", "* * * * * * *", "@daily"] {
            assert_eq!(
                Schedule::parse(expression, "UTC"),
                Err(CronError::FieldCount)
            );
        }
        assert_eq!(
            Schedule::parse("* * * * *", "Mars/Olympus"),
            Err(CronError::Zone)
        );
    }
}
