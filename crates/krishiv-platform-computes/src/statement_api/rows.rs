// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One engine batch (`ExecutePlanResponse.ArrowBatch`: an Arrow IPC stream, its schema and one batch) as a result
//! page's columns and JSON rows (the JSON page): a column's `type` is the Spark SQL type name; 64-bit integers,
//! decimals, dates, times, timestamps and intervals are strings as Spark casts them to a string (a timestamp in the
//! column's time zone, the session's; a fraction of a second without its trailing zeros); doubles are JSON numbers
//! (`NaN` and the infinities as Spark's strings); binary is base64; a nested value (array, struct, map) is its JSON
//! text, integers inside it as numbers.
//!
//! What Arrow does not carry (an interval's fields, a time's precision, a string's collation) comes from the
//! result's Spark schema ([`ResultTypes`], `ExecutePlanResponse.schema`, sent once in the first response): the
//! first page reads it, the statement's row keeps it for the later pages. Without it a column reads as Spark reads
//! its Arrow type (`interval year to month`, `interval day to second`, `time(6)`). Types that say nothing more than
//! the Arrow types, or whose JSON passes [`STORED_TYPES_MAX`], are not kept, and every page names its columns from
//! the Arrow types alone (the same names on every page).
//!
//! A type the page does not show (unions, encoded columns), or a value outside what it shows (a date or timestamp
//! outside the years -9999 to 9999, a time outside one day), is [`RowError::NotShown`], naming the type; a batch
//! that does not read as its schema says is [`RowError::Broken`].
//!
//! Each row carries its size: the bytes of its JSON text, what the page's byte limits count. **Rows are never
//! logged** (rule 5): errors name types and positions, never a value.

use std::io::Cursor;

use arrow_array::cast::AsArray;
use arrow_array::types::{
    Date32Type, Date64Type, Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type,
    DecimalType, DurationMicrosecondType, Float16Type, Float32Type, Float64Type, Int8Type,
    Int16Type, Int32Type, Int64Type, IntervalMonthDayNano, IntervalMonthDayNanoType,
    IntervalYearMonthType, Time32MillisecondType, Time32SecondType, Time64MicrosecondType,
    Time64NanosecondType, TimestampMicrosecondType, TimestampMillisecondType,
    TimestampNanosecondType, TimestampSecondType, UInt8Type, UInt16Type, UInt32Type, UInt64Type,
};
use arrow_array::{Array, ArrowPrimitiveType, PrimitiveArray, RecordBatch};
use arrow_ipc::reader::StreamReader;
use arrow_schema::{DataType, Field, IntervalUnit, SchemaRef, TimeUnit};
use base64::Engine as _;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_engine_client::proto;
use krishiv_platform_types::log::Cause;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use super::engine::Column;

/// Why a row cannot be shown. Neither names a value (rule 5).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum RowError {
    /// A type, or a value of a type, the page does not show: the text names the type. A definite answer (`422`).
    #[error("{0}")]
    NotShown(String),
    /// The batch does not read as its schema says: not an answer of the engine's (`503`).
    #[error("{}", .0.as_str())]
    Broken(Cause),
}

/// The result's Spark types, one per column, as the engine's schema states them: kept as JSON on the statement's
/// row between pages (types only, never a value).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResultTypes(Vec<Shown>);

/// The most bytes of compact JSON the result's types take to be kept: the stored column holds 256 KiB of
/// `jsonb` text, which prints a space after each `:` and `,`, so at most about twice the compact size.
pub const STORED_TYPES_MAX: usize = 96 << 10;

impl ResultTypes {
    /// The schema's columns: a schema is a struct of them; any other type has no columns to say more of. None
    /// when they say nothing more than the Arrow types, or their JSON passes [`STORED_TYPES_MAX`]: the pages then
    /// read the Arrow types alone, the first page as the later ones.
    #[must_use]
    pub fn of(schema: &proto::DataType) -> Self {
        let shown: Vec<Shown> = schema.r#struct.as_ref().map_or_else(Vec::new, |s| {
            s.fields
                .iter()
                .map(|f| f.data_type.as_deref().map_or(Shown::Arrow, Shown::of))
                .collect()
        });
        if shown.iter().all(|s| *s == Shown::Arrow) {
            return Self::default();
        }
        let size = serde_json::to_vec(&shown).map_or(usize::MAX, |v| v.len());
        if size > STORED_TYPES_MAX {
            return Self::default();
        }
        Self(shown)
    }

    /// As stored on the statement's row; `None` when there is nothing to keep (no column says more than its Arrow
    /// type).
    #[must_use]
    pub fn to_value(&self) -> Option<Value> {
        if self.0.is_empty() {
            return None;
        }
        serde_json::to_value(self).ok()
    }

    /// From the statement's row; a value that does not read is none (the columns then read as their Arrow types).
    #[must_use]
    pub fn from_value(v: &Value) -> Option<Self> {
        Self::deserialize(v).ok()
    }
}

/// What a column's Spark type says beyond its Arrow type; [`Shown::Arrow`] when nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(super) enum Shown {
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
const YM: [&str; 2] = ["year", "month"];
const DT: [&str; 4] = ["day", "hour", "minute", "second"];

/// A field code as the engine sends it, if it is one of `n`.
fn code(v: Option<i32>, default: u8, n: usize) -> Option<u8> {
    u8::try_from(v.unwrap_or(i32::from(default)))
        .ok()
        .filter(|c| usize::from(*c) < n)
}

impl Shown {
    fn of(t: &proto::DataType) -> Self {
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
    fn simplified(self) -> Self {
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

    fn element(&self) -> &Self {
        match self {
            Self::Array { element } => element,
            _ => &ARROW,
        }
    }

    fn field(&self, k: usize) -> &Self {
        match self {
            Self::Struct { fields } => fields.get(k).unwrap_or(&ARROW),
            _ => &ARROW,
        }
    }

    fn key(&self) -> &Self {
        match self {
            Self::Map { key, .. } => key,
            _ => &ARROW,
        }
    }

    fn value(&self) -> &Self {
        match self {
            Self::Map { value, .. } => value,
            _ => &ARROW,
        }
    }

    /// A year-month interval's fields; without them (or a stored pair that does not read), Spark's default for the
    /// Arrow type, YEAR TO MONTH.
    fn year_month(&self) -> (usize, usize) {
        match self {
            Self::YearMonth { start, end } if start <= end && usize::from(*end) < YM.len() => {
                (usize::from(*start), usize::from(*end))
            }
            _ => (0, 1),
        }
    }

    /// A day-time interval's fields; without them, Spark's default for the Arrow type, DAY TO SECOND.
    fn day_time(&self) -> (usize, usize) {
        match self {
            Self::DayTime { start, end } if start <= end && usize::from(*end) < DT.len() => {
                (usize::from(*start), usize::from(*end))
            }
            _ => (0, 3),
        }
    }
}

/// One response's batches, read; rows are converted one at a time ([`Batch::row`]), so a page converts only the
/// rows it shows and a batch's row count costs nothing until a row is asked for.
#[derive(Debug, Default)]
pub(super) struct Batch {
    /// The columns, from the batch's schema and the result's types.
    pub columns: Vec<Column>,
    batches: Vec<RecordBatch>,
    /// The stream's schema, which a stream without a batch has too.
    schema: Option<SchemaRef>,
    /// Each column's zone ([`zone_of`]), the same for every batch of the stream.
    zones: Vec<Option<Zone>>,
    /// Each column's Spark type beyond its Arrow type.
    shown: Vec<Shown>,
}

impl Batch {
    /// The rows of all the stream's batches.
    pub(super) fn len(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }

    /// The rows `from..to` as batches, sharing the stream's memory; one empty batch when there is none.
    pub(super) fn slice(&self, from: usize, to: usize) -> Vec<RecordBatch> {
        let mut start = 0;
        let mut out = Vec::new();
        for batch in &self.batches {
            let end = start + batch.num_rows();
            let (first, last) = (from.max(start), to.min(end));
            if first < last {
                out.push(batch.slice(first - start, last - first));
            }
            start = end;
        }
        if out.is_empty() {
            out.extend(self.schema.clone().map(RecordBatch::new_empty));
        }
        out
    }

    /// Row `k`'s values in column order and the bytes of its JSON text; `None` past the last row.
    pub(super) fn row(&self, mut k: usize) -> Option<Result<(Vec<Value>, u64), RowError>> {
        let batch = self.batches.iter().find(|b| {
            let here = k < b.num_rows();
            if !here {
                k -= b.num_rows();
            }
            here
        })?;
        Some(row_of(batch, k, &self.zones, &self.shown))
    }
}

/// What does not read, and only the length of the reader's own text: it can hold a value.
fn broken(what: &'static str, e: &impl std::fmt::Display) -> RowError {
    RowError::Broken(Cause::new(what).words(": ").length_of(&e.to_string()))
}

/// Reads one IPC stream (one or more batches of one schema; none is a schema alone), its columns typed by `types`
/// when they are the stream's (one per column), else by their Arrow types alone.
pub(super) fn decode(ipc: &[u8], types: Option<&ResultTypes>) -> Result<Batch, RowError> {
    let reader = StreamReader::try_new(Cursor::new(ipc), None)
        .map_err(|e| broken("the batch is not an Arrow IPC stream", &e))?;
    let schema = reader.schema();
    let shown = match types {
        Some(t) if t.0.len() == schema.fields().len() => t.0.clone(),
        _ => vec![Shown::Arrow; schema.fields().len()],
    };
    let columns = schema
        .fields()
        .iter()
        .zip(&shown)
        .map(|(f, s)| {
            Ok(Column {
                name: f.name().clone(),
                type_name: type_name(f.data_type(), s)?,
                nullable: f.is_nullable(),
            })
        })
        .collect::<Result<Vec<_>, RowError>>()?;
    let zones = schema
        .fields()
        .iter()
        .map(|f| zone_of(f.data_type()))
        .collect();
    let batches = reader
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| broken("the batch could not be read", &e))?;
    Ok(Batch {
        columns,
        batches,
        schema: Some(schema),
        zones,
        shown,
    })
}

/// Reads one IPC stream and converts every row of it as a page does: the rows and the bytes of their JSON text.
/// For the benchmarks only (feature `bench`); the statement path calls [`decode`] and [`Batch::row`] itself. The
/// error is a [`RowError`]'s text, which never names a value.
///
/// # Errors
/// The text of the first [`RowError`].
#[cfg(feature = "bench")]
pub fn convert_all(ipc: &[u8], types: Option<&ResultTypes>) -> Result<(usize, u64), String> {
    let batch = decode(ipc, types).map_err(|e| e.to_string())?;
    let mut bytes = 0_u64;
    for k in 0..batch.len() {
        let Some(row) = batch.row(k) else {
            break;
        };
        let (_, size) = row.map_err(|e| e.to_string())?;
        bytes = bytes.saturating_add(size);
    }
    Ok((batch.len(), bytes))
}

/// Counts the bytes written to it.
struct Counter(u64);

impl std::io::Write for Counter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn row_of(
    batch: &RecordBatch,
    i: usize,
    zones: &[Option<Zone>],
    shown: &[Shown],
) -> Result<(Vec<Value>, u64), RowError> {
    let row = batch
        .columns()
        .iter()
        .zip(zones)
        .zip(shown)
        .map(|((c, zone), s)| top_value(c.as_ref(), i, zone.as_ref(), s))
        .collect::<Result<Vec<_>, RowError>>()?;
    let mut size = Counter(0);
    serde_json::to_writer(&mut size, &row).map_err(|e| broken("a row could not be written", &e))?;
    Ok((row, size.0))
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
fn type_name(t: &DataType, s: &Shown) -> Result<String, RowError> {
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
fn zone_of(t: &DataType) -> Option<Zone> {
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
type Zone = Option<TimeZone>;

/// An offset as Java's `ZoneId` reads one: `+H`, `+HH`, `+HH:MM` or `+HHMM` (or `-`), alone or after `UTC`, `GMT`
/// or `UT` (`GMT+8`, `UTC+05:30`).
fn fixed_offset(name: &str) -> Option<Offset> {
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

/// A top-level cell: nested values as JSON text, 64-bit integers as strings.
fn top_value(a: &dyn Array, i: usize, zone: Option<&Zone>, s: &Shown) -> Result<Value, RowError> {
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
fn year_month_text(months: i32, fields: (usize, usize)) -> String {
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
fn day_time_text(micros: i64, fields: (usize, usize)) -> String {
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
fn calendar_text(v: IntervalMonthDayNano) -> String {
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::builder::{Int32Builder, MapBuilder, StringBuilder};
    use arrow_array::types::Int64Type;
    use arrow_array::{
        Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array,
        Float64Array, Int32Array, Int64Array, ListArray, RecordBatch, StringArray, StructArray,
        Time64MicrosecondArray, TimestampMicrosecondArray,
    };
    use arrow_schema::{DataType, Field, Schema};
    use serde_json::{Value, json};

    use arrow_array::types::IntervalMonthDayNano;
    use krishiv_platform_engine_client::proto;

    use super::{Batch, ResultTypes, RowError, Shown, fixed_offset};

    fn decode(ipc: &[u8]) -> Result<Batch, RowError> {
        super::decode(ipc, None)
    }

    fn top(a: &dyn Array, s: &Shown) -> Result<Value, RowError> {
        super::top_value(a, 0, None, s)
    }

    fn ipc(columns: Vec<(&str, ArrayRef)>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let schema = Arc::new(Schema::new(
            columns
                .iter()
                .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
                .collect::<Vec<_>>(),
        ));
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            columns.into_iter().map(|(_, a)| a).collect(),
        )?;
        let mut out = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema)?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        Ok(out)
    }

    fn one(a: ArrayRef) -> Result<(String, Vec<Value>), Box<dyn std::error::Error>> {
        let b = decode(&ipc(vec![("c", a)])?)?;
        let name = b
            .columns
            .first()
            .map(|c| c.type_name.clone())
            .unwrap_or_default();
        let values = (0..b.len())
            .map(|k| {
                b.row(k)
                    .unwrap_or_else(|| Err(RowError::Broken("no row".into())))
                    .map(|(mut r, _)| r.remove(0))
            })
            .collect::<Result<Vec<_>, RowError>>()?;
        Ok((name, values))
    }

    #[test]
    fn scalars_are_spark_strings_where_json_would_lose_them()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases: Vec<(ArrayRef, &str, Vec<Value>)> = vec![
            (
                Arc::new(Int64Array::from(vec![Some(i64::MAX), None])),
                "bigint",
                vec![json!("9223372036854775807"), Value::Null],
            ),
            (
                Arc::new(Decimal128Array::from(vec![150, -5]).with_precision_and_scale(10, 2)?),
                "decimal(10,2)",
                vec![json!("1.50"), json!("-0.05")],
            ),
            (
                Arc::new(Float64Array::from(vec![1.5, f64::NAN, f64::NEG_INFINITY])),
                "double",
                vec![json!(1.5), json!("NaN"), json!("-Infinity")],
            ),
            (
                Arc::new(Float32Array::from(vec![0.1f32])),
                "float",
                vec![json!(0.1)],
            ),
            (
                Arc::new(BooleanArray::from(vec![true])),
                "boolean",
                vec![json!(true)],
            ),
            (
                Arc::new(BinaryArray::from_vec(vec![b"hi"])),
                "binary",
                vec![json!("aGk=")],
            ),
            (
                Arc::new(Date32Array::from(vec![0, 19_723, -1])),
                "date",
                vec![
                    json!("1970-01-01"),
                    json!("2024-01-01"),
                    json!("1969-12-31"),
                ],
            ),
            (
                Arc::new(Time64MicrosecondArray::from(vec![3_723_500_000])),
                "time(6)",
                vec![json!("01:02:03.5")],
            ),
        ];
        for (array, type_name, values) in cases {
            assert_eq!(one(array)?, (type_name.to_owned(), values));
        }
        Ok(())
    }

    #[test]
    fn timestamps_are_shown_in_their_zone_and_an_unknown_zone_in_utc_with_z()
    -> Result<(), Box<dyn std::error::Error>> {
        // 2024-01-01 00:00:00.120000 UTC
        let v = 1_704_067_200_120_000;
        let at = |tz: Option<&str>| -> ArrayRef {
            Arc::new(TimestampMicrosecondArray::from(vec![v]).with_timezone_opt(tz))
        };
        assert_eq!(
            one(at(None))?,
            (
                "timestamp_ntz".into(),
                vec![json!("2024-01-01 00:00:00.12")]
            )
        );
        assert_eq!(
            one(at(Some("+05:30")))?,
            ("timestamp".into(), vec![json!("2024-01-01 05:30:00.12")])
        );
        assert_eq!(
            one(at(Some("Asia/Kolkata")))?.1,
            vec![json!("2024-01-01 05:30:00.12")],
            "an IANA name: the system's zoneinfo first, the bundled database where the image has none"
        );
        assert_eq!(
            one(at(Some("America/Los_Angeles")))?.1,
            vec![json!("2023-12-31 16:00:00.12")]
        );
        assert_eq!(
            one(at(Some("-0100")))?.1,
            vec![json!("2023-12-31 23:00:00.12")]
        );
        assert_eq!(
            one(at(Some("Not/AZone")))?.1,
            vec![json!("2024-01-01 00:00:00.12Z")]
        );
        // As Java's `ZoneId` reads offsets, alone or after `UTC`, `GMT` or `UT`.
        let offset = |s: i32| jiff::tz::Offset::from_seconds(s).ok();
        for (name, seconds) in [
            ("+05", 5 * 3600),
            ("+5", 5 * 3600),
            ("-0100", -3600),
            ("GMT+8", 8 * 3600),
            ("UTC+05:30", 5 * 3600 + 30 * 60),
            ("UT-03", -3 * 3600),
            ("+18:00", 18 * 3600),
        ] {
            assert_eq!(fixed_offset(name), offset(seconds), "{name}");
        }
        for bad in [
            "05:00",
            // Not ASCII: byte 2 inside a character, never sliced there.
            "+1é0",
            "GMT+é",
            "+05:3",
            "+ab",
            "+19",
            "+05:60",
            "GMT",
            "+123",
            "+05:30:00",
            "GMT8",
            "",
        ] {
            assert_eq!(fixed_offset(bad), None, "{bad}");
        }
        assert_eq!(
            one(at(Some("GMT+8")))?.1,
            vec![json!("2024-01-01 08:00:00.12")]
        );
        Ok(())
    }

    #[test]
    fn nested_values_are_json_text_with_numbers_inside() -> Result<(), Box<dyn std::error::Error>> {
        let list: ArrayRef = Arc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(1), None]),
            None,
        ]));
        assert_eq!(
            one(list)?,
            ("array<bigint>".into(), vec![json!("[1,null]"), Value::Null])
        );
        let strukt: ArrayRef = Arc::new(StructArray::from(vec![
            (
                Arc::new(Field::new("a", DataType::Utf8, true)),
                Arc::new(StringArray::from(vec!["x"])) as ArrayRef,
            ),
            (
                Arc::new(Field::new("b", DataType::Int64, true)),
                Arc::new(Int64Array::from(vec![7])) as ArrayRef,
            ),
        ]));
        assert_eq!(
            one(strukt)?,
            (
                "struct<a:string,b:bigint>".into(),
                vec![json!(r#"{"a":"x","b":7}"#)]
            )
        );
        let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
        map.keys().append_value("k");
        map.values().append_value(1);
        map.append(true)?;
        assert_eq!(
            one(Arc::new(map.finish()))?,
            ("map<string,int>".into(), vec![json!(r#"{"k":1}"#)])
        );
        Ok(())
    }

    #[test]
    fn a_row_carries_its_json_size_and_an_unshown_type_is_named()
    -> Result<(), Box<dyn std::error::Error>> {
        let b = decode(&ipc(vec![(
            "s",
            Arc::new(StringArray::from(vec!["abc"])) as ArrayRef,
        )])?)?;
        assert_eq!(b.len(), 1);
        assert_eq!(b.row(0), Some(Ok((vec![json!("abc")], 7))), r#"["abc"]"#);
        assert_eq!(b.row(1), None);
        let day_time: ArrayRef = Arc::new(arrow_array::IntervalDayTimeArray::from(vec![
            arrow_array::types::IntervalDayTime::new(1, 2),
        ]));
        let e = decode(&ipc(vec![("i", day_time)])?).err();
        assert!(
            matches!(&e, Some(RowError::NotShown(m)) if m.contains("Interval(DayTime)")),
            "{e:?}"
        );
        assert!(matches!(decode(b"nope").err(), Some(RowError::Broken(_))));
        Ok(())
    }

    #[test]
    fn every_shown_type_has_its_spark_name_and_value() -> Result<(), Box<dyn std::error::Error>> {
        use arrow_array::ArrowPrimitiveType;
        use arrow_array::types::Int32Type;
        use arrow_array::types::{Decimal256Type, Float16Type, UInt64Type};
        use arrow_array::{
            BinaryViewArray, Date64Array, Decimal32Array, Decimal64Array, Decimal256Array,
            FixedSizeBinaryArray, FixedSizeListArray, Float16Array, Int8Array, Int16Array,
            Int32Array, LargeBinaryArray, LargeListArray, LargeStringArray, NullArray,
            StringViewArray, Time32MillisecondArray, Time32SecondArray, Time64NanosecondArray,
            TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, UInt8Array,
            UInt16Array, UInt32Array, UInt64Array,
        };
        type F16 = <Float16Type as ArrowPrimitiveType>::Native;
        type I256 = <Decimal256Type as ArrowPrimitiveType>::Native;
        let cases: Vec<(ArrayRef, &str, Vec<Value>)> = vec![
            (Arc::new(NullArray::new(1)), "void", vec![Value::Null]),
            (
                Arc::new(Int8Array::from(vec![-8])),
                "tinyint",
                vec![json!(-8)],
            ),
            (
                Arc::new(Int16Array::from(vec![-16])),
                "smallint",
                vec![json!(-16)],
            ),
            (
                Arc::new(UInt8Array::from(vec![255])),
                "smallint",
                vec![json!(255)],
            ),
            (
                Arc::new(Int32Array::from(vec![-32])),
                "int",
                vec![json!(-32)],
            ),
            (
                Arc::new(UInt16Array::from(vec![65_535])),
                "int",
                vec![json!(65_535)],
            ),
            (
                Arc::new(UInt32Array::from(vec![u32::MAX])),
                "bigint",
                vec![json!("4294967295")],
            ),
            (
                Arc::new(UInt64Array::from(vec![u64::MAX])),
                "decimal(20,0)",
                vec![json!("18446744073709551615")],
            ),
            (
                Arc::new(Float16Array::from(vec![F16::from_f32(1.5)])),
                "float",
                vec![json!(1.5)],
            ),
            (
                Arc::new(Float32Array::from(vec![f32::NAN, f32::INFINITY])),
                "float",
                vec![json!("NaN"), json!("Infinity")],
            ),
            (
                Arc::new(Decimal32Array::from(vec![123]).with_precision_and_scale(5, 1)?),
                "decimal(5,1)",
                vec![json!("12.3")],
            ),
            (
                Arc::new(Decimal64Array::from(vec![-123]).with_precision_and_scale(12, 3)?),
                "decimal(12,3)",
                vec![json!("-0.123")],
            ),
            (
                Arc::new(
                    Decimal256Array::from(vec![I256::from_i128(7)])
                        .with_precision_and_scale(40, 0)?,
                ),
                "decimal(40,0)",
                vec![json!("7")],
            ),
            (
                Arc::new(LargeStringArray::from(vec!["l"])),
                "string",
                vec![json!("l")],
            ),
            (
                Arc::new(StringViewArray::from(vec!["v"])),
                "string",
                vec![json!("v")],
            ),
            (
                Arc::new(LargeBinaryArray::from_vec(vec![b"hi"])),
                "binary",
                vec![json!("aGk=")],
            ),
            (
                Arc::new(BinaryViewArray::from_iter_values([b"hi"])),
                "binary",
                vec![json!("aGk=")],
            ),
            (
                Arc::new(FixedSizeBinaryArray::try_from_iter([b"hi"].into_iter())?),
                "binary",
                vec![json!("aGk=")],
            ),
            (
                Arc::new(Date64Array::from(vec![86_400_000])),
                "date",
                vec![json!("1970-01-02")],
            ),
            (
                Arc::new(TimestampSecondArray::from(vec![1])),
                "timestamp_ntz",
                vec![json!("1970-01-01 00:00:01")],
            ),
            (
                Arc::new(TimestampMillisecondArray::from(vec![1])),
                "timestamp_ntz",
                vec![json!("1970-01-01 00:00:00.001")],
            ),
            (
                Arc::new(TimestampNanosecondArray::from(vec![1]).with_timezone("UTC")),
                "timestamp",
                vec![json!("1970-01-01 00:00:00.000000001")],
            ),
            (
                Arc::new(Time32SecondArray::from(vec![61])),
                "time(6)",
                vec![json!("00:01:01")],
            ),
            (
                Arc::new(Time32MillisecondArray::from(vec![61_250])),
                "time(6)",
                vec![json!("00:01:01.25")],
            ),
            (
                // The engine's `time(p)` is nanoseconds; Spark names it `time(6)` without the schema.
                Arc::new(Time64NanosecondArray::from(vec![1_000])),
                "time(6)",
                vec![json!("00:00:00.000001")],
            ),
            (
                Arc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(
                    vec![Some(vec![Some(1)])],
                )),
                "array<int>",
                vec![json!("[1]")],
            ),
            (
                Arc::new(FixedSizeListArray::from_iter_primitive::<UInt64Type, _, _>(
                    vec![Some(vec![Some(u64::MAX), Some(2)])],
                    2,
                )),
                "array<decimal(20,0)>",
                vec![json!("[18446744073709551615,2]")],
            ),
        ];
        for (array, type_name, values) in cases {
            let t = array.data_type().clone();
            assert_eq!(one(array)?, (type_name.to_owned(), values), "{t}");
        }
        Ok(())
    }

    #[test]
    fn values_outside_the_shown_range_and_unshown_types_are_named_never_shown() {
        use arrow_array::types::Int32Type;
        use arrow_array::{
            Date64Array, DictionaryArray, ListViewArray, Time64MicrosecondArray,
            TimestampSecondArray,
        };
        let err = |a: ArrayRef| {
            top(a.as_ref(), &Shown::Arrow)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        assert!(err(Arc::new(Date32Array::from(vec![i32::MAX]))).contains("date"));
        assert!(err(Arc::new(Date64Array::from(vec![i64::MAX]))).contains("date"));
        assert!(err(Arc::new(TimestampSecondArray::from(vec![i64::MAX]))).contains("timestamp"));
        assert!(err(Arc::new(Time64MicrosecondArray::from(vec![-1]))).contains("one day"));
        assert!(
            err(Arc::new(Time64MicrosecondArray::from(vec![86_400_000_000]))).contains("one day")
        );
        let view: ArrayRef = Arc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1)]),
        ]));
        assert!(err(Arc::clone(&view)).contains("ListView"));
        assert!(
            super::type_name(view.data_type(), &Shown::Arrow)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
                .contains("ListView")
        );
        let dict: DictionaryArray<Int32Type> = vec!["a"].into_iter().collect();
        assert!(
            super::type_name(Array::data_type(&dict), &Shown::Arrow)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
                .contains("encoded")
        );
        let not_entries = Arc::new(Field::new("e", DataType::Int32, false));
        assert!(
            super::type_name(&DataType::Map(not_entries, false), &Shown::Arrow)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
                .contains("not a key and a value")
        );
    }

    #[test]
    fn a_map_keeps_non_string_keys_as_their_text_and_zones_apply_inside_nested_values()
    -> Result<(), Box<dyn std::error::Error>> {
        use arrow_array::builder::{Int64Builder, TimestampMicrosecondBuilder};
        let mut map = MapBuilder::new(
            None,
            Int64Builder::new(),
            TimestampMicrosecondBuilder::new().with_timezone("+01:00"),
        );
        map.keys().append_value(5);
        map.values().append_value(0);
        map.append(true)?;
        assert_eq!(
            one(Arc::new(map.finish()))?,
            (
                "map<bigint,timestamp>".into(),
                vec![json!(r#"{"5":"1970-01-01 01:00:00"}"#)]
            )
        );
        Ok(())
    }

    #[test]
    fn struct_fields_and_map_entries_keep_their_order_and_equal_names()
    -> Result<(), Box<dyn std::error::Error>> {
        let field = |n: &str| Arc::new(Field::new(n, DataType::Int32, true));
        let ints = |v: i32| Arc::new(Int32Array::from(vec![v])) as ArrayRef;
        let strukt: ArrayRef = Arc::new(StructArray::from(vec![
            (field("b"), ints(1)),
            (field("a"), ints(2)),
            (field("a"), ints(3)),
        ]));
        assert_eq!(
            one(strukt)?,
            (
                "struct<b:int,a:int,a:int>".into(),
                vec![json!(r#"{"b":1,"a":2,"a":3}"#)]
            )
        );
        let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
        for (k, v) in [("b", 1), ("a", 2), ("b", 3)] {
            map.keys().append_value(k);
            map.values().append_value(v);
        }
        map.append(true)?;
        assert_eq!(
            one(Arc::new(map.finish()))?.1,
            vec![json!(r#"{"b":1,"a":2,"b":3}"#)]
        );
        Ok(())
    }

    #[test]
    fn a_huge_void_batch_converts_only_the_rows_asked_for() -> Result<(), Box<dyn std::error::Error>>
    {
        // A few hundred bytes of IPC for 10^12 rows: reading it builds no row, and a row far in is one row.
        let rows = 1_000_000_000_000_usize;
        let b = decode(&ipc(vec![(
            "v",
            Arc::new(arrow_array::NullArray::new(rows)) as ArrayRef,
        )])?)?;
        assert_eq!(b.len(), rows);
        assert_eq!(b.row(rows - 1), Some(Ok((vec![Value::Null], 6))));
        assert_eq!(b.row(rows), None);
        Ok(())
    }

    #[test]
    fn a_time_in_seconds_past_the_i32_millis_range_is_shown()
    -> Result<(), Box<dyn std::error::Error>> {
        let late: ArrayRef = Arc::new(arrow_array::Time32SecondArray::from(vec![86_399]));
        assert_eq!(one(late)?.1, vec![json!("23:59:59")]);
        let over: ArrayRef = Arc::new(arrow_array::Time32SecondArray::from(vec![i32::MAX]));
        assert!(
            top(over.as_ref(), &Shown::Arrow)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
                .contains("one day")
        );
        Ok(())
    }

    /// The texts of Spark 4.2.0's `CAST(c AS STRING)`, executed (`spark-shell`, `local[1]`).
    #[test]
    fn intervals_are_shown_as_spark_casts_them() {
        use super::{calendar_text, day_time_text, year_month_text};
        let ym = [
            (12, (0, 0), "INTERVAL '1' YEAR"),
            (14, (0, 1), "INTERVAL '1-2' YEAR TO MONTH"),
            (-3, (1, 1), "INTERVAL '-3' MONTH"),
            (-23, (0, 1), "INTERVAL '-1-11' YEAR TO MONTH"),
            (i32::MIN, (0, 1), "INTERVAL '-178956970-8' YEAR TO MONTH"),
        ];
        for (months, fields, text) in ym {
            assert_eq!(year_month_text(months, fields), text);
        }
        let s = 1_000_000_i64;
        let dt = [
            (
                ((24 + 2) * 3600 + 3 * 60 + 4) * s + 500_000,
                (0, 3),
                "INTERVAL '1 02:03:04.5' DAY TO SECOND",
            ),
            (3 * 86_400 * s, (0, 0), "INTERVAL '3' DAY"),
            (
                -(2 * 3600 + 30 * 60) * s,
                (1, 2),
                "INTERVAL '-02:30' HOUR TO MINUTE",
            ),
            (5 * s + 1, (3, 3), "INTERVAL '05.000001' SECOND"),
            (-123_000, (0, 3), "INTERVAL '-0 00:00:00.123' DAY TO SECOND"),
            (
                ((2536 * 24 + 2) * 3600 + 53 * 60 + 52) * s + 851_746,
                (0, 3),
                "INTERVAL '2536 02:53:52.851746' DAY TO SECOND",
            ),
            (0, (0, 3), "INTERVAL '0 00:00:00' DAY TO SECOND"),
            (12 * s, (2, 3), "INTERVAL '00:12' MINUTE TO SECOND"),
            // Spark's own text for `Long.MinValue` (`IntervalUtils`' special case).
            (
                i64::MIN,
                (0, 3),
                "INTERVAL '-106751991 04:00:54.775808' DAY TO SECOND",
            ),
            (i64::MIN, (1, 1), "INTERVAL '-2562047788' HOUR"),
            (
                i64::MIN,
                (2, 3),
                "INTERVAL '-153722867280:54.775808' MINUTE TO SECOND",
            ),
            (i64::MIN, (3, 3), "INTERVAL '-9223372036854.775808' SECOND"),
        ];
        for (micros, fields, text) in dt {
            assert_eq!(day_time_text(micros, fields), text);
        }
        let ns = 1_000_i64;
        let cal = [
            (
                IntervalMonthDayNano::new(14, 3, ((4 * 3600 + 5 * 60 + 6) * s + 500_000) * ns),
                "1 years 2 months 3 days 4 hours 5 minutes 6.5 seconds",
            ),
            (IntervalMonthDayNano::new(0, 0, 0), "0 seconds"),
            (IntervalMonthDayNano::new(0, 0, 999), "0 seconds"),
            (
                IntervalMonthDayNano::new(-12, -2, -250_000 * ns),
                "-1 years -2 days -0.25 seconds",
            ),
            (IntervalMonthDayNano::new(1, 0, 0), "1 months"),
        ];
        for (v, text) in cal {
            assert_eq!(calendar_text(v), text);
        }
    }

    #[test]
    fn intervals_without_the_schema_read_as_sparks_arrow_types()
    -> Result<(), Box<dyn std::error::Error>> {
        let ym: ArrayRef = Arc::new(arrow_array::IntervalYearMonthArray::from(vec![14]));
        assert_eq!(
            one(ym)?,
            (
                "interval year to month".to_owned(),
                vec![json!("INTERVAL '1-2' YEAR TO MONTH")]
            )
        );
        let dt: ArrayRef = Arc::new(arrow_array::DurationMicrosecondArray::from(vec![-123_000]));
        assert_eq!(
            one(dt)?,
            (
                "interval day to second".to_owned(),
                vec![json!("INTERVAL '-0 00:00:00.123' DAY TO SECOND")]
            )
        );
        let cal: ArrayRef = Arc::new(arrow_array::IntervalMonthDayNanoArray::from(vec![
            IntervalMonthDayNano::new(0, 3, 0),
        ]));
        assert_eq!(one(cal)?, ("interval".to_owned(), vec![json!("3 days")]));
        let seconds: ArrayRef = Arc::new(arrow_array::DurationSecondArray::from(vec![1]));
        assert!(matches!(
            decode(&ipc(vec![("d", seconds)])?).err(),
            Some(RowError::NotShown(_))
        ));
        Ok(())
    }

    fn proto_type(f: impl FnOnce(&mut proto::DataType)) -> proto::DataType {
        let mut t = proto::DataType::default();
        f(&mut t);
        t
    }

    fn proto_interval(start: i32, end: i32) -> Option<proto::IntervalType> {
        Some(proto::IntervalType {
            start_field: Some(start),
            end_field: Some(end),
        })
    }

    fn schema(fields: Vec<proto::DataType>) -> proto::DataType {
        proto_type(|t| {
            t.r#struct = Some(proto::StructType {
                fields: fields
                    .into_iter()
                    .map(|f| proto::StructField {
                        name: "c".to_owned(),
                        data_type: Some(Box::new(f)),
                    })
                    .collect(),
            });
        })
    }

    #[test]
    fn the_schema_names_interval_fields_time_precision_and_collation_nested_too()
    -> Result<(), Box<dyn std::error::Error>> {
        use arrow_array::builder::PrimitiveBuilder;
        use arrow_array::types::{IntervalMonthDayNanoType, IntervalYearMonthType};
        let year = proto_type(|t| t.year_month_interval = proto_interval(0, 0));
        let month = proto_type(|t| t.year_month_interval = proto_interval(1, 1));
        let hour_minute = proto_type(|t| t.day_time_interval = proto_interval(1, 2));
        let day = proto_type(|t| t.day_time_interval = proto_interval(0, 0));
        let time = |p: Option<i32>| proto_type(|t| t.time = Some(proto::TimeType { precision: p }));
        let lcase = proto_type(|t| {
            t.string = Some(proto::StringType {
                collation: "UTF8_LCASE".to_owned(),
            });
        });
        let array = proto_type(|t| {
            t.array = Some(proto::ArrayType {
                element_type: Some(Box::new(month.clone())),
                contains_null: true,
            });
        });
        let st = proto_type(|t| {
            t.r#struct = Some(proto::StructType {
                fields: vec![
                    proto::StructField {
                        name: "t".to_owned(),
                        data_type: Some(Box::new(time(None))),
                    },
                    proto::StructField {
                        name: "i".to_owned(),
                        data_type: Some(Box::new(day.clone())),
                    },
                ],
            });
        });
        let map = proto_type(|t| {
            t.map = Some(proto::MapType {
                key_type: Some(Box::new(proto::DataType::default())),
                value_type: Some(Box::new(proto::DataType::default())),
            });
        });
        let types = ResultTypes::of(&schema(vec![
            year,
            hour_minute,
            time(Some(3)),
            lcase,
            array,
            st,
            map,
        ]));

        let list: ArrayRef = Arc::new(
            ListArray::from_iter_primitive::<IntervalYearMonthType, _, _>(vec![Some(vec![Some(
                -3,
            )])]),
        );
        let structs: ArrayRef = Arc::new(StructArray::from(vec![
            (
                Arc::new(Field::new(
                    "t",
                    DataType::Time64(arrow_schema::TimeUnit::Nanosecond),
                    true,
                )),
                Arc::new(arrow_array::Time64NanosecondArray::from(vec![
                    45_296_000_000_000,
                ])) as ArrayRef,
            ),
            (
                Arc::new(Field::new(
                    "i",
                    DataType::Duration(arrow_schema::TimeUnit::Microsecond),
                    true,
                )),
                Arc::new(arrow_array::DurationMicrosecondArray::from(vec![
                    86_400_000_000,
                ])) as ArrayRef,
            ),
        ]));
        let mut maps = MapBuilder::new(
            None,
            StringBuilder::new(),
            PrimitiveBuilder::<IntervalMonthDayNanoType>::new(),
        );
        maps.keys().append_value("k");
        maps.values()
            .append_value(IntervalMonthDayNano::new(0, 1, 0));
        maps.append(true)?;
        let columns: Vec<(&str, ArrayRef)> = vec![
            (
                "y",
                Arc::new(arrow_array::IntervalYearMonthArray::from(vec![14])),
            ),
            (
                "hm",
                Arc::new(arrow_array::DurationMicrosecondArray::from(vec![
                    -(2 * 3600 + 30 * 60) * 1_000_000,
                ])),
            ),
            (
                "t",
                Arc::new(arrow_array::Time64NanosecondArray::from(vec![
                    45_296_500_000_000,
                ])),
            ),
            ("s", Arc::new(StringArray::from(vec!["a"]))),
            ("a", list),
            ("st", structs),
            ("m", Arc::new(maps.finish())),
        ];
        let ipc = ipc(columns)?;
        let b = super::decode(&ipc, Some(&types))?;
        let names: Vec<_> = b.columns.iter().map(|c| c.type_name.as_str()).collect();
        assert_eq!(
            names,
            [
                "interval year",
                "interval hour to minute",
                "time(3)",
                "string collate UTF8_LCASE",
                "array<interval month>",
                "struct<t:time(6),i:interval day>",
                "map<string,interval>",
            ]
        );
        let row = b.row(0).ok_or("row")??.0;
        assert_eq!(
            row,
            vec![
                json!("INTERVAL '1' YEAR"),
                json!("INTERVAL '-02:30' HOUR TO MINUTE"),
                json!("12:34:56.5"),
                json!("a"),
                json!(r#"["INTERVAL '-3' MONTH"]"#),
                json!(r#"{"t":"12:34:56","i":"INTERVAL '1' DAY"}"#),
                json!(r#"{"k":"1 days"}"#),
            ]
        );

        // Types that are not the stream's (another column count) are not used: the Arrow types speak.
        let one_type = ResultTypes::of(&schema(vec![proto_type(|t| {
            t.year_month_interval = proto_interval(0, 0);
        })]));
        let b = super::decode(&ipc, Some(&one_type))?;
        assert_eq!(
            b.columns.first().map(|c| c.type_name.as_str()),
            Some("interval year to month")
        );
        Ok(())
    }

    #[test]
    fn result_types_keep_only_what_arrow_does_not_say_and_read_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let plain = proto::DataType::default();
        let binary = proto_type(|t| {
            t.string = Some(proto::StringType {
                collation: "UTF8_BINARY".to_owned(),
            });
        });
        let odd = proto_type(|t| {
            t.string = Some(proto::StringType {
                collation: "a b".to_owned(),
            });
        });
        let backwards = proto_type(|t| t.day_time_interval = proto_interval(3, 0));
        let past = proto_type(|t| t.year_month_interval = proto_interval(0, 2));
        let negative = proto_type(|t| {
            t.time = Some(proto::TimeType {
                precision: Some(-1),
            })
        });
        let defaults = proto_type(|t| {
            t.day_time_interval = Some(proto::IntervalType::default());
        });
        let default_months = proto_type(|t| t.year_month_interval = proto_interval(0, 1));
        let time = |p| proto_type(|t| t.time = Some(proto::TimeType { precision: Some(p) }));
        let (default_time, millis) = (time(6), time(3));
        let array_of = |element: proto::DataType| {
            proto_type(|t| {
                t.array = Some(proto::ArrayType {
                    element_type: Some(Box::new(element)),
                    contains_null: true,
                });
            })
        };
        let types = ResultTypes::of(&schema(vec![
            plain,
            binary,
            odd,
            backwards,
            past,
            negative,
            defaults,
            default_months,
            default_time.clone(),
            array_of(default_time),
            array_of(millis),
        ]));
        let stored = types.to_value().ok_or("kept")?;
        assert_eq!(
            stored,
            json!([
                {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"},
                {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"}, {"t": "arrow"},
                {"t": "array", "element": {"t": "time", "precision": 3}}
            ])
        );
        assert_eq!(ResultTypes::from_value(&stored), Some(types));

        // Types that say nothing more than Arrow are not kept at all.
        let all_plain = ResultTypes::of(&schema(vec![proto::DataType::default(); 3]));
        assert_eq!(
            (all_plain.to_value(), all_plain),
            (None, ResultTypes::default())
        );
        assert_eq!(ResultTypes::from_value(&json!({"no": 1})), None);
        assert_eq!(
            ResultTypes::of(&proto::DataType::default()),
            ResultTypes::default()
        );
        // A stored pair that does not read falls back to the Arrow type's default fields.
        let stored = ResultTypes::from_value(&json!([{"t": "year_month", "start": 1, "end": 0}]));
        let shown = stored.as_ref().and_then(|t| t.0.first());
        assert_eq!(shown.map(Shown::year_month), Some((0, 1)));
        assert_eq!(Shown::DayTime { start: 2, end: 9 }.day_time(), (0, 3));
        Ok(())
    }

    /// Types past the stored bound are not kept, never refused by the column: every page then reads the Arrow types.
    #[test]
    fn result_types_past_the_bound_are_not_kept() -> Result<(), Box<dyn std::error::Error>> {
        let lcase = proto_type(|t| {
            t.string = Some(proto::StringType {
                collation: "UTF8_LCASE".to_owned(),
            });
        });
        // One collated column is 43 bytes of compact JSON and a comma.
        let per_column =
            serde_json::to_vec(&ResultTypes::of(&schema(vec![lcase.clone()])).0)?.len() - 1;
        let fits = (super::STORED_TYPES_MAX - 1) / per_column;
        let kept = ResultTypes::of(&schema(vec![lcase.clone(); fits]));
        let stored = kept.to_value().ok_or("kept")?;
        assert!(serde_json::to_vec(&stored)?.len() <= super::STORED_TYPES_MAX);
        // The column's own bound holds as `jsonb` prints it: a space after each `:` and `,`.
        let printed = serde_json::to_string(&stored)?
            .replace(':', ": ")
            .replace(',', ", ");
        assert!(printed.len() <= 262_144, "{}", printed.len());
        let over = ResultTypes::of(&schema(vec![lcase; fits + 2]));
        assert_eq!((over.to_value(), over), (None, ResultTypes::default()));
        Ok(())
    }
}
