// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Benchmarks of the catalog's CPU work on a request: the reading of Iceberg manifest lists and manifests that an
//! Iceberg commit's location check and quota do (catalog.md section 6.4 step 5; Avro, deflate as engines write
//! them), and the name rules and key every create, rename and lookup goes through. Run with
//! `cargo bench -p krishiv-platform-catalog`; CI measures them with CodSpeed.

#![expect(
    clippy::expect_used,
    reason = "benchmarks: a fixture that does not build is the benchmark failing"
)]

use std::io::Write as _;

use divan::{Bencher, black_box};
use krishiv_platform_catalog::iceberg::commit::manifest::{
    FileEntry, ManifestError, manifest, manifest_list,
};
use krishiv_platform_catalog::{Name, NameLevel};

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
