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

mod interval;
mod types;
mod values;

use interval::*;
use types::*;
use values::*;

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

#[cfg(test)]
mod tests;
