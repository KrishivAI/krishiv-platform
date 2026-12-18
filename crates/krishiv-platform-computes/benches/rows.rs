// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Benchmarks of a result page's conversion (`statement_api` rows): an engine batch as an Arrow IPC stream in, every
//! row as JSON values and the bytes of its JSON text out, as each page of a statement's result does. Run with
//! `cargo bench -p krishiv-platform-computes --features bench`; CI measures them with CodSpeed.

#![expect(
    clippy::expect_used,
    reason = "benchmarks: a fixture that does not build is the benchmark failing"
)]

use std::sync::Arc;

use arrow_array::types::Int32Type;
use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int32Array, Int64Array,
    ListArray, RecordBatch, StringArray, StructArray, TimestampMicrosecondArray,
};
use arrow_schema::{DataType, Field, Schema};
use divan::{Bencher, black_box};
use krishiv_platform_computes::statement_api::convert_all;

fn main() {
    divan::main();
}

fn ipc(columns: Vec<(&str, ArrayRef)>) -> Vec<u8> {
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
            .collect::<Vec<_>>(),
    ));
    let batch = RecordBatch::try_new(
        Arc::clone(&schema),
        columns.into_iter().map(|(_, a)| a).collect(),
    )
    .expect("a batch");
    let mut out = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema).expect("a writer");
    writer.write(&batch).expect("written");
    writer.finish().expect("finished");
    drop(writer);
    out
}

fn n(k: usize) -> i64 {
    i64::try_from(k).expect("small")
}

/// A table scan's columns: ids, text, a double, a decimal, a date, a timestamp in a zone, a flag, some NULLs.
fn flat(rows: usize) -> Vec<u8> {
    ipc(vec![
        (
            "order_id",
            Arc::new(Int64Array::from_iter_values(
                (0..rows).map(|k| 9_000_000_000 + n(k)),
            )),
        ),
        (
            "customer",
            Arc::new(StringArray::from_iter_values(
                (0..rows).map(|k| format!("customer-{:06}", k % 5_000)),
            )),
        ),
        (
            "quantity",
            Arc::new(Int32Array::from_iter((0..rows).map(|k| {
                (!k.is_multiple_of(7)).then_some(i32::try_from(k % 50).expect("small"))
            }))),
        ),
        (
            "unit_price",
            Arc::new(Float64Array::from_iter_values(
                (0..rows).map(|k| 0.25 + (k % 1_000) as f64 / 8.0),
            )),
        ),
        (
            "amount",
            Arc::new(
                Decimal128Array::from_iter_values((0..rows).map(|k| i128::from(n(k)) * 1_234 + 99))
                    .with_precision_and_scale(18, 2)
                    .expect("a decimal"),
            ),
        ),
        (
            "order_date",
            Arc::new(Date32Array::from_iter_values(
                (0..rows).map(|k| 20_000 + i32::try_from(k % 365).expect("small")),
            )),
        ),
        (
            "updated_at",
            Arc::new(
                TimestampMicrosecondArray::from_iter_values(
                    (0..rows).map(|k| 1_765_000_000_000_000 + n(k) * 1_000_003),
                )
                .with_timezone("Europe/Berlin"),
            ),
        ),
        (
            "shipped",
            Arc::new(BooleanArray::from_iter(
                (0..rows).map(|k| Some(k.is_multiple_of(3))),
            )),
        ),
    ])
}

/// Nested values, shown as their JSON text: a list of integers and a struct.
fn nested(rows: usize) -> Vec<u8> {
    let list = ListArray::from_iter_primitive::<Int32Type, _, _>(
        (0..rows).map(|k| Some((0..k % 8).map(|v| Some(i32::try_from(v * 10).expect("small"))))),
    );
    let address = StructArray::from(vec![
        (
            Arc::new(Field::new("city", DataType::Utf8, true)),
            Arc::new(StringArray::from_iter_values(
                (0..rows).map(|k| format!("city-{}", k % 300)),
            )) as ArrayRef,
        ),
        (
            Arc::new(Field::new("zip", DataType::Int64, true)),
            Arc::new(Int64Array::from_iter_values(
                (0..rows).map(|k| 10_000 + n(k % 90_000)),
            )) as ArrayRef,
        ),
    ]);
    ipc(vec![
        (
            "id",
            Arc::new(Int64Array::from_iter_values((0..rows).map(n))),
        ),
        ("tags", Arc::new(list)),
        ("address", Arc::new(address)),
    ])
}

/// Every row of a batch of eight flat columns.
#[divan::bench(args = [100, 4_096])]
fn flat_columns(bencher: Bencher<'_, '_>, rows: usize) {
    let bytes = flat(rows);
    assert_eq!(convert_all(&bytes, None).expect("converted").0, rows);
    bencher.bench(|| convert_all(black_box(&bytes), None));
}

/// Every row of a batch with a list and a struct column.
#[divan::bench(args = [100, 4_096])]
fn nested_columns(bencher: Bencher<'_, '_>, rows: usize) {
    let bytes = nested(rows);
    assert_eq!(convert_all(&bytes, None).expect("converted").0, rows);
    bencher.bench(|| convert_all(black_box(&bytes), None));
}
