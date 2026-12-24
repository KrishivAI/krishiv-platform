// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The steps of a backfill: a time range cut into equal steps in a time zone.

use jiff::tz::{TimeZone, TimeZoneDatabase};
use jiff::{SignedDuration, Span, Timestamp};

/// The most steps one backfill has.
pub(crate) const MAX_STEPS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Days,
    Hours,
    Minutes,
}

/// A step's length: `<n>d`, `<n>h` or `<n>m`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    count: u32,
    unit: Unit,
}

impl Step {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let unit = match text.chars().last()? {
            'd' => Unit::Days,
            'h' => Unit::Hours,
            'm' => Unit::Minutes,
            _ => return None,
        };
        let number = &text[..text.len() - 1];
        if number.len() > 6 || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let count: u32 = number.parse().ok()?;
        (count > 0).then_some(Self { count, unit })
    }

    /// The boundary `i` steps after `start`: counted from `start` each time, so a day lost or gained to a clock change
    /// does not move the boundaries after it.
    fn boundary(self, start: Timestamp, zone: &TimeZone, i: u32) -> Option<Timestamp> {
        let steps = i64::from(i) * i64::from(self.count);
        match self.unit {
            Unit::Days => {
                let span = Span::new().try_days(steps).ok()?;
                Some(
                    start
                        .to_zoned(zone.clone())
                        .checked_add(span)
                        .ok()?
                        .timestamp(),
                )
            }
            Unit::Hours => start
                .checked_add(SignedDuration::from_secs(steps.checked_mul(3600)?))
                .ok(),
            Unit::Minutes => start
                .checked_add(SignedDuration::from_secs(steps.checked_mul(60)?))
                .ok(),
        }
    }
}

pub(crate) fn zone(name: &str) -> Option<TimeZone> {
    TimeZoneDatabase::bundled().get(name).ok()
}

/// Why a range cannot be cut into steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TooMany {
    /// Over [`MAX_STEPS`]; `count` is exact but for a change of the zone's offset.
    Steps { count: i64 },
}

/// The boundaries of the steps of `[start, end)`: step `i` is `[b[i], b[i + 1])`. The last one ends at `end`.
pub(crate) fn boundaries(
    start: Timestamp,
    end: Timestamp,
    step: Step,
    zone: &TimeZone,
) -> Result<Vec<Timestamp>, TooMany> {
    let mut bounds = vec![start];
    for i in 1u32.. {
        if bounds.last().is_some_and(|last| *last >= end) {
            break;
        }
        if bounds.len() > MAX_STEPS {
            let length = step
                .boundary(start, zone, 1)
                .map_or(1, |first| (first.as_second() - start.as_second()).max(1));
            let span = end.as_second() - start.as_second();
            return Err(TooMany::Steps {
                count: span / length + i64::from(span % length > 0),
            });
        }
        let next = step
            .boundary(start, zone, i)
            .map_or(end, |next| next.min(end));
        bounds.push(next);
    }
    Ok(bounds)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a failed unwrap fails the test")]

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn a_step_is_a_count_and_a_unit() {
        assert!(Step::parse("1d").is_some());
        assert!(Step::parse("15m").is_some());
        for bad in ["", "d", "0d", "-1h", "1s", "1.5h", "1000000000d", "é"] {
            assert_eq!(Step::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn day_steps_keep_the_wall_time_over_a_clock_change() {
        let zone = zone("Europe/Berlin").unwrap();
        // Clocks go forward on 2026-03-29: that day is 23 hours long.
        let got = boundaries(
            at("2026-03-27T23:00:00Z"),
            at("2026-03-30T22:00:00Z"),
            Step::parse("1d").unwrap(),
            &zone,
        )
        .unwrap();
        let want = [
            "2026-03-27T23:00:00Z",
            "2026-03-28T23:00:00Z",
            "2026-03-29T22:00:00Z",
            "2026-03-30T22:00:00Z",
        ];
        assert_eq!(got, want.map(at));
    }

    #[test]
    fn the_last_step_ends_at_the_end_and_the_count_is_limited() {
        let zone = zone("UTC").unwrap();
        let start = at("2026-01-01T00:00:00Z");
        let got = boundaries(
            start,
            at("2026-01-01T02:30:00Z"),
            Step::parse("1h").unwrap(),
            &zone,
        );
        assert_eq!(got.unwrap().len(), 4);
        let minute = Step::parse("1m").unwrap();
        let fits = at("2026-01-07T22:40:00Z");
        assert_eq!(
            boundaries(start, fits, minute, &zone).unwrap().len(),
            MAX_STEPS + 1
        );
        let over = at("2026-01-07T22:41:00Z");
        assert_eq!(
            boundaries(start, over, minute, &zone),
            Err(TooMany::Steps {
                count: (MAX_STEPS + 1) as i64
            })
        );
    }
}
