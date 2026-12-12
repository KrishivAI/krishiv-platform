// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The one manifest and the manifest list of a sample table's first snapshot (Iceberg format version 2, an append
//! of unpartitioned Parquet files). Only the spec's required fields are written; readers project by `field-id`, and
//! the added entries leave their sequence numbers to be inherited from the manifest list's row.

use serde_json::Value;

use crate::samples::avro_out::{Datum, container};

/// A data file the snapshot adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFile {
    /// Its full location, under the table's folder.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its row count.
    pub rows: u64,
}

const MANIFEST_ENTRY: &str = r#"{"type":"record","name":"manifest_entry","fields":[
{"name":"status","type":"int","field-id":0},
{"name":"snapshot_id","type":["null","long"],"default":null,"field-id":1},
{"name":"sequence_number","type":["null","long"],"default":null,"field-id":3},
{"name":"file_sequence_number","type":["null","long"],"default":null,"field-id":4},
{"name":"data_file","field-id":2,"type":{"type":"record","name":"r2","fields":[
{"name":"content","type":"int","field-id":134},
{"name":"file_path","type":"string","field-id":100},
{"name":"file_format","type":"string","field-id":101},
{"name":"partition","field-id":102,"type":{"type":"record","name":"r102","fields":[]}},
{"name":"record_count","type":"long","field-id":103},
{"name":"file_size_in_bytes","type":"long","field-id":104}]}}]}"#;

const MANIFEST_FILE: &str = r#"{"type":"record","name":"manifest_file","fields":[
{"name":"manifest_path","type":"string","field-id":500},
{"name":"manifest_length","type":"long","field-id":501},
{"name":"partition_spec_id","type":"int","field-id":502},
{"name":"content","type":"int","field-id":517},
{"name":"sequence_number","type":"long","field-id":515},
{"name":"min_sequence_number","type":"long","field-id":516},
{"name":"added_snapshot_id","type":"long","field-id":503},
{"name":"added_files_count","type":"int","field-id":504},
{"name":"existing_files_count","type":"int","field-id":505},
{"name":"deleted_files_count","type":"int","field-id":506},
{"name":"added_rows_count","type":"long","field-id":512},
{"name":"existing_rows_count","type":"long","field-id":513},
{"name":"deleted_rows_count","type":"long","field-id":514}]}"#;

/// `ADDED`, a manifest entry's status.
const ADDED: i64 = 1;
/// A data manifest, and a data file (not deletes).
const DATA: i64 = 0;
/// The first snapshot's sequence number.
pub const SEQUENCE: i64 = 1;

fn long(v: u64) -> Datum {
    Datum::Long(i64::try_from(v).unwrap_or(i64::MAX))
}

/// The manifest adding `files` in snapshot `snapshot_id`, for the table of `schema` (its Iceberg schema JSON).
#[must_use]
pub fn manifest(schema: &Value, snapshot_id: i64, files: &[DataFile], sync: [u8; 16]) -> Vec<u8> {
    let rows: Vec<Datum> = files
        .iter()
        .map(|f| {
            Datum::Record(vec![
                Datum::Long(ADDED),
                Datum::some_long(snapshot_id),
                Datum::Union(0, Box::new(Datum::Null)),
                Datum::Union(0, Box::new(Datum::Null)),
                Datum::Record(vec![
                    Datum::Long(DATA),
                    Datum::text(&f.path),
                    Datum::text("PARQUET"),
                    Datum::Record(Vec::new()),
                    long(f.rows),
                    long(f.size),
                ]),
            ])
        })
        .collect();
    let metadata = [
        ("schema", schema.to_string()),
        ("schema-id", "0".to_owned()),
        ("partition-spec", "[]".to_owned()),
        ("partition-spec-id", "0".to_owned()),
        ("format-version", "2".to_owned()),
        ("content", "data".to_owned()),
    ];
    container(MANIFEST_ENTRY, &metadata, &rows, sync)
}

/// The manifest list of the first snapshot: one row, the manifest at `path` of `length` bytes adding `files`.
#[must_use]
pub fn manifest_list(
    path: &str,
    length: u64,
    snapshot_id: i64,
    files: &[DataFile],
    sync: [u8; 16],
) -> Vec<u8> {
    let rows: u64 = files.iter().map(|f| f.rows).sum();
    let count = i64::try_from(files.len()).unwrap_or(i64::MAX);
    let row = Datum::Record(vec![
        Datum::text(path),
        long(length),
        Datum::Long(0),
        Datum::Long(DATA),
        Datum::Long(SEQUENCE),
        Datum::Long(SEQUENCE),
        Datum::Long(snapshot_id),
        Datum::Long(count),
        Datum::Long(0),
        Datum::Long(0),
        long(rows),
        Datum::Long(0),
        Datum::Long(0),
    ]);
    let metadata = [
        ("snapshot-id", snapshot_id.to_string()),
        ("parent-snapshot-id", "null".to_owned()),
        ("sequence-number", SEQUENCE.to_string()),
        ("format-version", "2".to_owned()),
    ];
    container(MANIFEST_FILE, &metadata, &[row], sync)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iceberg::commit::manifest::{self, FileEntry, ManifestError, ManifestFile, Status};
    use crate::samples::tpch;

    fn files() -> Vec<DataFile> {
        vec![
            DataFile {
                path: "s3://b/ws/t/data/a.parquet".into(),
                size: 1234,
                rows: 10,
            },
            DataFile {
                path: "s3://b/ws/t/data/b.parquet".into(),
                size: 99_000_000_000,
                rows: 7,
            },
        ]
    }

    #[test]
    fn the_catalogs_reader_reads_the_manifest_back() -> Result<(), Box<dyn std::error::Error>> {
        let schema = tpch::table("region").ok_or("region")?.schema();
        let bytes = manifest(&schema, 42, &files(), [7; 16]);
        let mut seen = Vec::new();
        manifest::manifest::<ManifestError>(&bytes, |e| {
            seen.push(e);
            Ok(())
        })?;
        assert_eq!(
            seen,
            [
                FileEntry {
                    status: Status::Added,
                    path: "s3://b/ws/t/data/a.parquet".into(),
                    size: 1234,
                    referenced: None,
                },
                FileEntry {
                    status: Status::Added,
                    path: "s3://b/ws/t/data/b.parquet".into(),
                    size: 99_000_000_000,
                    referenced: None,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn the_catalogs_reader_reads_the_manifest_list_back() -> Result<(), Box<dyn std::error::Error>>
    {
        let bytes = manifest_list("s3://b/ws/t/metadata/m0.avro", 4321, 42, &files(), [9; 16]);
        assert_eq!(
            manifest::manifest_list(&bytes)?,
            [ManifestFile {
                path: "s3://b/ws/t/metadata/m0.avro".into(),
                length: 4321,
            }]
        );
        Ok(())
    }

    #[test]
    fn an_empty_table_has_a_manifest_with_no_entries() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = manifest(&serde_json::json!({}), 1, &[], [1; 16]);
        let mut n = 0;
        manifest::manifest::<ManifestError>(&bytes, |_| {
            n += 1;
            Ok(())
        })?;
        assert_eq!(n, 0);
        Ok(())
    }
}
