// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The shown type of a column and its Spark type name.

use super::*;

/// What a column's Spark type says beyond its Arrow type; [`Shown::Arrow`] when nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(in crate::statement_api) enum Shown {
    /// Nothing more: the Arrow type says it all.
    Arrow,
    /// A year-month interval's fields (0 YEAR, 1 MONTH).
    YearMonth { start: u8, end: u8 },
    /// A day-time interval's fields (0 DAY, 1 HOUR, 2 MINUTE, 3 SECOND).
    DayTime { start: u8, end: u8 },
    /// A time's digits of a second.
    Time { precision: u8 },
    /// A string's collation (not the default `UTF8_BINARY`).
    Collated { collation: String },
    /// An array's element.
    Array { element: Box<Shown> },
    /// A struct's fields, in order.
    Struct { fields: Vec<Shown> },
    /// A map's key and value.
    Map { key: Box<Shown>, value: Box<Shown> },
}

static ARROW: Shown = Shown::Arrow;

/// Spark's field names: year-month, then day-time.
pub(super) const YM: [&str; 2] = ["year", "month"];
pub(super) const DT: [&str; 4] = ["day", "hour", "minute", "second"];

/// A field code as the engine sends it, if it is one of `n`.
fn code(v: Option<i32>, default: u8, n: usize) -> Option<u8> {
    u8::try_from(v.unwrap_or(i32::from(default)))
        .ok()
        .filter(|c| usize::from(*c) < n)
}

impl Shown {
    pub(super) fn of(t: &proto::DataType) -> Self {
        let shown = if let Some(s) = &t.string {
            let named = !s.collation.is_empty() && s.collation != "UTF8_BINARY";
            let plain = s.collation.len() <= 128
                && s.collation
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if named && plain {
                Self::Collated {
                    collation: s.collation.clone(),
                }
            } else {
                Self::Arrow
            }
        } else if let Some(i) = &t.year_month_interval {
            match (
                code(i.start_field, 0, YM.len()),
                code(i.end_field, 1, YM.len()),
            ) {
                (Some(start), Some(end)) if start <= end => Self::YearMonth { start, end },
                _ => Self::Arrow,
            }
        } else if let Some(i) = &t.day_time_interval {
            match (
                code(i.start_field, 0, DT.len()),
                code(i.end_field, 3, DT.len()),
            ) {
                (Some(start), Some(end)) if start <= end => Self::DayTime { start, end },
                _ => Self::Arrow,
            }
        } else if let Some(time) = &t.time {
            code(time.precision, 6, 10).map_or(Self::Arrow, |precision| Self::Time { precision })
        } else if let Some(a) = &t.array {
            Self::Array {
                element: Box::new(a.element_type.as_deref().map_or(Self::Arrow, Self::of)),
            }
        } else if let Some(s) = &t.r#struct {
            Self::Struct {
                fields: s
                    .fields
                    .iter()
                    .map(|f| f.data_type.as_deref().map_or(Self::Arrow, Self::of))
                    .collect(),
            }
        } else if let Some(m) = &t.map {
            Self::Map {
                key: Box::new(m.key_type.as_deref().map_or(Self::Arrow, Self::of)),
                value: Box::new(m.value_type.as_deref().map_or(Self::Arrow, Self::of)),
            }
        } else {
            Self::Arrow
        };
        shown.simplified()
    }

    /// A type that says what its Arrow type alone is shown as (`interval year to month`, `interval day to second`,
    /// `time(6)`), or a nested one that says nothing more of any part, is [`Shown::Arrow`]: what is stored stays
    /// small, so a wide result keeps the types that do say more.
    pub(super) fn simplified(self) -> Self {
        let arrow = |s: &Self| *s == Self::Arrow;
        match &self {
            Self::YearMonth { start: 0, end: 1 }
            | Self::DayTime { start: 0, end: 3 }
            | Self::Time { precision: 6 } => Self::Arrow,
            Self::Array { element } if arrow(element) => Self::Arrow,
            Self::Struct { fields } if fields.iter().all(arrow) => Self::Arrow,
            Self::Map { key, value } if arrow(key) && arrow(value) => Self::Arrow,
            _ => self,
        }
    }

    pub(super) fn element(&self) -> &Self {
        match self {
            Self::Array { element } => element,
            _ => &ARROW,
        }
    }

    pub(super) fn field(&self, k: usize) -> &Self {
        match self {
            Self::Struct { fields } => fields.get(k).unwrap_or(&ARROW),
            _ => &ARROW,
        }
    }

    pub(super) fn key(&self) -> &Self {
        match self {
            Self::Map { key, .. } => key,
            _ => &ARROW,
        }
    }

    pub(super) fn value(&self) -> &Self {
        match self {
            Self::Map { value, .. } => value,
            _ => &ARROW,
        }
    }

    /// A year-month interval's fields; without them (or a stored pair that does not read), Spark's default for the
    /// Arrow type, YEAR TO MONTH.
    pub(super) fn year_month(&self) -> (usize, usize) {
        match self {
            Self::YearMonth { start, end } if start <= end && usize::from(*end) < YM.len() => {
                (usize::from(*start), usize::from(*end))
            }
            _ => (0, 1),
        }
    }

    /// A day-time interval's fields; without them, Spark's default for the Arrow type, DAY TO SECOND.
    pub(super) fn day_time(&self) -> (usize, usize) {
        match self {
            Self::DayTime { start, end } if start <= end && usize::from(*end) < DT.len() => {
                (usize::from(*start), usize::from(*end))
            }
            _ => (0, 3),
        }
    }
}

fn interval_name(names: &[&str], (start, end): (usize, usize)) -> String {
    let name = |k: usize| names.get(k).copied().unwrap_or_default();
    if start == end {
        format!("interval {}", name(start))
    } else {
        format!("interval {} to {}", name(start), name(end))
    }
}

/// The Spark SQL type name of an Arrow type and what the result's types say more of it.
pub(super) fn type_name(t: &DataType, s: &Shown) -> Result<String, RowError> {
    Ok(match t {
        DataType::Null => "void".to_owned(),
        DataType::Boolean => "boolean".to_owned(),
        DataType::Int8 => "tinyint".to_owned(),
        DataType::Int16 | DataType::UInt8 => "smallint".to_owned(),
        DataType::Int32 | DataType::UInt16 => "int".to_owned(),
        DataType::Int64 | DataType::UInt32 => "bigint".to_owned(),
        DataType::UInt64 => "decimal(20,0)".to_owned(),
        DataType::Float16 | DataType::Float32 => "float".to_owned(),
        DataType::Float64 => "double".to_owned(),
        DataType::Decimal32(p, s)
        | DataType::Decimal64(p, s)
        | DataType::Decimal128(p, s)
        | DataType::Decimal256(p, s) => format!("decimal({p},{s})"),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => match s {
            Shown::Collated { collation } => format!("string collate {collation}"),
            _ => "string".to_owned(),
        },
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => "binary".to_owned(),
        DataType::Date32 | DataType::Date64 => "date".to_owned(),
        DataType::Timestamp(_, Some(_)) => "timestamp".to_owned(),
        DataType::Timestamp(_, None) => "timestamp_ntz".to_owned(),
        DataType::Time32(_) | DataType::Time64(_) if let Shown::Time { precision } = s => {
            format!("time({precision})")
        }
        // Spark reads the engine's `Time64(Nanosecond)` as `time(6)` (`ArrowUtils.fromArrowType`, 4.2.0 executed)
        // and no other time unit; the engine sends no other, so every time unit is named as that one.
        DataType::Time32(_) | DataType::Time64(_) => "time(6)".to_owned(),
        DataType::Interval(IntervalUnit::YearMonth) => interval_name(&YM, s.year_month()),
        DataType::Duration(TimeUnit::Microsecond) => interval_name(&DT, s.day_time()),
        DataType::Interval(IntervalUnit::MonthDayNano) => "interval".to_owned(),
        DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) => {
            format!("array<{}>", type_name(f.data_type(), s.element())?)
        }
        DataType::Struct(fields) => format!(
            "struct<{}>",
            fields
                .iter()
                .enumerate()
                .map(|(k, f)| Ok(format!(
                    "{}:{}",
                    f.name(),
                    type_name(f.data_type(), s.field(k))?
                )))
                .collect::<Result<Vec<_>, RowError>>()?
                .join(",")
        ),
        DataType::Map(entries, _) => {
            let (key, value) = map_fields(entries)?;
            format!(
                "map<{},{}>",
                type_name(key.data_type(), s.key())?,
                type_name(value.data_type(), s.value())?
            )
        }
        DataType::Dictionary(..) | DataType::RunEndEncoded(..) => {
            return Err(RowError::NotShown(format!(
                "a result column is encoded ({t}); the page cannot show it"
            )));
        }
        other => {
            return Err(RowError::NotShown(format!(
                "a result column has the type {other}; the page cannot show it"
            )));
        }
    })
}

fn map_fields(entries: &Field) -> Result<(&Field, &Field), RowError> {
    match entries.data_type() {
        DataType::Struct(kv) if kv.len() == 2 => Ok((&kv[0], &kv[1])),
        other => Err(broken("a map's entries are not a key and a value", other)),
    }
}

/// A timestamp column's zone (its own, the session's): `Some(None)` for a name neither IANA nor an offset, shown in
/// UTC with a `Z` (never a wrong local time); `None` for a column without a zone.
pub(super) fn zone_of(t: &DataType) -> Option<Zone> {
    match t {
        DataType::Timestamp(_, Some(name)) => Some(
            TimeZone::get(name)
                .ok()
                .or_else(|| fixed_offset(name).map(TimeZone::fixed)),
        ),
        _ => None,
    }
}

/// A column's zone: `None` is a name not found.
pub(super) type Zone = Option<TimeZone>;

/// An offset as Java's `ZoneId` reads one: `+H`, `+HH`, `+HH:MM` or `+HHMM` (or `-`), alone or after `UTC`, `GMT`
/// or `UT` (`GMT+8`, `UTC+05:30`).
pub(super) fn fixed_offset(name: &str) -> Option<Offset> {
    if !name.is_ascii() {
        return None;
    }
    let name = ["UTC", "GMT", "UT"]
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .unwrap_or(name);
    let (sign, rest) = match name.as_bytes().first()? {
        b'+' => (1, &name[1..]),
        b'-' => (-1, &name[1..]),
        _ => return None,
    };
    let (hours, minutes) = match rest.split_once(':') {
        Some((h, m)) if m.len() == 2 => (h, m),
        Some(_) => return None,
        None if rest.len() == 4 => rest.split_at(2),
        None => (rest, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if !(1..=2).contains(&hours.len()) || !digits(hours) || !digits(minutes) {
        return None;
    }
    let hours: i32 = hours.parse().ok()?;
    let minutes: i32 = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    if hours > 18 || minutes > 59 {
        return None;
    }
    Offset::from_seconds(sign * (hours * 3600 + minutes * 60)).ok()
}
