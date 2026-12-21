// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Benchmarks of the catalog's CPU work on a request: the reading of Iceberg manifest lists and manifests that an
//! Iceberg commit's location check and quota do (catalog.md section 6.4 step 5; Avro, deflate as engines write
//! them); the name rules and key every create, rename and lookup goes through; and the locations, the Iceberg REST
//! address parts, table metadata read and written as JSON, an append commit applied in memory and a load's `ETag`.
//! Every input is built here, with no database and no network. Run with `cargo bench -p krishiv-platform-catalog`;
//! CI measures them with CodSpeed.

#![expect(
    clippy::expect_used,
    reason = "benchmarks: a fixture that does not build is the benchmark failing"
)]

use std::io::Write as _;

use divan::{Bencher, black_box};
use krishiv_platform_catalog::iceberg::address::{
    PageToken, Prefix, Warehouse, namespace_from_path,
};
use krishiv_platform_catalog::iceberg::commit::manifest::{
    FileEntry, ManifestError, manifest, manifest_list,
};
use krishiv_platform_catalog::iceberg::commit::metadata::TableMetadata;
use krishiv_platform_catalog::iceberg::commit::requirements::{Requirement, check_all};
use krishiv_platform_catalog::iceberg::commit::updates::{Update, apply};
use krishiv_platform_catalog::iceberg::{EtagInputs, not_modified, table_etag};
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::{Name, NameLevel};
use serde_json::{Value, json};
use uuid::Uuid;

fn main() {
    divan::main();
}

/// A manifest list's schema, as Iceberg v2 writes the fields this check reads (and a partition summary it skips).
const LIST: &str = r#"{"type":"record","name":"manifest_file","fields":[
    {"name":"manifest_path","type":"string","field-id":500},
    {"name":"manifest_length","type":"long","field-id":501},
    {"name":"partition_spec_id","type":"int","field-id":502},
    {"name":"added_snapshot_id","type":"long","field-id":503},
    {"name":"partitions","field-id":507,"default":null,"type":["null",{"type":"array","items":
        {"type":"record","name":"r508","fields":[{"name":"contains_null","type":"boolean","field-id":509}]}}]}]}"#;

/// A manifest entry's schema: the fields this check reads among others it must skip (a partition, a map of
/// counts, optional bounds).
const ENTRY: &str = r#"{"type":"record","name":"manifest_entry","fields":[
    {"name":"status","type":"int","field-id":0},
    {"name":"snapshot_id","type":["null","long"],"field-id":1},
    {"name":"data_file","field-id":2,"type":{"type":"record","name":"r2","fields":[
        {"name":"content","type":"int","field-id":134},
        {"name":"file_path","type":"string","field-id":100},
        {"name":"file_format","type":"string","field-id":101},
        {"name":"partition","field-id":102,"type":{"type":"record","name":"r102","fields":[
            {"name":"day","type":["null","int"],"field-id":1000}]}},
        {"name":"record_count","type":"long","field-id":103},
        {"name":"file_size_in_bytes","type":"long","field-id":104},
        {"name":"value_counts","field-id":109,"type":["null",{"type":"map","values":"long"}]},
        {"name":"lower_bounds","field-id":125,"type":["null",{"type":"map","values":"bytes"}]},
        {"name":"referenced_data_file","type":["null","string"],"field-id":143}]}}]}"#;

fn long(n: i64) -> Vec<u8> {
    let mut z = ((n << 1) ^ (n >> 63)).cast_unsigned();
    let mut out = Vec::new();
    while z >= 0x80 {
        out.push(u8::try_from(z & 0x7f).expect("7 bits") | 0x80);
        z >>= 7;
    }
    out.push(u8::try_from(z).expect("7 bits"));
    out
}

fn bytes(b: &[u8]) -> Vec<u8> {
    let mut out = long(i64::try_from(b.len()).expect("short"));
    out.extend_from_slice(b);
    out
}

fn int(n: usize) -> i64 {
    i64::try_from(n).expect("small")
}

/// An Avro object container file of `rows`, in one deflate block.
fn file(schema: &str, rows: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"Obj\x01".to_vec();
    out.extend(long(2));
    out.extend(bytes(b"avro.schema"));
    out.extend(bytes(schema.as_bytes()));
    out.extend(bytes(b"avro.codec"));
    out.extend(bytes(b"deflate"));
    out.extend(long(0));
    out.extend([7; 16]);
    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&rows.concat()).expect("write");
    let data = e.finish().expect("finish");
    out.extend(long(int(rows.len())));
    out.extend(bytes(&data));
    out.extend([7; 16]);
    out
}

const TABLE: &str = "s3://krishiv-wsp-01jf/warehouse/sales/orders";

fn list_row(k: usize) -> Vec<u8> {
    let path = format!("{TABLE}/metadata/{k:08}-6b1d-4f0e-9a51-m0.avro");
    [
        bytes(path.as_bytes()),
        long(7_000 + int(k)),
        long(0),
        long(4_200_000_000 + int(k)),
        long(0),
    ]
    .concat()
}

fn entry_row(k: usize) -> Vec<u8> {
    let path = format!(
        "{TABLE}/data/day=2026-12-{:02}/{k:08}-0-6b1d4f0e.parquet",
        k % 28 + 1
    );
    let counts: Vec<u8> = (0..6)
        .flat_map(|c| [bytes(format!("{}", c + 1).as_bytes()), long(1_000)].concat())
        .collect();
    let bounds: Vec<u8> = (0..6)
        .flat_map(|c| [bytes(format!("{}", c + 1).as_bytes()), bytes(&[c; 8])].concat())
        .collect();
    [
        long(1),
        [long(1), long(4_200_000_000)].concat(),
        long(0),
        bytes(path.as_bytes()),
        bytes(b"PARQUET"),
        [long(1), long(20_000 + int(k % 28))].concat(),
        long(1_000),
        long(64 << 20),
        [long(1), long(6), counts, long(0)].concat(),
        [long(1), long(6), bounds, long(0)].concat(),
        long(0),
    ]
    .concat()
}

/// `manifest_list` on a list of this many manifests.
#[divan::bench(args = [10, 1_000])]
fn read_manifest_list(bencher: Bencher<'_, '_>, manifests: usize) {
    let rows: Vec<_> = (0..manifests).map(list_row).collect();
    let f = file(LIST, &rows);
    assert_eq!(manifest_list(&f).expect("readable").len(), manifests);
    bencher.bench(|| manifest_list(black_box(&f)));
}

/// `manifest` on a manifest of this many data files, every entry handed to the caller.
#[divan::bench(args = [100, 5_000])]
fn read_manifest(bencher: Bencher<'_, '_>, files: usize) {
    let rows: Vec<_> = (0..files).map(entry_row).collect();
    let f = file(ENTRY, &rows);
    let read = |f: &[u8]| {
        let mut size = 0;
        manifest::<ManifestError>(f, |e: FileEntry| {
            size += e.size;
            Ok(())
        })
        .map(|()| size)
    };
    assert_eq!(read(&f).expect("readable"), (64 << 20) * files as u64);
    bencher.bench(|| read(black_box(&f)));
}

/// `Name::new`, the check and key of every create and rename.
#[divan::bench(args = ["orders_2026", "Überweisungen_Q4", "Ἀθῆναι_ΣΤΟΙΧΕΙΑ"])]
fn name_new(name: &str) -> Name {
    Name::new(NameLevel::Object, black_box(name)).expect("a valid name")
}

/// `Name::lookup`, the key of every lookup by name.
#[divan::bench(args = ["orders_2026", "Überweisungen_Q4", "Ἀθῆναι_ΣΤΟΙΧΕΙΑ"])]
fn name_lookup(name: &str) -> Option<Name> {
    Name::lookup(black_box(name))
}

/// `Location::parse` of a table location, and `contains` of it under the catalog root.
#[divan::bench]
fn location_parse() -> Result<Location, impl std::fmt::Debug> {
    Location::parse(black_box(
        "s3a://warehouse-bucket/workspaces/7f9c/catalogs/main/sales/orders_2026/",
    ))
}

#[divan::bench]
fn location_contains(bencher: Bencher<'_, '_>) {
    let root =
        Location::parse("s3://warehouse-bucket/workspaces/7f9c/catalogs/main").expect("root");
    let table =
        Location::parse("s3a://warehouse-bucket/workspaces/7f9c/catalogs/main/sales/orders_2026/")
            .expect("table");
    bencher.bench(|| black_box(&root).contains(black_box(&table)));
}

/// The parts of an Iceberg REST address: warehouse, prefix, namespace path and the page token.
#[divan::bench]
fn address_warehouse_parse() -> impl std::fmt::Debug {
    Warehouse::parse(black_box("analytics/Main_Catalog"))
}

#[divan::bench]
fn address_prefix_parse(bencher: Bencher<'_, '_>) {
    let text = prefix().encode();
    bencher.bench(|| Prefix::parse(black_box(&text)));
}

#[divan::bench]
fn address_namespace_from_path() -> impl std::fmt::Debug {
    namespace_from_path(black_box("sales"))
}

#[divan::bench]
fn address_page_token_decode(bencher: Bencher<'_, '_>) {
    let catalog = prefix().catalog_id;
    let token = PageToken {
        scope: catalog,
        after: "orders_2026".to_owned(),
    }
    .encode();
    bencher.bench(|| PageToken::decode(black_box(&token), catalog));
}

fn prefix() -> Prefix {
    Prefix {
        workspace_id: Uuid::from_u128(0x0193_1d2c_6b7a_7c00_8000_0000_0000_0001),
        catalog_id: Uuid::from_u128(0x0193_1d2c_6b7a_7c00_8000_0000_0000_0002),
        branch_id: None,
    }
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

/// Table metadata parsed from its JSON text, on a table of this many snapshots.
#[divan::bench(args = [10, 1_000])]
fn metadata_parse(bencher: Bencher<'_, '_>, snapshots: i64) {
    let text = serde_json::to_string(&metadata(snapshots)).expect("encodes");
    bencher.bench(|| {
        serde_json::from_str::<Value>(black_box(&text))
            .ok()
            .and_then(TableMetadata::from_value)
    });
}

/// Table metadata written as JSON bytes.
#[divan::bench(args = [10, 1_000])]
fn metadata_write(bencher: Bencher<'_, '_>, snapshots: i64) {
    let meta = TableMetadata::from_value(metadata(snapshots)).expect("object");
    bencher.bench(|| serde_json::to_vec(black_box(meta.as_map())));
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

/// An append commit's requirements checked against the base, on a table of this many snapshots.
#[divan::bench(args = [10, 1_000])]
fn commit_requirements(bencher: Bencher<'_, '_>, snapshots: i64) {
    let base = TableMetadata::from_value(metadata(snapshots)).expect("object");
    let (requirements, _, _) = append_commit(snapshots);
    assert!(
        check_all(&requirements, Some(&base)).is_ok(),
        "the asserts hold"
    );
    bencher.bench(|| check_all(black_box(&requirements), Some(black_box(&base))));
}

/// An append commit's updates applied in memory.
#[divan::bench(args = [10, 1_000])]
fn commit_apply(bencher: Bencher<'_, '_>, snapshots: i64) {
    let base = TableMetadata::from_value(metadata(snapshots)).expect("object");
    let (_, updates, now_ms) = append_commit(snapshots);
    assert!(apply(&base, &updates, now_ms).is_ok(), "the append applies");
    bencher.bench(|| apply(black_box(&base), black_box(&updates), now_ms));
}

const ETAG_INPUTS: EtagInputs<'static> = EtagInputs {
    metadata_location: "s3://b/t/metadata/00042-3f1b2c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d.metadata.json",
    permission_version: 1_042,
    policy_version: 7,
    key_bucket: Some(1_765_900_800),
    branch_id: None,
};

/// A load's `ETag`, and the `If-None-Match` comparison.
#[divan::bench]
fn etag_table() -> impl std::fmt::Debug {
    table_etag(black_box(&ETAG_INPUTS))
}

#[divan::bench]
fn etag_not_modified(bencher: Bencher<'_, '_>) {
    let tag = table_etag(&ETAG_INPUTS);
    bencher.bench(|| not_modified(Some(black_box(tag.as_str())), black_box(&tag)));
}
