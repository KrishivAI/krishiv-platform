// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /statements`'s `parameters` (statement API HQ10): each value checked against its type here, so a wrong one
//! is `400 invalid_request` before a row is written, then sent to the engine as a literal it binds. Values only,
//! never identifiers, never spliced into the text.
//!
//! A parameter is a JSON value, or `{"value": ..., "type": "<Spark type>"}`. Without a type: a string is `STRING`,
//! `true`/`false` `BOOLEAN`, an integer `INT` (or `BIGINT` beyond 32 bits, as PySpark types `lit`), any other number
//! `DOUBLE`, `null` a `VOID` null, and an array of those an `ARRAY` of their common type (`INT` and `BIGINT` widen
//! to `BIGINT`, with a `DOUBLE` to `DOUBLE`). Types: `BOOLEAN`, `INT`, `BIGINT`, `DOUBLE`, `DECIMAL(p, s)`, `STRING`,
//! `DATE` (`YYYY-MM-DD`), `TIMESTAMP` (RFC 3339 with an offset), `TIMESTAMP_NTZ` (the same without one) and
//! `ARRAY<type>`. An integer beyond 2^53 or a decimal is best sent as a string with its type, as a JSON number
//! may lose digits in the client.

use jiff::Unit;
use jiff::civil::{Date, DateTime, Time};
use jiff::fmt::temporal::{Pieces, PiecesOffset};
use krishiv_platform_engine_client::{ParamType, ParamValue, Parameters};
use serde_json::{Map, Number, Value};

use super::wire::WireParameters;

/// The most parameters a statement takes.
pub(super) const MAX_PARAMETERS: usize = 256;

/// The most values in all of a statement's parameters, every array element counted.
pub(super) const MAX_VALUES: usize = 10_000;

/// The longest parameter name, in bytes.
const MAX_NAME_LEN: usize = 128;

/// How deep `ARRAY<...>` may nest.
const MAX_ARRAY_DEPTH: usize = 4;

/// The request's parameters, checked; the text of a refusal names the parameter.
pub(super) fn parse(raw: Option<WireParameters<'_>>) -> Result<Parameters, String> {
    let Some(raw) = raw else {
        return Ok(Parameters::None);
    };
    if raw.len() > MAX_PARAMETERS {
        return Err(format!(
            "A statement takes at most {MAX_PARAMETERS} parameters."
        ));
    }
    let mut budget = MAX_VALUES;
    match raw {
        WireParameters::Named(map) if map.is_empty() => Ok(Parameters::None),
        WireParameters::Positional([]) => Ok(Parameters::None),
        WireParameters::Named(map) => {
            let mut out = Vec::with_capacity(map.len());
            for (name, value) in map {
                check_name(name)?;
                let parsed = parameter(value, &mut budget)
                    .map_err(|e| format!("Parameter `{name}`: {e}"))?;
                out.push((name.clone(), parsed));
            }
            Ok(Parameters::Named(out))
        }
        WireParameters::Positional(list) => {
            let mut out = Vec::with_capacity(list.len());
            for (i, value) in list.iter().enumerate() {
                let parsed = parameter(value, &mut budget)
                    .map_err(|e| format!("Parameter {}: {e}", i + 1))?;
                out.push(parsed);
            }
            Ok(Parameters::Positional(out))
        }
    }
}

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !first_ok
        || name.len() > MAX_NAME_LEN
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "The parameter name `{}` is not a name: a letter or `_`, then letters, digits or `_`, at most \
             {MAX_NAME_LEN} in all.",
            name.chars().take(MAX_NAME_LEN).collect::<String>()
        ));
    }
    Ok(())
}

/// One parameter: the typed form `{"value", "type"}`, or a value whose type is inferred.
fn parameter(raw: &Value, budget: &mut usize) -> Result<ParamValue, String> {
    match raw {
        Value::Object(fields) => {
            let (value, kind) = typed_form(fields)?;
            let kind = parse_type(kind)?;
            typed(value, &kind, budget)
        }
        other => inferred(other, budget),
    }
}

fn typed_form(fields: &Map<String, Value>) -> Result<(&Value, &str), String> {
    const SHAPE: &str =
        "an object parameter is {\"value\": ..., \"type\": \"<Spark type>\"} and nothing else.";
    if fields.len() != 2 {
        return Err(SHAPE.to_owned());
    }
    match (fields.get("value"), fields.get("type")) {
        (Some(value), Some(Value::String(kind))) => Ok((value, kind)),
        _ => Err(SHAPE.to_owned()),
    }
}

fn spend(budget: &mut usize) -> Result<(), String> {
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| format!("a statement's parameters hold at most {MAX_VALUES} values."))?;
    Ok(())
}

/// A Spark type's text: case does not matter, spaces around the parts do not either.
fn parse_type(text: &str) -> Result<ParamType, String> {
    type_at(text, 0)
}

fn type_at(text: &str, depth: usize) -> Result<ParamType, String> {
    let t = text.trim();
    let upper = t.to_ascii_uppercase();
    let unknown = || {
        format!(
            "`{}` is not a parameter type: BOOLEAN, INT, BIGINT, DOUBLE, DECIMAL(p, s), STRING, DATE, \
             TIMESTAMP, TIMESTAMP_NTZ or ARRAY<type>.",
            t.chars().take(64).collect::<String>()
        )
    };
    Ok(match upper.as_str() {
        "BOOLEAN" => ParamType::Boolean,
        "INT" | "INTEGER" => ParamType::Int,
        "BIGINT" | "LONG" => ParamType::BigInt,
        "DOUBLE" => ParamType::Double,
        "STRING" => ParamType::String,
        "DATE" => ParamType::Date,
        "TIMESTAMP" | "TIMESTAMP_LTZ" => ParamType::Timestamp,
        "TIMESTAMP_NTZ" => ParamType::TimestampNtz,
        _ => {
            if let Some(inner) = upper
                .strip_prefix("ARRAY")
                .map(str::trim_start)
                .and_then(|r| r.strip_prefix('<'))
                .and_then(|r| r.strip_suffix('>'))
            {
                if depth >= MAX_ARRAY_DEPTH {
                    return Err(format!(
                        "an array parameter nests at most {MAX_ARRAY_DEPTH} deep."
                    ));
                }
                return Ok(ParamType::Array(Box::new(type_at(inner, depth + 1)?)));
            }
            let rest = ["DECIMAL", "DEC", "NUMERIC"]
                .iter()
                .find_map(|word| upper.strip_prefix(word))
                .ok_or_else(unknown)?
                .trim();
            decimal_type(rest).ok_or_else(unknown)??
        }
    })
}

/// `DECIMAL`'s arguments after the word: none (10, 0), `(p)` or `(p, s)`. `None`: not a decimal's form.
fn decimal_type(rest: &str) -> Option<Result<ParamType, String>> {
    let (precision, scale) = if rest.is_empty() {
        (10, 0)
    } else {
        let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
        let mut parts = inner.split(',').map(str::trim);
        let precision: u8 = parts.next()?.parse().ok()?;
        let scale: u8 = match parts.next() {
            Some(s) => s.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        (precision, scale)
    };
    if !(1..=38).contains(&precision) || scale > precision {
        return Some(Err(format!(
            "DECIMAL({precision}, {scale}) is not a decimal type: the precision is 1 to 38 and the scale at most \
             the precision."
        )));
    }
    Some(Ok(ParamType::Decimal { precision, scale }))
}

/// A value checked against its declared type.
fn typed(raw: &Value, kind: &ParamType, budget: &mut usize) -> Result<ParamValue, String> {
    spend(budget)?;
    if raw.is_null() {
        return Ok(ParamValue::Null(kind.clone()));
    }
    let wrong = || format!("{} is not a value of {}.", json_kind(raw), type_name(kind));
    Ok(match kind {
        ParamType::Void => return Err(wrong()),
        ParamType::Boolean => ParamValue::Boolean(raw.as_bool().ok_or_else(wrong)?),
        ParamType::Int => {
            let v = integer(raw).ok_or_else(wrong)?;
            ParamValue::Int(
                i32::try_from(v).map_err(|_| "the number is outside INT's range.".to_owned())?,
            )
        }
        ParamType::BigInt => ParamValue::BigInt(integer(raw).ok_or_else(wrong)?),
        ParamType::Double => ParamValue::Double(double(raw).ok_or_else(wrong)?),
        ParamType::Decimal { precision, scale } => {
            let digits = match raw {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return Err(wrong()),
            };
            decimal_digits(&digits, *precision, *scale)?;
            ParamValue::Decimal {
                digits,
                precision: *precision,
                scale: *scale,
            }
        }
        ParamType::String => ParamValue::String(raw.as_str().ok_or_else(wrong)?.to_owned()),
        ParamType::Date => ParamValue::Date(date(raw.as_str().ok_or_else(wrong)?)?),
        ParamType::Timestamp => ParamValue::Timestamp(timestamp(raw.as_str().ok_or_else(wrong)?)?),
        ParamType::TimestampNtz => {
            ParamValue::TimestampNtz(timestamp_ntz(raw.as_str().ok_or_else(wrong)?)?)
        }
        ParamType::Array(element) => {
            let items = raw.as_array().ok_or_else(wrong)?;
            let values = items
                .iter()
                .map(|item| typed(item, element, budget))
                .collect::<Result<Vec<_>, _>>()?;
            ParamValue::Array {
                element: (**element).clone(),
                values,
            }
        }
    })
}

/// A value without a declared type.
fn inferred(raw: &Value, budget: &mut usize) -> Result<ParamValue, String> {
    match raw {
        Value::Array(items) => {
            let mut element: Option<ParamType> = None;
            for item in items {
                let kind = match item {
                    Value::Null => continue,
                    Value::Array(_) | Value::Object(_) => {
                        return Err(
                            "an array without a type holds strings, numbers, booleans or nulls; give a nested \
                             array its type (ARRAY<ARRAY<...>>)."
                                .to_owned(),
                        );
                    }
                    scalar => scalar_type(scalar)?,
                };
                element = Some(match element {
                    None => kind,
                    Some(seen) => common(&seen, &kind).ok_or_else(|| {
                        format!(
                            "an array without a type holds values of one type, not {} and {}.",
                            type_name(&seen),
                            type_name(&kind)
                        )
                    })?,
                });
            }
            let element = element.ok_or_else(|| {
                "an array of no values (or of nulls only) needs its type: {\"value\": [...], \"type\": \
                 \"ARRAY<...>\"}."
                    .to_owned()
            })?;
            typed(raw, &ParamType::Array(Box::new(element)), budget)
        }
        Value::Null => {
            spend(budget)?;
            Ok(ParamValue::Null(ParamType::Void))
        }
        scalar => typed(scalar, &scalar_type(scalar)?, budget),
    }
}

fn scalar_type(raw: &Value) -> Result<ParamType, String> {
    Ok(match raw {
        Value::Bool(_) => ParamType::Boolean,
        Value::String(_) => ParamType::String,
        Value::Number(n) => number_type(n)?,
        _ => ParamType::Void,
    })
}

fn number_type(n: &Number) -> Result<ParamType, String> {
    if let Some(v) = n.as_i64() {
        Ok(if i32::try_from(v).is_ok() {
            ParamType::Int
        } else {
            ParamType::BigInt
        })
    } else if n.is_u64() {
        Err(
            "the number is outside BIGINT's range; send it as a string with the type DECIMAL(20, 0)."
                .to_owned(),
        )
    } else {
        Ok(ParamType::Double)
    }
}

/// The type both values fit without loss of kind: numbers widen, nothing else mixes.
fn common(a: &ParamType, b: &ParamType) -> Option<ParamType> {
    use ParamType::{BigInt, Double, Int};
    match (a, b) {
        _ if a == b => Some(a.clone()),
        (Int, BigInt) | (BigInt, Int) => Some(BigInt),
        (Int | BigInt, Double) | (Double, Int | BigInt) => Some(Double),
        _ => None,
    }
}

/// A JSON integer, or a string of one.
fn integer(raw: &Value) -> Option<i64> {
    match raw {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// A JSON number, or `"NaN"`, `"Infinity"`, `"-Infinity"`.
fn double(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => None,
        },
        _ => None,
    }
}

/// The longest decimal text: a sign, 38 digits and a point, with room for leading zeros.
const MAX_DECIMAL_TEXT: usize = 64;

/// A decimal's text: an optional sign, digits, at most one point; within the type's digits (no rounding: a value
/// with more digits after the point than the scale is refused).
fn decimal_digits(text: &str, precision: u8, scale: u8) -> Result<(), String> {
    // The messages never repeat the value: a secret sent in the wrong place is not answered back.
    let bad = || "the text is not a decimal: digits with an optional sign and point.".to_owned();
    if text.len() > MAX_DECIMAL_TEXT {
        return Err(format!(
            "the text is not a decimal: at most {MAX_DECIMAL_TEXT} characters."
        ));
    }
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !digits(whole) || !digits(fraction) {
        return Err(bad());
    }
    let whole_digits = whole.trim_start_matches('0').len();
    if fraction.len() > usize::from(scale) || whole_digits > usize::from(precision - scale) {
        return Err(format!(
            "the value does not fit DECIMAL({precision}, {scale}): at most {} digits before the point and \
             {scale} after it.",
            precision - scale
        ));
    }
    Ok(())
}

/// `YYYY-MM-DD` as days since 1970-01-01.
fn date(text: &str) -> Result<i32, String> {
    let bad = || "the text is not a date (YYYY-MM-DD).".to_owned();
    let b = text.as_bytes();
    let shape = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !shape {
        return Err(bad());
    }
    let day: Date = text.parse().map_err(|_| bad())?;
    i32::try_from(epoch_days(day).ok_or_else(bad)?).map_err(|_| bad())
}

/// Days from 1970-01-01 to `day`, counted on the calendar: no instant, so the whole of 0001..9999 counts, 9999-12-31
/// included (jiff's instants end on 9999-12-30).
fn epoch_days(day: Date) -> Option<i64> {
    let span = Date::constant(1970, 1, 1).until((Unit::Day, day)).ok()?;
    Some(i64::from(span.get_days()))
}

/// Microseconds from 1970-01-01T00:00 to a wall-clock time, on the calendar; finer than a microsecond is refused.
fn civil_micros(day: Date, clock: Time) -> Result<i64, String> {
    if clock.subsec_nanosecond() % 1_000 != 0 {
        return Err("a timestamp has at most 6 digits after the second's point.".to_owned());
    }
    let of_day = ((i64::from(clock.hour()) * 60 + i64::from(clock.minute())) * 60
        + i64::from(clock.second()))
        * 1_000_000
        + i64::from(clock.subsec_nanosecond()) / 1_000;
    epoch_days(day)
        .and_then(|days| days.checked_mul(86_400_000_000))
        .and_then(|micros| micros.checked_add(of_day))
        .ok_or_else(|| "the timestamp is outside 0001..9999.".to_owned())
}

/// An instant with its offset (RFC 3339) as microseconds since the epoch; finer than a microsecond is refused.
fn timestamp(text: &str) -> Result<i64, String> {
    let bad = || {
        "the text is not a timestamp with an offset (RFC 3339, such as 2026-12-01T09:30:00+01:00)."
            .to_owned()
    };
    // The civil time and the offset apart, not a jiff instant: those end on 9999-12-30T22:00Z.
    let pieces = Pieces::parse(text).map_err(|_| bad())?;
    let clock = pieces.time().ok_or_else(bad)?;
    let offset_seconds = match pieces.offset().ok_or_else(bad)? {
        PiecesOffset::Zulu => 0,
        // RFC 3339's offset is `+HH:MM` (jiff also reads seconds, and `+HH` or `+HHMM`).
        PiecesOffset::Numeric(numeric) if rfc3339_offset_ends(text) => {
            i64::from(numeric.offset().seconds())
        }
        // A form jiff adds later is not RFC 3339.
        _ => return Err(bad()),
    };
    if pieces.time_zone_annotation().is_some() {
        return Err(bad());
    }
    civil_micros(pieces.date(), clock)?
        .checked_sub(offset_seconds * 1_000_000)
        .ok_or_else(bad)
}

/// A wall-clock time without an offset (`YYYY-MM-DDTHH:MM[:SS[.ffffff]]`) as microseconds since
/// 1970-01-01T00:00.
fn timestamp_ntz(text: &str) -> Result<i64, String> {
    let bad = || {
        "the text is not a timestamp without an offset (such as 2026-12-01T09:30:00).".to_owned()
    };
    let (day, time) = text.split_once(['T', ' ']).ok_or_else(bad)?;
    if !time
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b':' || b == b'.')
    {
        return Err(bad());
    }
    date(day).map_err(|_| bad())?;
    let clock: DateTime = format!("{day}T{time}").parse().map_err(|_| bad())?;
    civil_micros(clock.date(), clock.time())
}

/// Whether `text` ends in `+HH:MM` or `-HH:MM`.
fn rfc3339_offset_ends(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 6 && {
        let o = &b[b.len() - 6..];
        matches!(o[0], b'+' | b'-')
            && o[1].is_ascii_digit()
            && o[2].is_ascii_digit()
            && o[3] == b':'
            && o[4].is_ascii_digit()
            && o[5].is_ascii_digit()
    }
}

fn json_kind(raw: &Value) -> &'static str {
    match raw {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn type_name(kind: &ParamType) -> String {
    match kind {
        ParamType::Void => "VOID".to_owned(),
        ParamType::Boolean => "BOOLEAN".to_owned(),
        ParamType::Int => "INT".to_owned(),
        ParamType::BigInt => "BIGINT".to_owned(),
        ParamType::Double => "DOUBLE".to_owned(),
        ParamType::Decimal { precision, scale } => format!("DECIMAL({precision}, {scale})"),
        ParamType::String => "STRING".to_owned(),
        ParamType::Date => "DATE".to_owned(),
        ParamType::Timestamp => "TIMESTAMP".to_owned(),
        ParamType::TimestampNtz => "TIMESTAMP_NTZ".to_owned(),
        ParamType::Array(element) => format!("ARRAY<{}>", type_name(element)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn named(v: Value) -> Result<Parameters, String> {
        match &v {
            Value::Object(map) => parse(Some(WireParameters::Named(map))),
            Value::Array(list) => parse(Some(WireParameters::Positional(list))),
            other => Err(format!("not parameters: {other}")),
        }
    }

    fn one(v: Value) -> Result<ParamValue, String> {
        match named(json!({ "p": v }))? {
            Parameters::Named(mut values) if values.len() == 1 => Ok(values.remove(0).1),
            other => Err(format!("{other:?}")),
        }
    }

    #[test]
    fn untyped_values_take_pysparks_types() -> Result<(), String> {
        assert_eq!(one(json!("x"))?, ParamValue::String("x".into()));
        assert_eq!(one(json!(true))?, ParamValue::Boolean(true));
        assert_eq!(one(json!(7))?, ParamValue::Int(7));
        assert_eq!(
            one(json!(4_000_000_000_i64))?,
            ParamValue::BigInt(4_000_000_000)
        );
        assert_eq!(one(json!(1.5))?, ParamValue::Double(1.5));
        assert_eq!(one(json!(null))?, ParamValue::Null(ParamType::Void));
        assert!(one(json!(u64::MAX)).is_err_and(|e| e.contains("outside BIGINT")));
        Ok(())
    }

    #[test]
    fn untyped_arrays_widen_numbers_and_refuse_a_mix() -> Result<(), String> {
        let ints = one(json!([1, null, 2]))?;
        assert_eq!(
            ints,
            ParamValue::Array {
                element: ParamType::Int,
                values: vec![
                    ParamValue::Int(1),
                    ParamValue::Null(ParamType::Int),
                    ParamValue::Int(2)
                ],
            }
        );
        assert_eq!(
            one(json!([1, 5_000_000_000_i64]))?.kind(),
            ParamType::Array(Box::new(ParamType::BigInt))
        );
        let widened = one(json!([1, 2.5]))?;
        assert_eq!(
            widened.kind(),
            ParamType::Array(Box::new(ParamType::Double))
        );
        let ParamValue::Array { values, .. } = widened else {
            return Err("an array".into());
        };
        assert_eq!(values[0], ParamValue::Double(1.0));
        assert!(one(json!(["a", 1])).is_err_and(|e| e.contains("not STRING and INT")));
        assert!(one(json!([])).is_err_and(|e| e.contains("needs its type")));
        assert!(one(json!([null])).is_err_and(|e| e.contains("needs its type")));
        assert!(one(json!([[1]])).is_err_and(|e| e.contains("nested")));
        Ok(())
    }

    #[test]
    fn typed_values_are_checked_against_their_type() -> Result<(), String> {
        let t = |value: Value, kind: &str| one(json!({"value": value, "type": kind}));
        assert_eq!(t(json!("2026-12-01"), "date")?, ParamValue::Date(20_788));
        assert_eq!(t(json!("1969-12-31"), "DATE")?, ParamValue::Date(-1));
        assert_eq!(t(json!("9999-12-31"), "DATE")?, ParamValue::Date(2_932_896));
        assert_eq!(t(json!("0001-01-01"), "DATE")?, ParamValue::Date(-719_162));
        assert_eq!(
            t(json!("9999-12-31T23:59:59.999999"), "TIMESTAMP_NTZ")?,
            ParamValue::TimestampNtz(253_402_300_799_999_999)
        );
        assert_eq!(
            t(json!("1969-12-31T23:59:59.5"), "TIMESTAMP_NTZ")?,
            ParamValue::TimestampNtz(-500_000)
        );
        assert_eq!(
            t(json!("9999-12-31T00:00:00Z"), "TIMESTAMP")?,
            ParamValue::Timestamp(253_402_214_400_000_000)
        );
        assert_eq!(
            t(json!("9999-12-31T23:59:59.999999-01:00"), "TIMESTAMP")?,
            ParamValue::Timestamp(253_402_304_399_999_999)
        );
        assert_eq!(
            t(json!("1969-12-31T23:00:00-01:00"), "TIMESTAMP")?,
            ParamValue::Timestamp(0)
        );
        for not_rfc3339 in [
            "2026-12-01",
            "2026-12-01T09:30:00",
            "2026-12-01T09:30:00[UTC]",
            "2026-12-01T09:30:00Z[UTC]",
        ] {
            assert!(t(json!(not_rfc3339), "TIMESTAMP").is_err(), "{not_rfc3339}");
        }
        let zeros = format!("{}1", "0".repeat(MAX_DECIMAL_TEXT));
        assert!(t(json!(zeros), "DECIMAL(10, 2)").is_err_and(|e| e.contains("at most 64")));
        assert!(
            t(
                json!(format!("{}1", "0".repeat(MAX_DECIMAL_TEXT - 1))),
                "DECIMAL(10, 2)"
            )
            .is_ok()
        );
        assert_eq!(
            t(json!("1970-01-01T01:00:00.000001+01:00"), "TIMESTAMP")?,
            ParamValue::Timestamp(1)
        );
        assert_eq!(
            t(json!("1970-01-01T00:00:01"), "timestamp_ntz")?,
            ParamValue::TimestampNtz(1_000_000)
        );
        assert_eq!(
            t(json!("9007199254740993"), "BIGINT")?,
            ParamValue::BigInt(9_007_199_254_740_993)
        );
        assert_eq!(t(json!(3), " bigint ")?, ParamValue::BigInt(3));
        assert_eq!(
            t(json!("-12.50"), "DECIMAL(10, 2)")?,
            ParamValue::Decimal {
                digits: "-12.50".into(),
                precision: 10,
                scale: 2
            }
        );
        assert_eq!(t(json!(null), "DATE")?, ParamValue::Null(ParamType::Date));
        assert!(matches!(t(json!("NaN"), "DOUBLE")?, ParamValue::Double(v) if v.is_nan()));
        assert_eq!(
            t(json!([["a"], null]), "ARRAY<ARRAY<STRING>>")?.kind(),
            ParamType::Array(Box::new(ParamType::Array(Box::new(ParamType::String))))
        );
        assert_eq!(
            t(json!(1), "decimal")?.kind(),
            ParamType::Decimal {
                precision: 10,
                scale: 0
            }
        );

        for (value, kind, says) in [
            (json!("2026-1-01"), "DATE", "not a date"),
            (json!("2026-02-30"), "DATE", "not a date"),
            (json!("2026-12-01T00:00:00"), "TIMESTAMP", "with an offset"),
            (
                json!("2026-12-01T00:00:00Z"),
                "TIMESTAMP_NTZ",
                "without an offset",
            ),
            (
                json!("2026-12-01T00:00:00+01:00"),
                "TIMESTAMP_NTZ",
                "without an offset",
            ),
            (
                json!("1970-01-01T00:00:00.0000001Z"),
                "TIMESTAMP",
                "6 digits",
            ),
            (
                json!("2026-12-01T09:30:00+01:00:30"),
                "TIMESTAMP",
                "with an offset",
            ),
            (
                json!("2026-12-01T09:30:00+01:00:00"),
                "TIMESTAMP",
                "with an offset",
            ),
            (
                json!("2026-12-01T09:30:00+0100"),
                "TIMESTAMP",
                "with an offset",
            ),
            (
                json!("2026-12-01T09:30:00+01"),
                "TIMESTAMP",
                "with an offset",
            ),
            (json!(3_000_000_000_i64), "INT", "outside INT"),
            (json!(1.5), "INT", "a number is not a value of INT"),
            (json!("1.234"), "DECIMAL(10,2)", "does not fit"),
            (json!("123456789.1"), "DECIMAL(10,2)", "does not fit"),
            (json!("1e3"), "DECIMAL(10,2)", "not a decimal"),
            (json!(1), "DECIMAL(39,0)", "precision is 1 to 38"),
            (json!(1), "STRING", "a number is not a value of STRING"),
            (json!(1), "MAP<STRING,INT>", "not a parameter type"),
            (
                json!([1]),
                "ARRAY<ARRAY<ARRAY<ARRAY<ARRAY<INT>>>>>",
                "nests at most",
            ),
        ] {
            let got = t(value, kind);
            assert!(
                got.as_ref().is_err_and(|e| e.contains(says)),
                "{kind}: {got:?}, wanted {says}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_refused_value_is_not_answered_back() {
        let t = |value: Value, kind: &str| one(json!({"value": value, "type": kind}));
        let secret = "s3cr3t-0123456789";
        for (value, kind) in [
            (json!(secret), "DATE"),
            (json!(secret), "TIMESTAMP"),
            (json!(secret), "TIMESTAMP_NTZ"),
            (json!(secret), "DECIMAL(10,2)"),
            (json!(secret.repeat(5)), "DECIMAL(10,2)"),
            (json!(3_000_000_123_i64), "INT"),
        ] {
            let got = t(value, kind);
            assert!(
                got.as_ref()
                    .is_err_and(|e| !e.contains(secret) && !e.contains("3000000123")),
                "{kind}: {got:?}"
            );
        }
        let got = one(json!(u64::MAX));
        assert!(
            got.as_ref()
                .is_err_and(|e| !e.contains(&u64::MAX.to_string())),
            "{got:?}"
        );
    }

    #[test]
    fn the_shape_names_and_limits_are_checked() -> Result<(), String> {
        assert!(named(json!({"p": {"value": 1}})).is_err_and(|e| e.contains("Parameter `p`")));
        assert!(named(json!({"p": {"value": 1, "type": "INT", "x": 1}})).is_err());
        assert!(named(json!({"1p": 1})).is_err_and(|e| e.contains("not a name")));
        assert!(named(json!({"a-b": 1})).is_err_and(|e| e.contains("not a name")));
        assert!(named(json!({"_ok9": 1})).is_ok());
        assert_eq!(named(json!({}))?, Parameters::None);
        assert_eq!(named(json!([]))?, Parameters::None);
        assert_eq!(parse(None)?, Parameters::None);

        let positional = named(json!(["a", {"value": "2026-12-01", "type": "DATE"}]))?;
        assert_eq!(
            positional,
            Parameters::Positional(vec![
                ParamValue::String("a".into()),
                ParamValue::Date(20_788)
            ])
        );
        assert!(
            named(json!([1, "x", {"value": true}])).is_err_and(|e| e.starts_with("Parameter 3:"))
        );

        let many: Map<String, Value> = (0..=MAX_PARAMETERS)
            .map(|i| (format!("p{i}"), json!(i)))
            .collect();
        assert!(named(Value::Object(many)).is_err_and(|e| e.contains("at most 256 parameters")));
        let long = vec![json!(1); MAX_VALUES];
        assert!(named(json!({"p": long})).is_err_and(|e| e.contains("at most 10000 values")));
        let fits = vec![json!(1); MAX_VALUES - 1];
        assert!(named(json!({"p": fits})).is_ok());
        Ok(())
    }
}
