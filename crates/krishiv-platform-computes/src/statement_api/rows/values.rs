// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Converting Arrow values to the cells of a row.

use super::*;

/// A top-level cell: nested values as JSON text, 64-bit integers as strings.
pub(super) fn top_value(
    a: &dyn Array,
    i: usize,
    zone: Option<&Zone>,
    s: &Shown,
) -> Result<Value, RowError> {
    if a.is_null(i) {
        return Ok(Value::Null);
    }
    if is_nested(a.data_type()) {
        let mut text = String::new();
        nested(a, i, zone, s, &mut text)?;
        Ok(Value::String(text))
    } else {
        value(a, i, zone, s, false)
    }
}

fn is_nested(t: &DataType) -> bool {
    matches!(
        t,
        DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(..)
            | DataType::Struct(_)
            | DataType::Map(..)
    )
}

fn json_text(v: &impl serde::Serialize, out: &mut String) -> Result<(), RowError> {
    out.push_str(
        &serde_json::to_string(v).map_err(|e| broken("a nested value could not be written", &e))?,
    );
    Ok(())
}

/// A nested value's JSON text in the value's own order: a struct's fields as declared and a map's entries as
/// stored, equal names kept (a JSON object built as a map would sort and merge them).
fn nested(
    a: &dyn Array,
    i: usize,
    zone: Option<&Zone>,
    s: &Shown,
    out: &mut String,
) -> Result<(), RowError> {
    if a.is_null(i) {
        out.push_str("null");
        return Ok(());
    }
    match a.data_type() {
        DataType::List(_) => {
            let l = a.as_list_opt::<i32>().ok_or_else(|| wrong(a))?;
            items(l.value(i).as_ref(), s.element(), out)
        }
        DataType::LargeList(_) => {
            let l = a.as_list_opt::<i64>().ok_or_else(|| wrong(a))?;
            items(l.value(i).as_ref(), s.element(), out)
        }
        DataType::FixedSizeList(..) => {
            let l = a.as_fixed_size_list_opt().ok_or_else(|| wrong(a))?;
            items(l.value(i).as_ref(), s.element(), out)
        }
        DataType::Struct(fields) => {
            let st = a.as_struct_opt().ok_or_else(|| wrong(a))?;
            out.push('{');
            for (n, (f, c)) in fields.iter().zip(st.columns()).enumerate() {
                if n > 0 {
                    out.push(',');
                }
                json_text(f.name(), out)?;
                out.push(':');
                let inner = zone_of(c.data_type());
                nested(c.as_ref(), i, inner.as_ref(), s.field(n), out)?;
            }
            out.push('}');
            Ok(())
        }
        DataType::Map(..) => {
            let m = a.as_map_opt().ok_or_else(|| wrong(a))?;
            let entries = m.value(i);
            let (keys, values) = (entries.column(0), entries.column(1));
            let (kz, vz) = (zone_of(keys.data_type()), zone_of(values.data_type()));
            out.push('{');
            for j in 0..entries.len() {
                if j > 0 {
                    out.push(',');
                }
                let mut key = String::new();
                nested(keys.as_ref(), j, kz.as_ref(), s.key(), &mut key)?;
                // A key's text: a string key as itself, any other as its JSON text.
                match serde_json::from_str::<Value>(&key) {
                    Ok(Value::String(k)) => json_text(&k, out)?,
                    _ => json_text(&key, out)?,
                }
                out.push(':');
                nested(values.as_ref(), j, vz.as_ref(), s.value(), out)?;
            }
            out.push('}');
            Ok(())
        }
        _ => json_text(&value(a, i, zone, s, true)?, out),
    }
}

fn items(list: &dyn Array, s: &Shown, out: &mut String) -> Result<(), RowError> {
    let zone = zone_of(list.data_type());
    out.push('[');
    for j in 0..list.len() {
        if j > 0 {
            out.push(',');
        }
        nested(list, j, zone.as_ref(), s, out)?;
    }
    out.push(']');
    Ok(())
}

fn prim<T: ArrowPrimitiveType>(a: &dyn Array) -> Result<&PrimitiveArray<T>, RowError> {
    a.as_primitive_opt::<T>().ok_or_else(|| wrong(a))
}

fn wrong(a: &dyn Array) -> RowError {
    broken("a column's values are not its type", a.data_type())
}

fn int(v: impl Into<i128>, nested: bool) -> Value {
    let v: i128 = v.into();
    if nested {
        i64::try_from(v)
            .map(Value::from)
            .or_else(|_| u64::try_from(v).map(Value::from))
            .unwrap_or_else(|_| Value::String(v.to_string()))
    } else {
        Value::String(v.to_string())
    }
}

fn float(v: f64) -> Value {
    Number::from_f64(v).map_or_else(
        || {
            Value::String(
                if v.is_nan() {
                    "NaN"
                } else if v > 0.0 {
                    "Infinity"
                } else {
                    "-Infinity"
                }
                .to_owned(),
            )
        },
        Value::Number,
    )
}

/// A `f32` as the shortest decimal that reads back as it (`0.1`, not `0.10000000149011612`).
fn float32(v: f32) -> Value {
    if v.is_finite() {
        format!("{v}").parse::<f64>().map_or(Value::Null, float)
    } else {
        float(f64::from(v))
    }
}

fn decimal<T: DecimalType>(a: &dyn Array, i: usize, p: u8, s: i8) -> Result<Value, RowError> {
    Ok(Value::String(T::format_decimal(
        prim::<T>(a)?.value(i),
        p,
        s,
    )))
}

fn fraction(nanos: i32) -> String {
    if nanos == 0 {
        return String::new();
    }
    let digits = format!("{nanos:09}");
    format!(".{}", digits.trim_end_matches('0'))
}

fn datetime(dt: DateTime) -> String {
    format!(
        "{} {:02}:{:02}:{:02}{}",
        dt.date(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        fraction(dt.subsec_nanosecond())
    )
}

fn time(t: Time) -> String {
    format!(
        "{:02}:{:02}:{:02}{}",
        t.hour(),
        t.minute(),
        t.second(),
        fraction(t.subsec_nanosecond())
    )
}

fn out_of_range(what: &str) -> RowError {
    RowError::NotShown(format!(
        "a {what} of the result is outside the years -9999 to 9999 the page shows"
    ))
}

fn timestamp(unit: TimeUnit, v: i64, zone: Option<&Zone>) -> Result<Value, RowError> {
    let ts = match unit {
        TimeUnit::Second => Timestamp::from_second(v),
        TimeUnit::Millisecond => Timestamp::from_millisecond(v),
        TimeUnit::Microsecond => Timestamp::from_microsecond(v),
        TimeUnit::Nanosecond => {
            Ok(Timestamp::from_nanosecond(i128::from(v)).map_err(|_| out_of_range("timestamp"))?)
        }
    }
    .map_err(|_| out_of_range("timestamp"))?;
    Ok(Value::String(match zone {
        Some(Some(tz)) => datetime(ts.to_zoned(tz.clone()).datetime()),
        Some(None) => format!("{}Z", datetime(ts.to_zoned(TimeZone::UTC).datetime())),
        None => datetime(ts.to_zoned(TimeZone::UTC).datetime()),
    }))
}

fn value(
    a: &dyn Array,
    i: usize,
    zone: Option<&Zone>,
    s: &Shown,
    nested: bool,
) -> Result<Value, RowError> {
    if a.is_null(i) {
        return Ok(Value::Null);
    }
    Ok(match a.data_type() {
        DataType::Null => Value::Null,
        DataType::Boolean => Value::Bool(a.as_boolean_opt().ok_or_else(|| wrong(a))?.value(i)),
        DataType::Int8 => Value::from(prim::<Int8Type>(a)?.value(i)),
        DataType::Int16 => Value::from(prim::<Int16Type>(a)?.value(i)),
        DataType::Int32 => Value::from(prim::<Int32Type>(a)?.value(i)),
        DataType::UInt8 => Value::from(prim::<UInt8Type>(a)?.value(i)),
        DataType::UInt16 => Value::from(prim::<UInt16Type>(a)?.value(i)),
        DataType::Int64 => int(prim::<Int64Type>(a)?.value(i), nested),
        DataType::UInt32 => int(prim::<UInt32Type>(a)?.value(i), nested),
        DataType::UInt64 => int(prim::<UInt64Type>(a)?.value(i), nested),
        DataType::Float16 => float32(prim::<Float16Type>(a)?.value(i).to_f32()),
        DataType::Float32 => float32(prim::<Float32Type>(a)?.value(i)),
        DataType::Float64 => float(prim::<Float64Type>(a)?.value(i)),
        DataType::Decimal32(p, s) => decimal::<Decimal32Type>(a, i, *p, *s)?,
        DataType::Decimal64(p, s) => decimal::<Decimal64Type>(a, i, *p, *s)?,
        DataType::Decimal128(p, s) => decimal::<Decimal128Type>(a, i, *p, *s)?,
        DataType::Decimal256(p, s) => decimal::<Decimal256Type>(a, i, *p, *s)?,
        DataType::Utf8 => Value::from(a.as_string_opt::<i32>().ok_or_else(|| wrong(a))?.value(i)),
        DataType::LargeUtf8 => {
            Value::from(a.as_string_opt::<i64>().ok_or_else(|| wrong(a))?.value(i))
        }
        DataType::Utf8View => Value::from(a.as_string_view_opt().ok_or_else(|| wrong(a))?.value(i)),
        DataType::Binary => base64_text(a.as_binary_opt::<i32>().ok_or_else(|| wrong(a))?.value(i)),
        DataType::LargeBinary => {
            base64_text(a.as_binary_opt::<i64>().ok_or_else(|| wrong(a))?.value(i))
        }
        DataType::BinaryView => {
            base64_text(a.as_binary_view_opt().ok_or_else(|| wrong(a))?.value(i))
        }
        DataType::FixedSizeBinary(_) => base64_text(
            a.as_fixed_size_binary_opt()
                .ok_or_else(|| wrong(a))?
                .value(i),
        ),
        DataType::Date32 => {
            let days = prim::<Date32Type>(a)?.value(i);
            Value::String(
                epoch()
                    .checked_add(SignedDuration::from_hours(i64::from(days) * 24))
                    .map_err(|_| out_of_range("date"))?
                    .to_string(),
            )
        }
        DataType::Date64 => {
            let ms = prim::<Date64Type>(a)?.value(i);
            Value::String(
                Timestamp::from_millisecond(ms)
                    .map_err(|_| out_of_range("date"))?
                    .to_zoned(TimeZone::UTC)
                    .date()
                    .to_string(),
            )
        }
        DataType::Timestamp(unit, _) => {
            let v = match unit {
                TimeUnit::Second => prim::<TimestampSecondType>(a)?.value(i),
                TimeUnit::Millisecond => prim::<TimestampMillisecondType>(a)?.value(i),
                TimeUnit::Microsecond => prim::<TimestampMicrosecondType>(a)?.value(i),
                TimeUnit::Nanosecond => prim::<TimestampNanosecondType>(a)?.value(i),
            };
            timestamp(*unit, v, zone)?
        }
        DataType::Time32(unit) => {
            let v = match unit {
                TimeUnit::Second => i64::from(prim::<Time32SecondType>(a)?.value(i)) * 1000,
                _ => i64::from(prim::<Time32MillisecondType>(a)?.value(i)),
            };
            time_of(SignedDuration::from_millis(v))?
        }
        DataType::Time64(unit) => {
            let d = match unit {
                TimeUnit::Nanosecond => {
                    SignedDuration::from_nanos(prim::<Time64NanosecondType>(a)?.value(i))
                }
                _ => SignedDuration::from_micros(prim::<Time64MicrosecondType>(a)?.value(i)),
            };
            time_of(d)?
        }
        DataType::Interval(IntervalUnit::YearMonth) => Value::String(year_month_text(
            prim::<IntervalYearMonthType>(a)?.value(i),
            s.year_month(),
        )),
        DataType::Duration(TimeUnit::Microsecond) => Value::String(day_time_text(
            prim::<DurationMicrosecondType>(a)?.value(i),
            s.day_time(),
        )),
        DataType::Interval(IntervalUnit::MonthDayNano) => {
            Value::String(calendar_text(prim::<IntervalMonthDayNanoType>(a)?.value(i)))
        }
        other => {
            return Err(RowError::NotShown(format!(
                "a result value has the type {other}; the page cannot show it"
            )));
        }
    })
}

fn base64_text(bytes: &[u8]) -> Value {
    Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn epoch() -> Date {
    Date::constant(1970, 1, 1)
}

fn time_of(d: SignedDuration) -> Result<Value, RowError> {
    Time::midnight()
        .checked_add(d)
        .ok()
        .filter(|_| !d.is_negative() && d < SignedDuration::from_hours(24))
        .map(|t| Value::String(time(t)))
        .ok_or_else(|| RowError::NotShown("a time of the result is outside one day".to_owned()))
}
