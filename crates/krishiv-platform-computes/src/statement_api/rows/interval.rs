// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Writing interval values as Spark shows them.

use super::*;

const MICROS_PER_SECOND: i128 = 1_000_000;
const MICROS_PER_MINUTE: i128 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i128 = 60 * MICROS_PER_MINUTE;
const MICROS_PER_DAY: i128 = 24 * MICROS_PER_HOUR;

/// Microseconds as seconds, Java's `BigDecimal.valueOf(micros, 6).stripTrailingZeros().toPlainString()`.
fn seconds_text(micros: i128) -> String {
    let sign = if micros < 0 { "-" } else { "" };
    let abs = micros.unsigned_abs();
    let whole = abs / 1_000_000;
    let fraction = abs % 1_000_000;
    if fraction == 0 {
        format!("{sign}{whole}")
    } else {
        let digits = format!("{fraction:06}");
        format!("{sign}{whole}.{}", digits.trim_end_matches('0'))
    }
}

fn interval_text(value: &str, names: &[&str], (start, end): (usize, usize)) -> String {
    let name = |k: usize| names.get(k).copied().unwrap_or_default().to_uppercase();
    if start == end {
        format!("INTERVAL '{value}' {}", name(start))
    } else {
        format!("INTERVAL '{value}' {} TO {}", name(start), name(end))
    }
}

/// A year-month interval as Spark casts it to a string (`IntervalUtils.toYearMonthIntervalString`, ANSI style): a
/// single MONTH field is the signed month count, a single YEAR the years, YEAR TO MONTH `years-months`.
pub(super) fn year_month_text(months: i32, fields: (usize, usize)) -> String {
    let sign = if months < 0 { "-" } else { "" };
    let abs = i64::from(months).abs();
    let value = match fields {
        (1, 1) => months.to_string(),
        (0, 0) => format!("{sign}{}", abs / 12),
        _ => format!("{sign}{}-{}", abs / 12, abs % 12),
    };
    interval_text(&value, &YM, fields)
}

/// A day-time interval as Spark casts it to a string (`IntervalUtils.toDayTimeIntervalString`, ANSI style): the
/// first field unpadded for DAY and two digits for HOUR and MINUTE, then ` HH`, `:MM`, `:SS[.fraction]`, seconds
/// below ten with a leading zero. In `i128`, so `i64::MIN` needs no special case (it prints as Spark's does).
pub(super) fn day_time_text(micros: i64, fields: (usize, usize)) -> String {
    let (start, end) = fields;
    let mut rest = i128::from(micros).abs();
    let mut value = String::from(if micros < 0 { "-" } else { "" });
    let seconds = |rest: i128| {
        let lead = if rest < 10 * MICROS_PER_SECOND {
            "0"
        } else {
            ""
        };
        format!("{lead}{}", seconds_text(rest))
    };
    match start {
        0 => {
            value.push_str(&(rest / MICROS_PER_DAY).to_string());
            rest %= MICROS_PER_DAY;
        }
        1 => {
            value.push_str(&format!("{:02}", rest / MICROS_PER_HOUR));
            rest %= MICROS_PER_HOUR;
        }
        2 => {
            value.push_str(&format!("{:02}", rest / MICROS_PER_MINUTE));
            rest %= MICROS_PER_MINUTE;
        }
        _ => value.push_str(&seconds(rest)),
    }
    for field in start + 1..=end {
        match field {
            1 => {
                value.push_str(&format!(" {:02}", rest / MICROS_PER_HOUR));
                rest %= MICROS_PER_HOUR;
            }
            2 => {
                value.push_str(&format!(":{:02}", rest / MICROS_PER_MINUTE));
                rest %= MICROS_PER_MINUTE;
            }
            _ => {
                value.push(':');
                value.push_str(&seconds(rest));
            }
        }
    }
    interval_text(&value, &DT, fields)
}

/// A calendar interval as Spark casts it to a string (`CalendarInterval.toString`): each unit that is not zero
/// (`1 years 2 months 3 days 4 hours 5 minutes 6.5 seconds`), `0 seconds` when all are; nanoseconds below a
/// microsecond dropped, as Spark reads the Arrow value.
pub(super) fn calendar_text(v: IntervalMonthDayNano) -> String {
    let micros = i128::from(v.nanoseconds / 1000);
    if v.months == 0 && v.days == 0 && micros == 0 {
        return "0 seconds".to_owned();
    }
    let mut parts = Vec::new();
    let mut unit = |n: i128, name: &str| {
        if n != 0 {
            parts.push(format!("{n} {name}"));
        }
    };
    if v.months != 0 {
        unit(i128::from(v.months / 12), "years");
        unit(i128::from(v.months % 12), "months");
    }
    unit(i128::from(v.days), "days");
    let mut rest = micros;
    unit(rest / MICROS_PER_HOUR, "hours");
    rest %= MICROS_PER_HOUR;
    unit(rest / MICROS_PER_MINUTE, "minutes");
    rest %= MICROS_PER_MINUTE;
    if rest != 0 {
        parts.push(format!("{} seconds", seconds_text(rest)));
    }
    parts.join(" ")
}
