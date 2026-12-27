// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts and the forecast of a budget: each rule at its edge, then what must hold for any day sums.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use jiff::ToSpan;
use jiff::civil::{Date, date};
use krishiv_platform_cost::evaluate::{
    Alert, Budget, Crossing, Day, Evaluation, Expected, Forecast, Gap, TooEarly, evaluate, expected,
};
use proptest::prelude::*;

/// A budget of 1,000 with the default thresholds, metered since long ago.
struct Case {
    amount: u64,
    thresholds: Vec<u16>,
    known_from: Date,
    days: BTreeMap<Date, Day>,
    used: BTreeSet<Alert>,
    gaps: BTreeSet<Gap>,
    on: bool,
}

impl Case {
    fn new(days: &[(Date, u64)]) -> Self {
        Self {
            amount: 1_000,
            thresholds: vec![50, 80, 100],
            known_from: date(2026, 1, 1),
            days: days
                .iter()
                .map(|(day, spent)| (*day, all(*spent)))
                .collect(),
            used: BTreeSet::new(),
            gaps: BTreeSet::new(),
            on: true,
        }
    }

    fn at(&self, month: Date, today: Date) -> Evaluation {
        evaluate(
            &Budget {
                amount: NonZeroU64::new(self.amount).unwrap_or(NonZeroU64::MIN),
                thresholds: &self.thresholds,
                forecast: self.on,
                anomaly: self.on,
                known_from: self.known_from,
                days: &self.days,
                used: &self.used,
                gaps: &self.gaps,
            },
            month,
            today,
        )
    }

    fn today(&self, today: Date) -> Evaluation {
        self.at(today, today)
    }
}

fn all(spent: u64) -> Day {
    Day {
        spent,
        spent_final: 0,
    }
}

fn sent(alert: Alert) -> Crossing {
    Crossing { alert, send: true }
}

fn silent(alert: Alert) -> Crossing {
    Crossing { alert, send: false }
}

fn forecast(evaluation: &Evaluation) -> Option<Forecast> {
    evaluation.spending.and_then(|s| s.forecast)
}

/// The same amount on each of `count` days from `from`.
fn each(from: Date, count: i64, spent: u64) -> Vec<(Date, u64)> {
    (0..count).map(|n| (from + n.days(), spent)).collect()
}

const DEC_2: Date = date(2026, 12, 2);

#[test]
fn a_threshold_is_reached_at_its_percentage_and_not_below() {
    assert_eq!(Case::new(&[(DEC_2, 499)]).today(DEC_2).crossings, []);
    assert_eq!(
        Case::new(&[(DEC_2, 500)]).today(DEC_2).crossings,
        [sent(Alert::Threshold(50))]
    );
}

#[test]
fn of_several_thresholds_at_once_the_highest_sends() {
    let mut case = Case::new(&[(DEC_2, 1_200)]);
    case.thresholds = vec![100, 50, 80, 150];
    assert_eq!(
        case.today(DEC_2).crossings,
        [
            silent(Alert::Threshold(50)),
            silent(Alert::Threshold(80)),
            sent(Alert::Threshold(100)),
        ]
    );
}

#[test]
fn a_used_threshold_is_not_sent_again_and_silences_a_lower_new_one() {
    let mut case = Case::new(&[(DEC_2, 850)]);
    case.used = [Alert::Threshold(50), Alert::Threshold(80)].into();
    assert_eq!(case.today(DEC_2).crossings, []);
    case.thresholds.push(60);
    assert_eq!(case.today(DEC_2).crossings, [silent(Alert::Threshold(60))]);
}

/// The amount was raised after 80% was sent: 80 is no longer reached, so 60 says something new.
#[test]
fn a_new_threshold_sends_when_the_used_higher_one_is_no_longer_reached() {
    let mut case = Case::new(&[(DEC_2, 850)]);
    case.amount = 1_300;
    case.thresholds = vec![60, 80];
    case.used = [Alert::Threshold(80)].into();
    assert_eq!(case.today(DEC_2).crossings, [sent(Alert::Threshold(60))]);
}

#[test]
fn only_the_days_of_the_month_count() {
    let case = Case::new(&[
        (date(2026, 11, 30), 400),
        (date(2026, 12, 1), 7),
        (date(2027, 1, 1), 400),
    ]);
    assert_eq!(case.today(DEC_2).spending.map(|s| s.spent), Some(7));
}

#[test]
fn final_hours_are_counted_beside_all() {
    let mut case = Case::new(&[]);
    for (day, spent, spent_final) in [(1, 30, 30), (2, 20, 5)] {
        case.days
            .insert(date(2026, 12, day), Day { spent, spent_final });
    }
    let spending = case.today(DEC_2).spending;
    assert_eq!(spending.map(|s| (s.spent, s.spent_final)), Some((50, 35)));
}

/// The last hours of November are split in December.
#[test]
fn the_month_before_still_alerts_and_has_no_forecast() {
    let case = Case::new(&[(date(2026, 11, 30), 600)]);
    let after = case.at(date(2026, 11, 1), date(2026, 12, 5));
    assert_eq!(after.crossings, [sent(Alert::Threshold(50))]);
    assert_eq!(forecast(&after), None);
}

#[test]
fn a_forecast_starts_on_day_four() {
    let case = Case::new(&each(date(2026, 11, 20), 14, 10));
    assert_eq!(forecast(&case.today(date(2026, 12, 3))), None);
    // Three days of 10, and 27 days after the 4th at 10.
    assert_eq!(
        forecast(&case.today(date(2026, 12, 4))),
        Some(Forecast {
            spent: 300,
            reached_on: None
        })
    );
}

/// The amount is reached on the last day, and one unit more is not reached.
#[test]
fn a_forecast_alerts_when_it_reaches_the_amount() {
    let mut case = Case::new(&each(date(2026, 12, 1), 10, 10));
    case.thresholds = vec![100];
    case.amount = 300;
    let at = case.today(date(2026, 12, 11));
    assert_eq!(
        forecast(&at),
        Some(Forecast {
            spent: 300,
            reached_on: Some(date(2026, 12, 31))
        })
    );
    assert_eq!(at.crossings, [sent(Alert::Forecast)]);

    case.amount = 301;
    let below = case.today(date(2026, 12, 11));
    assert_eq!(forecast(&below).and_then(|f| f.reached_on), None);
    assert_eq!(below.crossings, []);

    case.amount = 300;
    case.used = [Alert::Forecast].into();
    assert_eq!(case.today(date(2026, 12, 11)).crossings, []);
    case.used.clear();
    case.on = false;
    assert_eq!(case.today(date(2026, 12, 11)).crossings, []);
}

/// What the forecast would say has already happened.
#[test]
fn no_forecast_alert_once_the_amount_is_spent() {
    let case = Case::new(&each(date(2026, 12, 1), 10, 100));
    let at = case.today(date(2026, 12, 11));
    assert_eq!(forecast(&at).and_then(|f| f.reached_on), None);
    assert_eq!(at.crossings.last(), Some(&sent(Alert::Threshold(100))));
}

/// One dear day does not make a pace, and a day without a row cost nothing.
#[test]
fn the_pace_is_the_median_of_the_last_seven_full_days() {
    let case = Case::new(&[
        (date(2026, 12, 6), 900),
        (date(2026, 12, 8), 4),
        (date(2026, 12, 9), 4),
        (date(2026, 12, 10), 4),
        (date(2026, 12, 11), 500),
    ]);
    // From the 4th to the 10th: 0, 0, 900, 0, 4, 4, 4, whose median is 4. Today's 500 is not in it.
    let at = forecast(&case.today(date(2026, 12, 11)));
    assert_eq!(at.map(|f| f.spent), Some(900 + 12 + 500 + 4 * 20));
}

#[test]
fn days_before_the_metering_are_not_taken_for_free_days() {
    let mut case = Case::new(&each(date(2026, 12, 8), 3, 10));
    case.known_from = date(2026, 12, 9);
    assert_eq!(forecast(&case.today(date(2026, 12, 11))), None);
    case.known_from = date(2026, 12, 8);
    assert_eq!(
        forecast(&case.today(date(2026, 12, 11))).map(|f| f.spent),
        Some(30 + 10 * 20)
    );
}

#[test]
fn what_is_expected_names_its_pace_and_the_days_it_is_of() {
    let case = Case::new(&each(date(2026, 12, 8), 3, 10));
    // Two free days, then three of 10: the days without usage count.
    assert_eq!(
        expected(&case.days, date(2026, 12, 6), 30, date(2026, 12, 11)),
        Ok(Expected {
            spent: 30 + 10 * 20,
            pace: 10,
            pace_days: 5,
            days_left: 20,
        })
    );
    // Four free days against three of 10.
    assert_eq!(
        expected(&case.days, date(2026, 1, 1), 30, date(2026, 12, 11)),
        Ok(Expected {
            spent: 30,
            pace: 0,
            pace_days: 7,
            days_left: 20,
        })
    );
}

#[test]
fn nothing_is_expected_on_day_three_or_of_two_known_days() {
    let case = Case::new(&each(date(2026, 11, 20), 30, 10));
    let on = |known_from, today| expected(&case.days, known_from, 0, today);
    let long_ago = date(2026, 1, 1);
    assert_eq!(
        on(long_ago, date(2026, 12, 3)),
        Err(TooEarly::MonthTooYoung)
    );
    assert!(on(long_ago, date(2026, 12, 4)).is_ok());
    assert_eq!(
        on(date(2026, 12, 9), date(2026, 12, 11)),
        Err(TooEarly::TooLittleHistory)
    );
    assert_eq!(
        on(date(2026, 12, 8), date(2026, 12, 11)).map(|e| e.pace_days),
        Ok(3)
    );
}

#[test]
fn the_last_day_of_a_month_expects_what_is_spent() {
    let case = Case::new(&each(date(2028, 2, 1), 29, 10));
    let at =
        |today| expected(&case.days, case.known_from, 290, today).map(|e| (e.days_left, e.spent));
    assert_eq!(at(date(2028, 2, 28)), Ok((1, 300)));
    assert_eq!(at(date(2028, 2, 29)), Ok((0, 290)));
}

#[test]
fn a_budget_forecasts_what_is_expected() {
    let case = Case::new(&each(date(2026, 11, 20), 30, 17));
    for day in 1..=31 {
        let today = date(2026, 12, day);
        let evaluation = case.today(today);
        let spent = evaluation.spending.map_or(0, |s| s.spent);
        assert_eq!(
            forecast(&evaluation).map(|f| f.spent),
            expected(&case.days, case.known_from, spent, today)
                .ok()
                .map(|e| e.spent),
            "on {today}"
        );
    }
}

/// Four Wednesdays of 10, 20, 30 and 90 have the median 25.
fn wednesdays(last: u64) -> Case {
    let day = date(2026, 12, 9);
    let mut case = Case::new(&[
        (day - 28.days(), 90),
        (day - 21.days(), 10),
        (day - 14.days(), 30),
        (day - 7.days(), 20),
        (day, last),
    ]);
    case.thresholds.clear();
    case
}

#[test]
fn a_day_above_twice_its_weekdays_median_is_unusual() {
    let (day, today) = (date(2026, 12, 9), date(2026, 12, 10));
    assert_eq!(wednesdays(50).today(today).crossings, []);
    let mut case = wednesdays(51);
    let unusual = [sent(Alert::Anomaly(day))];
    assert_eq!(case.today(today).crossings, unusual);
    // Its hours can still change on the second day after it, and not later.
    assert_eq!(case.today(date(2026, 12, 11)).crossings, unusual);
    assert_eq!(case.today(date(2026, 12, 12)).crossings, []);
    // A day that is not over is not looked at.
    assert_eq!(case.today(day).crossings, []);

    case.used = [Alert::Anomaly(day)].into();
    assert_eq!(case.today(today).crossings, []);
    case.used.clear();
    case.on = false;
    assert_eq!(case.today(today).crossings, []);
}

#[test]
fn a_small_day_a_short_history_and_a_free_weekday_are_not_unusual() {
    let today = date(2026, 12, 10);
    let mut small = wednesdays(60);
    small.amount = 6_000;
    assert_eq!(small.today(today).crossings, []);
    small.amount = 5_999;
    assert_eq!(small.today(today).crossings.len(), 1);

    let mut short = wednesdays(60);
    short.known_from = date(2026, 11, 12);
    assert_eq!(short.today(today).crossings, []);
    short.known_from = date(2026, 12, 10);
    assert_eq!(short.today(today).crossings, []);

    let mut free = wednesdays(60);
    free.days.retain(|day, _| *day == date(2026, 12, 9));
    assert_eq!(free.today(today).crossings, []);
}

/// On the 1st, yesterday belongs to the month before and is recorded there only.
#[test]
fn an_unusual_day_belongs_to_its_own_month() {
    let day = date(2026, 11, 30);
    let mut case = Case::new(&[(day, 100)]);
    for week in 1..=4 {
        case.days.insert(day - (7 * week).days(), all(10));
    }
    let today = date(2026, 12, 1);
    assert_eq!(case.today(today).crossings, []);
    assert_eq!(case.at(day, today).crossings, [sent(Alert::Anomaly(day))]);
}

#[test]
fn a_budget_that_cannot_be_worked_out_says_so_once_and_nothing_else() {
    for gap in [Gap::CostMissing, Gap::CoresMissing, Gap::JobNotMetered] {
        let mut case = Case::new(&[(DEC_2, 5_000)]);
        case.gaps = [gap].into();
        let at = case.today(DEC_2);
        assert_eq!(at.spending, None);
        assert_eq!(at.crossings, [sent(Alert::Incomplete)]);
        case.used = [Alert::Incomplete].into();
        assert_eq!(case.today(DEC_2).crossings, []);
    }
}

#[test]
fn the_largest_numbers_do_not_overflow() {
    let mut case = Case::new(&each(date(2026, 11, 1), 40, u64::MAX));
    case.amount = u64::MAX;
    case.thresholds = vec![u16::MAX, 100];
    let at = case.today(date(2026, 12, 10));
    assert_eq!(at.spending.map(|s| s.spent), Some(u64::MAX));
    assert_eq!(at.crossings, [sent(Alert::Threshold(100))]);
    // The first and the last day there is.
    case.known_from = Date::MIN;
    for edge in [Date::MIN, Date::MAX] {
        assert!(case.today(edge).spending.is_some());
    }
}

proptest! {
    /// Recording what comes up and asking again brings nothing new; at most one threshold sends; the alert on the
    /// forecast, its day and its amount agree.
    #[test]
    fn it_settles_and_agrees_with_itself(
        sums in prop::collection::vec(0_u64..200, 60),
        today in 0_i64..31,
        amount in 1_u64..4_000,
        thresholds in prop::collection::vec(1_u16..200, 1..5),
    ) {
        let first = date(2026, 12, 1);
        let today = first + today.days();
        let mut case = Case::new(&[]);
        case.days = (0_i64..).zip(&sums)
            .map(|(n, spent)| (first - 29.days() + n.days(), all(*spent)))
            .filter(|(day, _)| *day <= today)
            .collect();
        case.amount = amount;
        case.thresholds = thresholds;
        let at = case.today(today);
        let Some(spending) = at.spending else {
            return Err(TestCaseError::fail("no spending"));
        };

        let thresholds_sent = at.crossings.iter()
            .filter(|c| c.send && matches!(c.alert, Alert::Threshold(_)))
            .count();
        prop_assert!(thresholds_sent <= 1);

        let alerted = at.crossings.contains(&sent(Alert::Forecast));
        let reaches = spending.forecast.is_some_and(|f| f.spent >= amount) && spending.spent < amount;
        prop_assert_eq!(alerted, reaches);
        let day = spending.forecast.and_then(|f| f.reached_on);
        prop_assert_eq!(day.is_some(), reaches);
        prop_assert!(day.is_none_or(|d| d > today && d <= date(2026, 12, 31)));

        case.used = at.crossings.iter().map(|c| c.alert).collect();
        prop_assert_eq!(case.today(today).crossings, vec![]);
    }
}
