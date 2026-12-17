// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's result page, run under CodSpeed in CI: one engine batch (an Arrow IPC stream) read and every row
//! converted to its JSON values, as each page of the statement API does. The batch has the columns of a typical
//! query (a 64-bit id, a string, a double, a decimal, a date, a timestamp in a time zone, a boolean), of 1 and 1,000
//! rows. No engine call: the batch is built here.

#![expect(
    missing_docs,
    reason = "criterion_group! generates an undocumented function"
)]
#![expect(
    clippy::expect_used,
    reason = "bench fixtures: a fixture that does not build is a broken bench, found at once"
)]

use std::hint::black_box;
use std::sync::Arc;

use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array, RecordBatch,
    StringArray, TimestampMicrosecondArray,
};
use arrow_schema::{Field, Schema};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use krishiv_platform_computes::statement_api::bench::json_rows;

/// One IPC stream of one batch of `rows` rows; every fourth string and double is null.
fn batch(rows: i64) -> Vec<u8> {
    let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(0..rows));
    let names: ArrayRef = Arc::new(StringArray::from_iter(
        (0..rows).map(|i| (i % 4 != 0).then(|| format!("customer-{i:06}"))),
    ));
    let scores: ArrayRef = Arc::new(Float64Array::from_iter(
        (0..rows).map(|i| (i % 4 != 1).then_some(i as f64 * 0.125)),
    ));
    let amounts: ArrayRef = Arc::new(
        Decimal128Array::from_iter_values((0..rows).map(|i| i128::from(i) * 1_999))
            .with_precision_and_scale(12, 2)
            .expect("decimal(12, 2)"),
    );
    let days: ArrayRef = Arc::new(Date32Array::from_iter_values(
        (0..rows).map(|i| 20_000 + i32::try_from(i % 365).unwrap_or(0)),
    ));
    let placed: ArrayRef = Arc::new(
        TimestampMicrosecondArray::from_iter_values(
            (0..rows).map(|i| 1_765_900_800_000_000 + i * 1_250_000),
        )
        .with_timezone("Europe/Berlin"),
    );
    let paid: ArrayRef = Arc::new(BooleanArray::from_iter((0..rows).map(|i| Some(i % 3 == 0))));
    let columns = [
        ("id", ids),
        ("name", names),
        ("score", scores),
        ("amount", amounts),
        ("day", days),
        ("placed_at", placed),
        ("paid", paid),
    ];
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
    .expect("batch");
    let mut out = Vec::new();
    let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema).expect("writer");
    writer.write(&batch).expect("write");
    writer.finish().expect("finish");
    drop(writer);
    out
}

fn result_page(c: &mut Criterion) {
    let mut group = c.benchmark_group("result_page");
    for rows in [1_i64, 1_000] {
        let ipc = batch(rows);
        let (converted, _) = json_rows(&ipc, None).expect("every row converts");
        assert_eq!(i64::try_from(converted).ok(), Some(rows));
        group.throughput(Throughput::Elements(rows.unsigned_abs()));
        group.bench_with_input(
            BenchmarkId::new("ipc_to_json_rows", rows),
            &ipc,
            |b, ipc| {
                b.iter(|| json_rows(black_box(ipc), None));
            },
        );
    }
    group.finish();
}

criterion_group!(benches, result_page);
criterion_main!(benches);
