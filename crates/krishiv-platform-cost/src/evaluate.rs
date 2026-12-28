// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a budget's day sums say: its alerts and its forecast. Pure: no clock, no database, integers only, so every
//! replica gets the same answer from the same rows.
//!
//! **Amounts** are whole numbers in one unit that the caller chooses for the budget: core-microseconds, or the
//! smallest unit of the operator's currency. This module only compares and adds them.
//!
//! **One month at a time, in UTC.** The last hours of a month are split after it has ended, so the caller asks for
//! the month before too while it has hours that can still change. A month that is over has no forecast.
//!
//! **An alert is used up for its month** ([`Budget::used`]): it is never taken back and never sent again, also
//! when the spending falls and rises again. The caller records each [`Crossing`] and its event in one transaction,
//! under the unique key (budget, month, alert), so two replicas send one event.
//!
//! **A budget that cannot be worked out** ([`Budget::gaps`]) has no amounts here: part of a sum would look like the
//! whole. It says so once a month, since a silent budget looks like a healthy one.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use jiff::civil::Date;

/// The days whose median is the pace of a forecast.
const PACE_DAYS: i32 = 7;
/// The fewest of them that make a pace, and the day of the month before which there is no forecast.
const PACE_FEWEST: usize = 3;
const FORECAST_FROM: i8 = 4;
/// The weeks that say what a weekday usually costs.
const USUAL_WEEKS: i32 = 4;
/// A day is looked at for an anomaly while its sum can still change: its hours are final 48 hours after they end.
const ANOMALY_DAYS: i32 = 2;

/// One thing a budget says at most once a month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Alert {
    /// The spending reached this percentage of the amount.
    Threshold(u16),
    /// At the present pace the amount is reached before the month ends.
    Forecast,
    /// This day cost more than twice what its weekday usually does.
    Anomaly(Date),
    /// The budget cannot be worked out.
    Incomplete,
}

/// An alert that came up now and was not recorded before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossing {
    /// What came up.
    pub alert: Alert,
    /// Whether it sends an event. A threshold below another one that is reached is only recorded.
    pub send: bool,
}

/// Why a budget cannot be worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Gap {
    /// A budget in money met a size without a rate.
    CostMissing,
    /// An interval has no core count and its size is no longer in the list.
    CoresMissing,
    /// The job has tasks that are not metered.
    JobNotMetered,
}

/// What a day cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Day {
    /// All its hours, those that can still change too.
    pub spent: u64,
    /// Its final hours, a part of `spent`.
    pub spent_final: u64,
}

/// A budget and what is known of its scope.
#[derive(Debug, Clone, Copy)]
pub struct Budget<'a> {
    /// The amount for a month.
    pub amount: NonZeroU64,
    /// The percentages that alert, in any order.
    pub thresholds: &'a [u16],
    /// Whether it alerts on its forecast.
    pub forecast: bool,
    /// Whether it alerts on an unusual day.
    pub anomaly: bool,
    /// The first day that was metered from its start. A day from here on that is not in `days` cost nothing; of a
    /// day before it nothing is known.
    pub known_from: Date,
    /// The days of the month, and the five weeks before its last looked-at day for the paces.
    pub days: &'a BTreeMap<Date, Day>,
    /// The alerts already recorded for the month.
    pub used: &'a BTreeSet<Alert>,
    /// Why it cannot be worked out; empty for a budget that can.
    pub gaps: &'a BTreeSet<Gap>,
}

/// Where the month will end at the present pace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forecast {
    /// The spending at the end of the month.
    pub spent: u64,
    /// The day on which the amount is reached, `None` when it is not reached this month or already is.
    pub reached_on: Option<Date>,
}

/// What a month will have cost at its end, for a budget and for the usage page alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    /// The spending so far and the pace for each day that is left.
    pub spent: u64,
    /// What a day costs: the median of the last full days.
    pub pace: u64,
    /// How many days that median is of, at most 7.
    pub pace_days: usize,
    /// The days after today.
    pub days_left: u64,
}

/// Why nothing can be expected yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooEarly {
    /// The month has not reached its fourth day.
    MonthTooYoung,
    /// Fewer than three of the last seven full days are known.
    TooLittleHistory,
}

/// What the month cost so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spending {
    /// All hours, those that can still change too. The thresholds look at this, so an alert is not two days late.
    pub spent: u64,
    /// The final hours.
    pub spent_final: u64,
    /// `None` early in the month, after its end, and while too few days are known.
    pub forecast: Option<Forecast>,
}

/// The answer for one month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    /// `None` for a budget that cannot be worked out.
    pub spending: Option<Spending>,
    /// The alerts to record, those that send an event among them.
    pub crossings: Vec<Crossing>,
}

/// Evaluates the month that `month` is a day of, as of `today`. Both are days in UTC.
#[must_use]
pub fn evaluate(budget: &Budget<'_>, month: Date, today: Date) -> Evaluation {
    let mut crossings = Vec::new();
    if !budget.gaps.is_empty() {
        come_up(budget, Alert::Incomplete, true, &mut crossings);
        return Evaluation {
            spending: None,
            crossings,
        };
    }
    let (first, last) = (month.first_of_month(), month.last_of_month());
    let (mut spent, mut spent_final) = (0_u64, 0_u64);
    for day in budget.days.range(first..=last).map(|(_, day)| day) {
        spent = spent.saturating_add(day.spent);
        spent_final = spent_final.saturating_add(day.spent_final);
    }

    thresholds(budget, spent, &mut crossings);
    let forecast = forecast(budget, spent, first, last, today);
    if budget.forecast && forecast.is_some_and(|f| f.reached_on.is_some()) {
        come_up(budget, Alert::Forecast, true, &mut crossings);
    }
    if budget.anomaly {
        for back in (1..=ANOMALY_DAYS).rev() {
            if let Some(day) = days_before(today, back)
                && (first..=last).contains(&day)
                && unusual(budget, day)
            {
                come_up(budget, Alert::Anomaly(day), true, &mut crossings);
            }
        }
    }
    Evaluation {
        spending: Some(Spending {
            spent,
            spent_final,
            forecast,
        }),
        crossings,
    }
}

/// Adds an alert unless the month has had it.
fn come_up(budget: &Budget<'_>, alert: Alert, send: bool, crossings: &mut Vec<Crossing>) {
    if !budget.used.contains(&alert) {
        crossings.push(Crossing { alert, send });
    }
}

/// Of the thresholds that are reached only the highest sends. When that one was sent before, a lower one that was
/// added since is recorded and stays silent: what it would say is already known.
fn thresholds(budget: &Budget<'_>, spent: u64, crossings: &mut Vec<Crossing>) {
    let amount = u128::from(budget.amount.get());
    let reached: BTreeSet<u16> = budget
        .thresholds
        .iter()
        .copied()
        .filter(|percent| u128::from(spent) * 100 >= amount * u128::from(*percent))
        .collect();
    let highest = reached.last().copied();
    for percent in reached {
        let send = Some(percent) == highest;
        come_up(budget, Alert::Threshold(percent), send, crossings);
    }
}

/// What the month of `today` will have cost at its end, when it cost `spent` so far. `known_from` and `days` are
/// those of a [`Budget`].
///
/// The spending so far and the pace for each day after today. Today's own rest is left out, so the answer is at most
/// one day's pace low and never counts an hour twice.
///
/// # Errors
///
/// [`TooEarly`] while the month is too young or too few days are known.
pub fn expected(
    days: &BTreeMap<Date, Day>,
    known_from: Date,
    spent: u64,
    today: Date,
) -> Result<Expected, TooEarly> {
    if today.day() < FORECAST_FROM {
        return Err(TooEarly::MonthTooYoung);
    }
    let mut paces: Vec<u64> = (1..=PACE_DAYS)
        .filter_map(|back| known(days, known_from, days_before(today, back)?))
        .collect();
    if paces.len() < PACE_FEWEST {
        return Err(TooEarly::TooLittleHistory);
    }
    let (low, high) = middle(&mut paces).ok_or(TooEarly::TooLittleHistory)?;
    let pace = low.midpoint(high);
    let days_left = u64::try_from(today.days_in_month() - today.day()).unwrap_or(0);
    Ok(Expected {
        spent: spent.saturating_add(pace.saturating_mul(days_left)),
        pace,
        pace_days: paces.len(),
        days_left,
    })
}

/// What is [`expected`] of the month from `first` to `last`, and the day on which it reaches the amount. `None` for
/// a month that `today` is not in.
fn forecast(
    budget: &Budget<'_>,
    spent: u64,
    first: Date,
    last: Date,
    today: Date,
) -> Option<Forecast> {
    if !(first..=last).contains(&today) {
        return None;
    }
    let expected = expected(budget.days, budget.known_from, spent, today).ok()?;
    let reached_on = budget
        .amount
        .get()
        .checked_sub(spent)
        .filter(|missing| *missing > 0 && expected.pace > 0)
        .map(|missing| missing.div_ceil(expected.pace))
        .filter(|days| *days <= expected.days_left)
        .and_then(|days| days_before(today, -i32::try_from(days).ok()?));
    Some(Forecast {
        spent: expected.spent,
        reached_on,
    })
}

/// Whether a day cost more than twice the median of its weekday over the four weeks before it, and more than 1% of
/// the amount. Never when one of those weeks is not known, and never when their median is 0: a team that has just
/// started would hear of every day.
fn unusual(budget: &Budget<'_>, day: Date) -> bool {
    let Some(spent) = known(budget.days, budget.known_from, day) else {
        return false;
    };
    let usual: Option<Vec<u64>> = (1..=USUAL_WEEKS)
        .map(|week| known(budget.days, budget.known_from, days_before(day, week * 7)?))
        .collect();
    let Some((low, high)) = usual.and_then(|mut usual| middle(&mut usual)) else {
        return false;
    };
    // Twice the median of an even count is the sum of its two middle values, exactly.
    let twice = u128::from(low) + u128::from(high);
    let spent = u128::from(spent);
    twice > 0 && spent > twice && spent * 100 > u128::from(budget.amount.get())
}

/// What a day cost; `None` for a day before the metering.
fn known(days: &BTreeMap<Date, Day>, known_from: Date, day: Date) -> Option<u64> {
    (day >= known_from).then(|| days.get(&day).map_or(0, |d| d.spent))
}

/// The two middle values, the same one twice for an odd count.
fn middle(values: &mut [u64]) -> Option<(u64, u64)> {
    values.sort_unstable();
    let high = values.len() / 2;
    let low = values.len().checked_sub(1)? / 2;
    Some((*values.get(low)?, *values.get(high)?))
}

/// The day `back` days before `day`, or after it for a negative count.
fn days_before(day: Date, back: i32) -> Option<Date> {
    day.checked_sub(jiff::Span::new().try_days(back).ok()?).ok()
}
