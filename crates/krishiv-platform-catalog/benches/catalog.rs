// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The CPU of a catalog request, run under CodSpeed in CI: name keys, locations, the Iceberg REST address parts,
//! table metadata read and written as JSON, an append commit's requirements and updates applied in memory, and a
//! load's `ETag`. No database and no network: every input is built here, so a change in the measured code is the
//! only thing that moves a number.

#![expect(
    missing_docs,
    reason = "criterion_group! generates an undocumented function"
)]
#![expect(
    clippy::expect_used,
    reason = "bench fixtures: a fixture that does not build is a broken bench, found at once"
)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use krishiv_platform_catalog::iceberg::address::{
    PageToken, Prefix, Warehouse, namespace_from_path,
};
use krishiv_platform_catalog::iceberg::commit::metadata::TableMetadata;
use krishiv_platform_catalog::iceberg::commit::requirements::{Requirement, check_all};
use krishiv_platform_catalog::iceberg::commit::updates::{Update, apply};
use krishiv_platform_catalog::iceberg::{EtagInputs, not_modified, table_etag};
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::names::{Name, NameLevel, name_key};
use serde_json::{Value, json};
use uuid::Uuid;

/// A name of plain ASCII and one that needs both NFC passes and a non-ASCII fold (a decomposed `É`, a `ẞ`).
const ASCII_NAME: &str = "Customer_Orders_2026";
const UNICODE_NAME: &str = "Cafe\u{301}_Stra\u{1e9e}e_\u{c9}t\u{c9}_Kunden";

fn names(c: &mut Criterion) {
    let mut group = c.benchmark_group("names");
    for (label, name) in [("ascii", ASCII_NAME), ("unicode", UNICODE_NAME)] {
        group.bench_with_input(BenchmarkId::new("name_key", label), name, |b, n| {
            b.iter(|| name_key(black_box(n)));
        });
        group.bench_with_input(BenchmarkId::new("name_new_object", label), name, |b, n| {
            b.iter(|| Name::new(NameLevel::Object, black_box(n)));
        });
    }
    group.finish();
}

fn locations(c: &mut Criterion) {
    let root =
        Location::parse("s3://warehouse-bucket/workspaces/7f9c/catalogs/main").expect("root");
    let table = "s3a://warehouse-bucket/workspaces/7f9c/catalogs/main/sales/orders_2026/";
    let mut group = c.benchmark_group("location");
    group.bench_function("parse", |b| b.iter(|| Location::parse(black_box(table))));
    let parsed = Location::parse(table).expect("table");
    group.bench_function("contains", |b| {
        b.iter(|| black_box(&root).contains(black_box(&parsed)));
    });
    group.finish();
}

fn address(c: &mut Criterion) {
    let prefix = Prefix {
        workspace_id: Uuid::from_u128(0x0193_1d2c_6b7a_7c00_8000_0000_0000_0001),
        catalog_id: Uuid::from_u128(0x0193_1d2c_6b7a_7c00_8000_0000_0000_0002),
    };
    let prefix_text = prefix.encode();
    let token = PageToken {
        scope: prefix.catalog_id,
        after: "orders_2026".to_owned(),
    }
    .encode();
    let mut group = c.benchmark_group("iceberg_address");
    group.bench_function("warehouse_parse", |b| {
        b.iter(|| Warehouse::parse(black_box("analytics/Main_Catalog")));
    });
    group.bench_function("prefix_parse", |b| {
        b.iter(|| Prefix::parse(black_box(&prefix_text)));
    });
    group.bench_function("namespace_from_path", |b| {
        b.iter(|| namespace_from_path(black_box("sales")));
    });
    group.bench_function("page_token_decode", |b| {
        b.iter(|| PageToken::decode(black_box(&token), prefix.catalog_id));
    });
    group.finish();
}

/// Table metadata of format 2 with `snapshots` appends on `main`, one second apart, ending at `1_000 * snapshots`.
fn metadata(snapshots: i64) -> Value {
    let snaps: Vec<Value> = (1..=snapshots)
        .map(|id| {
            json!({
                "snapshot-id": id, "parent-snapshot-id": if id > 1 { Value::from(id - 1) } else { Value::Null },
                "sequence-number": id, "timestamp-ms": id * 1_000,
                "manifest-list": format!("s3://b/t/metadata/snap-{id}.avro"),
                "summary": {"operation": "append", "added-data-files": "1", "added-records": "1000"},
                "schema-id": 0
            })
        })
        .collect();
    let log: Vec<Value> = (1..=snapshots)
        .map(|id| json!({"snapshot-id": id, "timestamp-ms": id * 1_000}))
        .collect();
    json!({
        "format-version": 2,
        "table-uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1",
        "location": "s3://b/t",
        "last-sequence-number": snapshots,
        "last-updated-ms": snapshots * 1_000,
        "last-column-id": 4,
        "current-schema-id": 0,
        "schemas": [{"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "order_id", "required": true, "type": "long"},
            {"id": 2, "name": "customer", "required": false, "type": "string"},
            {"id": 3, "name": "amount", "required": false, "type": "decimal(12, 2)"},
            {"id": 4, "name": "placed_at", "required": false, "type": "timestamptz"}]}],
        "default-spec-id": 0,
        "partition-specs": [{"spec-id": 0, "fields": [
            {"source-id": 4, "field-id": 1000, "name": "placed_at_day", "transform": "day"}]}],
        "last-partition-id": 1000,
        "default-sort-order-id": 0,
        "sort-orders": [{"order-id": 0, "fields": []}],
        "properties": {"write.format.default": "parquet"},
        "current-snapshot-id": snapshots,
        "refs": {"main": {"snapshot-id": snapshots, "type": "branch"}},
        "snapshots": snaps,
        "snapshot-log": log,
        "metadata-log": []
    })
}

fn metadata_json(c: &mut Criterion) {
    let mut group = c.benchmark_group("table_metadata");
    for snapshots in [10_i64, 1_000] {
        let text = serde_json::to_string(&metadata(snapshots)).expect("encodes");
        group.bench_with_input(BenchmarkId::new("parse", snapshots), &text, |b, t| {
            b.iter(|| {
                serde_json::from_str::<Value>(black_box(t))
                    .ok()
                    .and_then(TableMetadata::from_value)
            });
        });
        let meta = TableMetadata::from_value(metadata(snapshots)).expect("object");
        group.bench_with_input(BenchmarkId::new("write", snapshots), &meta, |b, m| {
            b.iter(|| serde_json::to_vec(black_box(m.as_map())));
        });
    }
    group.finish();
}

/// What a client sends for an append on `main`: the asserts it read, the new snapshot and the branch moved to it.
fn append_commit(snapshots: i64) -> (Vec<Requirement>, Vec<Update>, i64) {
    let next = snapshots + 1;
    let now_ms = next * 1_000;
    let requirements = serde_json::from_value(json!([
        {"type": "assert-table-uuid", "uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1"},
        {"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": snapshots}
    ]))
    .expect("requirements");
    let updates = [
        json!({"action": "add-snapshot", "snapshot": {"snapshot-id": next, "parent-snapshot-id": snapshots,
            "sequence-number": next, "timestamp-ms": now_ms,
            "manifest-list": format!("s3://b/t/metadata/snap-{next}.avro"),
            "summary": {"operation": "append"}, "schema-id": 0}}),
        json!({"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": next}),
    ]
    .into_iter()
    .map(|u| Update::from_value(u).expect("update"))
    .collect();
    (requirements, updates, now_ms)
}

fn commit(c: &mut Criterion) {
    let mut group = c.benchmark_group("append_commit");
    for snapshots in [10_i64, 1_000] {
        let base = TableMetadata::from_value(metadata(snapshots)).expect("object");
        let (requirements, updates, now_ms) = append_commit(snapshots);
        assert!(
            check_all(&requirements, Some(&base)).is_ok(),
            "the asserts hold"
        );
        assert!(apply(&base, &updates, now_ms).is_ok(), "the append applies");
        group.bench_with_input(
            BenchmarkId::new("requirements", snapshots),
            &base,
            |b, m| {
                b.iter(|| check_all(black_box(&requirements), Some(black_box(m))));
            },
        );
        group.bench_with_input(BenchmarkId::new("apply", snapshots), &base, |b, m| {
            b.iter(|| apply(black_box(m), black_box(&updates), now_ms));
        });
    }
    group.finish();
}

fn etag(c: &mut Criterion) {
    let inputs = EtagInputs {
        metadata_location: "s3://b/t/metadata/00042-3f1b2c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d.metadata.json",
        permission_version: 1_042,
        policy_version: 7,
        key_bucket: Some(1_765_900_800),
    };
    let tag = table_etag(&inputs);
    let mut group = c.benchmark_group("load_etag");
    group.bench_function("table_etag", |b| b.iter(|| table_etag(black_box(&inputs))));
    group.bench_function("not_modified", |b| {
        b.iter(|| not_modified(Some(black_box(tag.as_str())), black_box(&tag)));
    });
    group.finish();
}

criterion_group!(
    benches,
    names,
    locations,
    address,
    metadata_json,
    commit,
    etag
);
criterion_main!(benches);
