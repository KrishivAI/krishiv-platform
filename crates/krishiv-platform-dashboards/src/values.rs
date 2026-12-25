// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a run binds to the parameters of the panels' statements: the dashboard's variables and its time range.
//!
//! **A saved query** declares its parameters with their types. Each takes, in this order: the variable of its name
//! (the request's value, else the variable's default), read as the parameter's type; a `NULL` of
//! that type when the variable is a list or a query with no value ("all"); for `time_from` and `time_to`, the time range; its own default; the empty
//! text of a text variable, for a `STRING`. With none of them the panel does not start.
//!
//! **A statement kept in the dashboard** declares none: every variable is bound as a `STRING` (`NULL` for "all") and
//! the time range as two `TIMESTAMP`s, whether the text reads them or not.

use std::collections::BTreeMap;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, civil};
use krishiv_platform_types::{ParamType, ParamValue, Parameters};

use crate::document::{Dashboard, VariableKind};
use crate::saved_query::{Parameter, ParameterType};

/// The parameter a time range's start binds to.
pub const TIME_FROM: &str = "time_from";

/// The parameter a time range's end binds to; the end is not in the range.
pub const TIME_TO: &str = "time_to";

/// The longest `last_…` range, in days (ten years).
const LAST_DAYS_MAX: i64 = 3_660;

/// A time range as a document or a request writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    /// `last_24h`: so long until now.
    Last(SignedDuration),
    /// `<from>/<to>`: two instants, the first before the second.
    Between(Timestamp, Timestamp),
}

impl TimeRange {
    /// Reads `last_<n><m|h|d|w>` (up to ten years) or `<from>/<to>` (RFC 3339, `from` before `to`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(rest) = text.strip_prefix("last_") {
            let unit = rest.chars().next_back()?;
            let digits = rest.strip_suffix(unit)?;
            if digits.is_empty() || digits.len() > 7 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let minutes = match unit {
                'm' => 1,
                'h' => 60,
                'd' => 24 * 60,
                'w' => 7 * 24 * 60,
                _ => return None,
            };
            let minutes = digits.parse::<i64>().ok()?.checked_mul(minutes)?;
            return (1..=LAST_DAYS_MAX * 24 * 60)
                .contains(&minutes)
                .then(|| Self::Last(SignedDuration::from_mins(minutes)));
        }
        let (from, to) = text.split_once('/')?;
        let (from, to) = (instant(from)?, instant(to)?);
        (from < to).then_some(Self::Between(from, to))
    }

    /// Its two instants, with `now` the end of a `last_…`.
    fn instants(self, now: Timestamp) -> Option<(Timestamp, Timestamp)> {
        match self {
            Self::Last(long) => Some((now.checked_sub(long).ok()?, now)),
            Self::Between(from, to) => Some((from, to)),
        }
    }
}

/// An instant in the form a `TIMESTAMP` parameter takes.
fn instant(text: &str) -> Option<Timestamp> {
    ParameterType::Timestamp
        .accepts(text)
        .then(|| text.parse().ok())
        .flatten()
}

/// The days from 1970-01-01 to `date`.
fn epoch_days(date: civil::Date) -> Option<i32> {
    let midnight = date.to_zoned(TimeZone::UTC).ok()?.timestamp();
    i32::try_from(midnight.as_second().div_euclid(86_400)).ok()
}

impl ParameterType {
    /// The type a value of this one is bound as.
    const fn bound(self) -> ParamType {
        match self {
            Self::String => ParamType::String,
            Self::Long => ParamType::BigInt,
            Self::Double => ParamType::Double,
            Self::Boolean => ParamType::Boolean,
            Self::Date => ParamType::Date,
            Self::Timestamp => ParamType::Timestamp,
        }
    }

    /// `text` as a value of this type; `None` when it is not a literal of it.
    #[must_use]
    pub fn value(self, text: &str) -> Option<ParamValue> {
        if !self.accepts(text) {
            return None;
        }
        Some(match self {
            Self::String => ParamValue::String(text.to_owned()),
            Self::Long => ParamValue::BigInt(text.parse().ok()?),
            Self::Double => ParamValue::Double(text.parse().ok()?),
            Self::Boolean => ParamValue::Boolean(text == "true"),
            Self::Date => ParamValue::Date(epoch_days(text.parse().ok()?)?),
            Self::Timestamp => ParamValue::Timestamp(instant(text)?.as_microsecond()),
        })
    }
}

/// A variable's value in one run.
#[derive(Debug, PartialEq, Eq)]
enum Chosen<'a> {
    /// The request's or the default.
    Text(&'a str),
    /// A list or query variable with no value.
    All,
    /// A text variable with no value.
    Empty,
}

/// The values of one run.
#[derive(Debug)]
pub struct Values<'a> {
    variables: BTreeMap<&'a str, Chosen<'a>>,
    range: Option<(Timestamp, Timestamp)>,
}

/// A request's value that does not fit the dashboard.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    /// The request's field, or `document` when what the dashboard stores is at fault.
    pub field: &'static str,
    /// What is wrong with it.
    pub problem: String,
}

/// Why a saved query's parameter has no value to bind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParameterProblem {
    /// Nothing gives it a value.
    #[error(
        "The parameter `{0}` has no value: give it one by that name, or give the parameter a default."
    )]
    Missing(String),
    /// The value is not a literal of its type.
    #[error("The value of the parameter `{0}` is not of its type.")]
    Type(String),
    /// The saved query has no parameter of the name.
    #[error("The saved query has no parameter `{0}`.")]
    Unknown(String),
}

/// The values of a saved query's `parameters` from `given`, by name; a parameter without one takes its default.
///
/// # Errors
/// The first [`ParameterProblem`]: a name the query does not have, then the parameters in their order.
pub fn named(
    parameters: &[Parameter],
    given: &BTreeMap<String, String>,
) -> Result<Parameters, ParameterProblem> {
    if let Some(name) = given
        .keys()
        .find(|name| !parameters.iter().any(|p| p.name == **name))
    {
        return Err(ParameterProblem::Unknown(name.clone()));
    }
    parameters
        .iter()
        .map(|p| {
            let text = given
                .get(&p.name)
                .or(p.default.as_ref())
                .ok_or_else(|| ParameterProblem::Missing(p.name.clone()))?;
            let value = p
                .kind
                .value(text)
                .ok_or_else(|| ParameterProblem::Type(p.name.clone()))?;
            Ok((p.name.clone(), value))
        })
        .collect::<Result<_, _>>()
        .map(Parameters::Named)
}

impl<'a> Values<'a> {
    /// The values of `dashboard` with a request's `given` variables and `time_range`, at `now`.
    ///
    /// # Errors
    /// [`Problem`] for a variable the dashboard does not have, a value its list does not have, or a time range that
    /// does not read: `time_range` when it is the request's, `document` when it is the stored one.
    pub fn choose(
        dashboard: &'a Dashboard,
        given: &'a BTreeMap<String, String>,
        time_range: Option<&str>,
        now: Timestamp,
    ) -> Result<Self, Problem> {
        let problem = |field, problem: String| Problem { field, problem };
        if let Some(name) = given
            .keys()
            .find(|name| !dashboard.variables.iter().any(|v| v.name == **name))
        {
            return Err(problem(
                "variables",
                format!("names `{name}`, which is not a variable of the dashboard"),
            ));
        }
        let mut variables = BTreeMap::new();
        for v in &dashboard.variables {
            let value = given.get(&v.name);
            if let (Some(value), VariableKind::List { values }) = (value, &v.kind)
                && !values.contains(value)
            {
                return Err(problem(
                    "variables",
                    format!("gives `{}` a value that is not in its list", v.name),
                ));
            }
            let chosen = match (value.or(v.default.as_ref()), &v.kind) {
                (Some(text), _) => Chosen::Text(text),
                (None, VariableKind::Text {}) => Chosen::Empty,
                (None, VariableKind::List { .. } | VariableKind::Query { .. }) => Chosen::All,
            };
            variables.insert(v.name.as_str(), chosen);
        }
        let read = |text: &str| TimeRange::parse(text).and_then(|range| range.instants(now));
        let range = match (time_range, dashboard.time_range.as_deref()) {
            (Some(text), _) => Some(read(text).ok_or_else(|| {
                problem(
                    "time_range",
                    "is `last_24h` (`m`, `h`, `d` or `w`, up to ten years), or two RFC 3339 instants with a `/` \
                     between them"
                        .to_owned(),
                )
            })?),
            (None, Some(text)) => Some(read(text).ok_or_else(|| {
                problem(
                    "document",
                    "has a `time_range` that does not read: correct the dashboard, or send a `time_range` with the \
                     run"
                        .to_owned(),
                )
            })?),
            (None, None) => None,
        };
        Ok(Self { variables, range })
    }

    /// The range's instant that `name` reads.
    fn instant(&self, name: &str) -> Option<Timestamp> {
        let (from, to) = self.range?;
        match name {
            TIME_FROM => Some(from),
            TIME_TO => Some(to),
            _ => None,
        }
    }

    /// The values of a statement that declares no parameters.
    #[must_use]
    pub fn untyped(&self) -> Parameters {
        let variables = self.variables.iter().map(|(name, chosen)| {
            let value = match chosen {
                Chosen::Text(text) => ParamValue::String((*text).to_owned()),
                Chosen::All => ParamValue::Null(ParamType::String),
                Chosen::Empty => ParamValue::String(String::new()),
            };
            ((*name).to_owned(), value)
        });
        let range = [TIME_FROM, TIME_TO].into_iter().filter_map(|name| {
            let at = self.instant(name)?;
            Some((name.to_owned(), ParamValue::Timestamp(at.as_microsecond())))
        });
        Parameters::Named(variables.chain(range).collect())
    }

    /// The values of a saved query's `parameters`.
    ///
    /// # Errors
    /// The first [`ParameterProblem`], in the parameters' order.
    pub fn typed(&self, parameters: &[Parameter]) -> Result<Parameters, ParameterProblem> {
        parameters
            .iter()
            .map(|p| Ok((p.name.clone(), self.typed_one(p)?)))
            .collect::<Result<_, _>>()
            .map(Parameters::Named)
    }

    fn typed_one(&self, p: &Parameter) -> Result<ParamValue, ParameterProblem> {
        let wrong = || ParameterProblem::Type(p.name.clone());
        let read = |text: &str| p.kind.value(text).ok_or_else(wrong);
        let chosen = self.variables.get(p.name.as_str());
        match chosen {
            Some(Chosen::Text(text)) => return read(text),
            Some(Chosen::All) => return Ok(ParamValue::Null(p.kind.bound())),
            Some(Chosen::Empty) | None => {}
        }
        if let Some(at) = self.instant(&p.name) {
            return match p.kind {
                ParameterType::Timestamp => Ok(ParamValue::Timestamp(at.as_microsecond())),
                ParameterType::Date => epoch_days(at.to_zoned(TimeZone::UTC).date())
                    .map(ParamValue::Date)
                    .ok_or_else(wrong),
                _ => Err(wrong()),
            };
        }
        match &p.default {
            Some(text) => read(text),
            None if chosen.is_some() && p.kind == ParameterType::String => {
                Ok(ParamValue::String(String::new()))
            }
            None => Err(ParameterProblem::Missing(p.name.clone())),
        }
    }
}
