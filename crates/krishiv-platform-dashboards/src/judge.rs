// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What one evaluation of an alert means: the result's rows against the condition ([`read`]), and the state and event
//! that follow from it ([`Standing::after`]). Both are pure: no clock, no store.
//!
//! **A number is a double.** A 64-bit integer past 2^53 and most decimals are rounded, so a threshold close to such a
//! value can compare wrongly; a query can compare exactly by itself and use `any_rows`.

use serde_json::Value;

use crate::alert::{Alert, Condition, OnNoData, Operator, Reduce};

/// The first page of a statement's result.
#[derive(Clone, Copy, Debug)]
pub struct Rows<'a> {
    /// The column names.
    pub columns: &'a [String],
    /// The cells, as the statements API gives them: a number, or text for a 64-bit integer or a decimal.
    pub rows: &'a [Vec<Value>],
    /// The result has no other page.
    pub whole: bool,
}

/// What the rows say about the condition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Finding {
    /// It holds.
    Holds {
        /// The number compared; none for `any_rows`.
        observed: Option<f64>,
    },
    /// It does not.
    Not {
        /// The number compared; none for `any_rows`.
        observed: Option<f64>,
    },
    /// No number to compare: no row, only `NULL`s, or `NaN`, which compares with nothing.
    NoData,
}

/// Why the rows cannot be judged. No message holds a value of the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unreadable {
    /// The condition's column is not in the result.
    #[error("the result does not have the condition's column")]
    NoColumn,
    /// A value that counts is no number.
    #[error("the condition's column holds a value that is not a number")]
    NotNumeric,
    /// A number made of all rows, of a result with more than one page.
    #[error("the result is too large to make one number of all its rows")]
    TooLarge,
}

impl Unreadable {
    /// The evaluation's error class.
    #[must_use]
    pub fn class(self) -> &'static str {
        match self {
            Self::NoColumn => "KRISHIV_ALERT_COLUMN_NOT_FOUND",
            Self::NotNumeric => "KRISHIV_ALERT_COLUMN_NOT_NUMERIC",
            Self::TooLarge => "KRISHIV_ALERT_RESULT_TOO_LARGE",
        }
    }
}

/// Reads the rows against the condition.
///
/// # Errors
/// [`Unreadable`] when no number can be made of them.
pub fn read(condition: &Condition, result: Rows<'_>) -> Result<Finding, Unreadable> {
    let (column, reduce, operator, threshold) = match condition {
        Condition::AnyRows {} if result.rows.is_empty() => {
            return Ok(Finding::Not { observed: None });
        }
        Condition::AnyRows {} => return Ok(Finding::Holds { observed: None }),
        Condition::Threshold {
            column,
            reduce,
            operator,
            threshold,
        } => (column, *reduce, *operator, *threshold),
    };
    let at = result
        .columns
        .iter()
        .position(|name| name == column)
        .ok_or(Unreadable::NoColumn)?;
    if !result.whole && reduce != Reduce::First {
        return Err(Unreadable::TooLarge);
    }
    let cells = result.rows.iter().map(|row| row.get(at));
    let observed = if reduce == Reduce::First {
        match cells.into_iter().next() {
            Some(cell) => number(cell)?,
            None => None,
        }
    } else {
        let mut values = Vec::new();
        for cell in cells {
            values.extend(number(cell)?);
        }
        reduced(reduce, &values)
    };
    Ok(match observed.filter(|n| !n.is_nan()) {
        None => Finding::NoData,
        Some(n) if compares(n, operator, threshold) => Finding::Holds { observed: Some(n) },
        Some(n) => Finding::Not { observed: Some(n) },
    })
}

/// A cell's number; none for `NULL`.
fn number(cell: Option<&Value>) -> Result<Option<f64>, Unreadable> {
    match cell {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or(Unreadable::NotNumeric),
        Some(Value::String(text)) => text.parse().map(Some).map_err(|_| Unreadable::NotNumeric),
        Some(_) => Err(Unreadable::NotNumeric),
    }
}

/// One number of the values; none when there are none. A `NaN` among them makes the number `NaN`.
fn reduced(reduce: Reduce, values: &[f64]) -> Option<f64> {
    let first = *values.first()?;
    if values.iter().any(|v| v.is_nan()) {
        return Some(f64::NAN);
    }
    Some(match reduce {
        Reduce::First => first,
        Reduce::Min => values.iter().copied().fold(first, f64::min),
        Reduce::Max => values.iter().copied().fold(first, f64::max),
        Reduce::Sum => sum_over(values, 1.0),
        #[expect(
            clippy::cast_precision_loss,
            reason = "one page has at most 10,000 rows"
        )]
        Reduce::Avg => sum_over(values, values.len() as f64),
    })
}

/// The sum of the values divided by `by`; infinite only when that number is, not when the sum passes the largest
/// `f64` on the way.
fn sum_over(values: &[f64], by: f64) -> f64 {
    let sum = values.iter().sum::<f64>();
    if sum.is_finite() || values.iter().any(|v| !v.is_finite()) {
        return sum / by;
    }
    // A power of two, so the scaling itself rounds nothing.
    #[expect(
        clippy::cast_precision_loss,
        reason = "one page has at most 10,000 rows"
    )]
    let scale = 2.0 * values.len().next_power_of_two() as f64;
    values.iter().map(|v| v / scale).sum::<f64>() / by * scale
}

#[expect(clippy::float_cmp, reason = "the person asked for an exact comparison")]
fn compares(value: f64, operator: Operator, threshold: f64) -> bool {
    match operator {
        Operator::Gt => value > threshold,
        Operator::Gte => value >= threshold,
        Operator::Lt => value < threshold,
        Operator::Lte => value <= threshold,
        Operator::Eq => value == threshold,
        Operator::Ne => value != threshold,
    }
}

/// An alert's state, as `alert_states.state` has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not evaluated since it was made, turned on or given another condition.
    Pending,
    /// The condition does not hold, or not for long enough yet.
    Ok,
    /// It holds.
    Triggered,
    /// Nothing to compare.
    NoData,
    /// The evaluation failed.
    Error,
}

impl State {
    /// The column's word.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ok => "ok",
            Self::Triggered => "triggered",
            Self::NoData => "no_data",
            Self::Error => "error",
        }
    }

    /// The state of a column's word.
    #[must_use]
    pub fn of_word(word: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Ok,
            Self::Triggered,
            Self::NoData,
            Self::Error,
        ]
        .into_iter()
        .find(|state| state.word() == word)
    }
}

/// Where an alert stands. Times are microseconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The state.
    pub state: State,
    /// Since when the state is this one.
    pub state_since: i64,
    /// Since when the condition holds.
    pub holds_since: Option<i64>,
    /// It triggered, and no evaluation has seen the condition end. The condition's event is open for as long.
    pub firing: bool,
}

impl Standing {
    /// Where the alert stands after an evaluation at `now`. The event opens when `firing` turns true and closes
    /// when it turns false: an error or missing data never closes one, because neither says that the problem ended.
    #[must_use]
    pub fn after(self, alert: &Alert, found: Result<Finding, Unreadable>, now: i64) -> Self {
        let Ok(finding) = found else {
            return self.failed(now);
        };
        let holds = match (finding, alert.on_no_data) {
            (Finding::Holds { .. }, _) | (Finding::NoData, OnNoData::Triggered) => true,
            (Finding::Not { .. }, _) | (Finding::NoData, OnNoData::Ok) => false,
            (Finding::NoData, OnNoData::NoData) => {
                return Self {
                    holds_since: None,
                    ..self.to(State::NoData, now)
                };
            }
        };
        if !holds {
            return Self {
                holds_since: None,
                firing: false,
                ..self.to(State::Ok, now)
            };
        }
        let since = self.holds_since.unwrap_or(now);
        let long_enough =
            now.saturating_sub(since) >= i64::from(alert.for_seconds).saturating_mul(1_000_000);
        let triggered = self.firing || long_enough;
        let state = if triggered {
            State::Triggered
        } else {
            State::Ok
        };
        Self {
            holds_since: Some(since),
            firing: triggered,
            ..self.to(state, now)
        }
    }

    /// Where the alert stands after an evaluation that failed at `now`: an error says nothing about the condition.
    #[must_use]
    pub fn failed(self, now: i64) -> Self {
        self.to(State::Error, now)
    }

    fn to(self, state: State, now: i64) -> Self {
        Self {
            state,
            state_since: if state == self.state {
                self.state_since
            } else {
                now
            },
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn threshold(reduce: Reduce, operator: Operator, threshold: f64) -> Condition {
        Condition::Threshold {
            column: "n".into(),
            reduce,
            operator,
            threshold,
        }
    }

    fn judge(condition: &Condition, cells: &[Value], whole: bool) -> Result<Finding, Unreadable> {
        let columns = ["other".to_owned(), "n".to_owned()];
        let rows: Vec<Vec<Value>> = cells.iter().map(|c| vec![json!("x"), c.clone()]).collect();
        read(
            condition,
            Rows {
                columns: &columns,
                rows: &rows,
                whole,
            },
        )
    }

    /// The finding of a condition that no test value fulfils: it carries what the cells reduce to.
    fn reduced(reduce: Reduce, cells: &[Value]) -> Result<Finding, Unreadable> {
        judge(&threshold(reduce, Operator::Gt, 1e300), cells, true)
    }

    fn not(observed: f64) -> Result<Finding, Unreadable> {
        Ok(Finding::Not {
            observed: Some(observed),
        })
    }

    #[test]
    fn one_number_is_made_of_the_column() {
        // A 64-bit integer and a decimal arrive as text; `NULL` is left out.
        let cells = [json!("4"), json!(null), json!(1.5), json!("-2.5")];
        assert_eq!(reduced(Reduce::First, &cells), not(4.0));
        assert_eq!(reduced(Reduce::Min, &cells), not(-2.5));
        assert_eq!(reduced(Reduce::Max, &cells), not(4.0));
        assert_eq!(reduced(Reduce::Sum, &cells), not(3.0));
        assert_eq!(reduced(Reduce::Avg, &cells), not(1.0));
    }

    #[test]
    fn every_operator_has_the_threshold_on_the_right() {
        for (operator, held) in [
            (Operator::Gt, [false, false, true]),
            (Operator::Gte, [false, true, true]),
            (Operator::Lt, [true, false, false]),
            (Operator::Lte, [true, true, false]),
            (Operator::Eq, [false, true, false]),
            (Operator::Ne, [true, false, true]),
        ] {
            for (value, held) in [1, 2, 3].into_iter().zip(held) {
                let found = judge(
                    &threshold(Reduce::First, operator, 2.0),
                    &[json!(value)],
                    true,
                );
                let holds = matches!(found, Ok(Finding::Holds { .. }));
                assert_eq!(holds, held, "{value} {operator:?} 2");
            }
        }
    }

    #[test]
    fn a_sum_that_overflows_on_the_way_is_still_the_number() {
        let big = [json!(1e308), json!(1e308)];
        let over =
            |reduce, cells: &[Value]| judge(&threshold(reduce, Operator::Gt, 1.5e308), cells, true);
        assert_eq!(over(Reduce::Avg, &big), not(1e308));
        let back = [json!(1e308), json!(1e308), json!(-1e308)];
        assert_eq!(over(Reduce::Sum, &back), not(1e308));
        // This one is out of range itself.
        let below = threshold(Reduce::Sum, Operator::Lt, 1.5e308);
        assert_eq!(judge(&below, &big, true), not(f64::INFINITY));
    }

    #[test]
    fn nothing_to_compare_is_no_data() {
        for reduce in [
            Reduce::First,
            Reduce::Min,
            Reduce::Max,
            Reduce::Sum,
            Reduce::Avg,
        ] {
            for cells in [vec![], vec![json!(null)], vec![json!("NaN"), json!(1)]] {
                let found = judge(&threshold(reduce, Operator::Ne, 0.0), &cells, true);
                assert_eq!(found, Ok(Finding::NoData), "{reduce:?} {cells:?}");
            }
        }
    }

    #[test]
    fn any_rows_needs_no_number() {
        let any = Condition::AnyRows {};
        assert_eq!(judge(&any, &[], true), Ok(Finding::Not { observed: None }));
        let held = Ok(Finding::Holds { observed: None });
        assert_eq!(judge(&any, &[json!("text")], false), held);
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        let max = threshold(Reduce::Max, Operator::Gt, 0.0);
        for cell in [json!("abc"), json!(true), json!([1])] {
            assert_eq!(judge(&max, &[cell], true), Err(Unreadable::NotNumeric));
        }
        assert_eq!(judge(&max, &[json!(1)], false), Err(Unreadable::TooLarge));
        let first = threshold(Reduce::First, Operator::Gt, 0.0);
        assert!(judge(&first, &[json!(1)], false).is_ok());
        let none = Rows {
            columns: &[],
            rows: &[],
            whole: true,
        };
        assert_eq!(read(&max, none), Err(Unreadable::NoColumn));
    }

    fn alert(for_seconds: u32, on_no_data: OnNoData) -> Alert {
        Alert {
            version: 1,
            title: "x".into(),
            saved_query: "q".into(),
            parameters: std::collections::BTreeMap::new(),
            condition: Condition::AnyRows {},
            every_minutes: 1,
            for_seconds,
            on_no_data,
            panel: None,
            destinations: Vec::new(),
        }
    }

    const NEW: Standing = Standing {
        state: State::Pending,
        state_since: 0,
        holds_since: None,
        firing: false,
    };
    const HOLDS: Result<Finding, Unreadable> = Ok(Finding::Holds { observed: None });
    const NOT: Result<Finding, Unreadable> = Ok(Finding::Not { observed: None });
    const S: i64 = 1_000_000;

    fn seen(s: Standing) -> (State, i64, Option<i64>, bool) {
        (s.state, s.state_since, s.holds_since, s.firing)
    }

    #[test]
    fn it_triggers_once_the_condition_has_held_for_long_enough() {
        let a = alert(60, OnNoData::NoData);
        let s = NEW.after(&a, HOLDS, 10 * S);
        assert_eq!(seen(s), (State::Ok, 10 * S, Some(10 * S), false));
        let s = s.after(&a, HOLDS, 69 * S);
        assert_eq!(seen(s), (State::Ok, 10 * S, Some(10 * S), false));
        let s = s.after(&a, HOLDS, 70 * S);
        assert_eq!(seen(s), (State::Triggered, 70 * S, Some(10 * S), true));
        let s = s.after(&a, HOLDS, 130 * S);
        assert_eq!(seen(s), (State::Triggered, 70 * S, Some(10 * S), true));
        let s = s.after(&a, NOT, 190 * S);
        assert_eq!(seen(s), (State::Ok, 190 * S, None, false));

        let at_once = NEW.after(&alert(0, OnNoData::NoData), HOLDS, 5 * S);
        assert_eq!(seen(at_once), (State::Triggered, 5 * S, Some(5 * S), true));
    }

    #[test]
    fn an_error_or_no_data_closes_no_event() {
        let a = alert(60, OnNoData::NoData);
        let open = Standing {
            state: State::Triggered,
            state_since: 0,
            holds_since: Some(0),
            firing: true,
        };
        let error = open.after(&a, Err(Unreadable::NoColumn), S);
        assert_eq!(seen(error), (State::Error, S, Some(0), true));
        let empty = error.after(&a, Ok(Finding::NoData), 2 * S);
        assert_eq!(seen(empty), (State::NoData, 2 * S, None, true));
        // The event never ended, so the alert is triggered at once and does not wait again.
        let again = empty.after(&a, HOLDS, 3 * S);
        assert_eq!(seen(again), (State::Triggered, 3 * S, Some(3 * S), true));
    }

    #[test]
    fn an_alert_that_never_fired_is_ok_again_after_an_error() {
        let a = alert(60, OnNoData::NoData);
        let error = NEW.after(&a, Err(Unreadable::NoColumn), S);
        assert_eq!(seen(error), (State::Error, S, None, false));
        // The condition holds and still waits: that is no reason to go on showing the error.
        let waits = error.after(&a, HOLDS, 2 * S);
        assert_eq!(seen(waits), (State::Ok, 2 * S, Some(2 * S), false));
        // An error keeps the time since when it holds; missing data does not.
        let error = waits.after(&a, Err(Unreadable::TooLarge), 3 * S);
        assert_eq!(seen(error), (State::Error, 3 * S, Some(2 * S), false));
        let empty = waits.after(&a, Ok(Finding::NoData), 3 * S);
        assert_eq!(seen(empty), (State::NoData, 3 * S, None, false));
        let waits = empty.after(&a, HOLDS, 4 * S);
        assert_eq!(seen(waits), (State::Ok, 4 * S, Some(4 * S), false));
    }

    #[test]
    fn no_data_counts_as_the_alert_says() {
        let none = Ok(Finding::NoData);
        let ok = NEW.after(&alert(0, OnNoData::Ok), none, S);
        assert_eq!(seen(ok), (State::Ok, S, None, false));
        let held = NEW.after(&alert(60, OnNoData::Triggered), none, S);
        assert_eq!(seen(held), (State::Ok, S, Some(S), false));
        let fired = held.after(&alert(60, OnNoData::Triggered), none, 61 * S);
        assert_eq!(fired.state, State::Triggered);
    }
}
