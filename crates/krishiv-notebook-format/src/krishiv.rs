// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `metadata.krishiv`: the notebook's compute, its environment and its parameters.

use std::collections::HashSet;

use jiff::{Timestamp, civil::Date};
use serde_json::{Map, Value};

use crate::error::{FormatError, invalid};

/// The `metadata.krishiv.format_version` that is written. A file with a newer one opens read-only.
pub const FORMAT_VERSION: u64 = 1;

/// The longest parameter name.
const MAX_NAME: usize = 64;
/// The whole numbers up to here are exact in a page, whose numbers are doubles; one beyond is written as a string.
const EXACT: i64 = 1 << 53;

/// `metadata.krishiv`, checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KrishivMetadata {
    /// The id of the compute to use when the person has chosen none.
    pub compute: Option<String>,
    /// The path of a lockfile in the notebook's volume.
    pub environment: Option<String>,
    /// The parameters, in the order the page shows them.
    pub parameters: Vec<Parameter>,
}

/// One parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// `[A-Za-z_][A-Za-z0-9_]{0,63}`, unique in the notebook.
    pub name: String,
    /// The type of one value.
    pub kind: ParameterType,
    /// The value, or with `multi` the values, when nothing is chosen. Exactly one when `multi` is false.
    pub default: Vec<ParameterValue>,
    /// The only values allowed; empty when any is.
    pub choices: Vec<ParameterValue>,
    /// Whether the parameter holds a list of values.
    pub multi: bool,
}

/// A parameter's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterType {
    /// A text.
    String,
    /// A 64-bit whole number.
    Int,
    /// A 64-bit floating-point number.
    Double,
    /// True or false.
    Bool,
    /// A day, with no time zone.
    Date,
    /// An instant.
    Timestamp,
}

/// One value of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum ParameterValue {
    /// A text.
    String(String),
    /// A whole number. The file has one beyond 2^53 as a string.
    Int(i64),
    /// A floating-point number.
    Double(f64),
    /// True or false.
    Bool(bool),
    /// A day, `YYYY-MM-DD` in the file.
    Date(Date),
    /// An instant, ISO 8601 with its offset in the file. Two texts of one instant are equal.
    Timestamp(Timestamp),
}

impl ParameterType {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "string" => Self::String,
            "int" => Self::Int,
            "double" => Self::Double,
            "bool" => Self::Bool,
            "date" => Self::Date,
            "timestamp" => Self::Timestamp,
            _ => return None,
        })
    }

    /// The value of this type that the file's JSON is, or `None`.
    #[must_use]
    pub fn read(self, value: &Value) -> Option<ParameterValue> {
        Some(match self {
            Self::String => ParameterValue::String(value.as_str()?.to_owned()),
            Self::Int => ParameterValue::Int(whole(value)?),
            Self::Double => ParameterValue::Double(value.as_f64()?),
            Self::Bool => ParameterValue::Bool(value.as_bool()?),
            Self::Date => ParameterValue::Date(date(value.as_str()?)?),
            Self::Timestamp => ParameterValue::Timestamp(timestamp(value.as_str()?)?),
        })
    }
}

/// A number the page could hold exactly, or any 64-bit one as a string.
fn whole(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            digits
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| text.parse().ok())?
        }
        _ => value
            .as_i64()
            .filter(|number| (-EXACT..=EXACT).contains(number)),
    }
}

fn date(text: &str) -> Option<Date> {
    let shape = text.len() == 10
        && text.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    shape.then(|| text.parse().ok())?
}

/// ISO 8601 with an offset or `Z`, and no `[zone]` after it.
fn timestamp(text: &str) -> Option<Timestamp> {
    let shape = text.as_bytes().get(10) == Some(&b'T') && !text.contains('[');
    shape.then(|| text.parse().ok())?
}

impl KrishivMetadata {
    pub(crate) fn read(value: Option<&Value>) -> Result<Self, FormatError> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let Value::Object(krishiv) = value else {
            return Err(invalid("metadata.krishiv is not an object"));
        };
        let parameters = match krishiv.get("parameters") {
            None => Vec::new(),
            Some(Value::Array(parameters)) => parameters
                .iter()
                .enumerate()
                .map(|(position, parameter)| Parameter::read(position, parameter))
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(invalid("metadata.krishiv.parameters is not a list")),
        };
        let mut names = HashSet::new();
        if let Some(position) = parameters
            .iter()
            .position(|p| !names.insert(p.name.as_str()))
        {
            return Err(invalid(format!(
                "metadata.krishiv.parameters[{position}].name is already used above"
            )));
        }
        Ok(Self {
            compute: text(krishiv, "compute")?,
            environment: text(krishiv, "environment")?,
            parameters,
        })
    }
}

fn text(krishiv: &Map<String, Value>, field: &str) -> Result<Option<String>, FormatError> {
    match krishiv.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(format!("metadata.krishiv.{field} is not a text"))),
    }
}

impl Parameter {
    fn read(position: usize, value: &Value) -> Result<Self, FormatError> {
        let wrong = |what: &str| invalid(format!("metadata.krishiv.parameters[{position}]{what}"));
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| is_name(name))
            .ok_or_else(|| {
                wrong(".name is not a letter or _ followed by at most 63 letters, digits or _")
            })?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .and_then(ParameterType::parse)
            .ok_or_else(|| wrong(".type is not string, int, double, bool, date or timestamp"))?;
        let multi = match value.get("multi") {
            None => false,
            Some(multi) => multi
                .as_bool()
                .ok_or_else(|| wrong(".multi is not true or false"))?,
        };
        let values = |values: &Vec<Value>| {
            values
                .iter()
                .map(|value| kind.read(value))
                .collect::<Option<Vec<_>>>()
        };
        let choices = match value.get("choices") {
            None => Vec::new(),
            Some(choices) => choices
                .as_array()
                .filter(|choices| !choices.is_empty())
                .and_then(values)
                .ok_or_else(|| {
                    wrong(".choices is not a list of one or more values of the parameter's type")
                })?,
        };
        let default = value.get("default").and_then(|default| {
            if multi {
                default.as_array().and_then(values)
            } else {
                kind.read(default).map(|value| vec![value])
            }
        });
        let default = default.ok_or_else(|| {
            wrong(if multi {
                ".default is not a list of values of the parameter's type"
            } else {
                ".default is not a value of the parameter's type"
            })
        })?;
        if !choices.is_empty() && default.iter().any(|value| !choices.contains(value)) {
            return Err(wrong(".default is not one of its choices"));
        }
        Ok(Self {
            name: name.to_owned(),
            kind,
            default,
            choices,
            multi,
        })
    }
}

fn is_name(name: &str) -> bool {
    let first = |b: u8| b.is_ascii_alphabetic() || b == b'_';
    name.len() <= MAX_NAME
        && name.bytes().next().is_some_and(first)
        && name.bytes().all(|b| first(b) || b.is_ascii_digit())
}
