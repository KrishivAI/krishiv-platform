// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What step 5 reads of a manifest list and of a manifest: the paths the location check compares and the sizes the
//! quota adds up. Engines find a field by its name or by its Iceberg `field-id`; a file whose field has the one and
//! not the other could show this check a decoy path, so every field read here must have **both**, and no alias.

use crate::iceberg::commit::avro::{AvroError, Container, Field, Node, Value};

/// Why a manifest list or manifest is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    /// The file is not readable Avro.
    #[error(transparent)]
    Avro(#[from] AvroError),
    /// The field is missing, or its name, `field-id` and type disagree.
    #[error("the manifest field `{0}` is missing or malformed")]
    Field(&'static str),
}

/// A row of a manifest list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    /// `manifest_path`.
    pub path: String,
    /// `manifest_length`, the manifest's size in bytes.
    pub length: u64,
}

/// What a manifest says about a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Kept from an earlier snapshot.
    Existing,
    /// Added by this snapshot.
    Added,
    /// Removed by this snapshot.
    Deleted,
}

/// An entry of a manifest: a data or delete file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// `status`.
    pub status: Status,
    /// `data_file.file_path`.
    pub path: String,
    /// `data_file.file_size_in_bytes`.
    pub size: u64,
    /// `data_file.referenced_data_file`, the data file a deletion vector belongs to.
    pub referenced: Option<String>,
}

/// A field this check reads: its name and its Iceberg id.
#[derive(Clone, Copy)]
struct Want(&'static str, i64);

const MANIFEST_PATH: Want = Want("manifest_path", 500);
const MANIFEST_LENGTH: Want = Want("manifest_length", 501);
const STATUS: Want = Want("status", 0);
const DATA_FILE: Want = Want("data_file", 2);
const FILE_PATH: Want = Want("file_path", 100);
const FILE_SIZE: Want = Want("file_size_in_bytes", 104);
const REFERENCED: Want = Want("referenced_data_file", 143);

/// The index of `want`, `None` when no field has its name or its id.
fn find(fields: &[Field], want: Want) -> Result<Option<usize>, ManifestError> {
    let mut found = None;
    for (i, f) in fields.iter().enumerate() {
        let (name, id) = (f.name == want.0, f.id == Some(want.1));
        if f.aliased || name != id || (name && found.replace(i).is_some()) {
            return Err(ManifestError::Field(want.0));
        }
    }
    Ok(found)
}

fn need(fields: &[Field], want: Want) -> Result<usize, ManifestError> {
    find(fields, want)?.ok_or(ManifestError::Field(want.0))
}

fn text(v: &Value<'_>, want: Want) -> Result<String, ManifestError> {
    match v {
        Value::Bytes(b) => std::str::from_utf8(b)
            .map(str::to_owned)
            .map_err(|_| ManifestError::Field(want.0)),
        _ => Err(ManifestError::Field(want.0)),
    }
}

fn size(v: &Value<'_>, want: Want) -> Result<u64, ManifestError> {
    match v {
        Value::Long(n) => u64::try_from(*n).map_err(|_| ManifestError::Field(want.0)),
        _ => Err(ManifestError::Field(want.0)),
    }
}

fn record<'v, 'a>(v: &'v Value<'a>, want: Want) -> Result<&'v [Value<'a>], ManifestError> {
    match v {
        Value::Record(r) => Ok(r),
        _ => Err(ManifestError::Field(want.0)),
    }
}

/// The manifests of a manifest list.
///
/// # Errors
/// [`ManifestError`] when the file is not a manifest list this check can read whole.
pub fn manifest_list(file: &[u8]) -> Result<Vec<ManifestFile>, ManifestError> {
    let avro = Container::open(file)?;
    let Node::Record(fields) = avro.schema().root() else {
        return Err(ManifestError::Field(MANIFEST_PATH.0));
    };
    let path = need(fields, MANIFEST_PATH)?;
    let length = need(fields, MANIFEST_LENGTH)?;
    let mut out = Vec::new();
    avro.for_each::<ManifestError>(|v| {
        let row = record(&v, MANIFEST_PATH)?;
        out.push(ManifestFile {
            path: text(&row[path], MANIFEST_PATH)?,
            length: size(&row[length], MANIFEST_LENGTH)?,
        });
        Ok(())
    })?;
    Ok(out)
}

/// Every entry of a manifest, in order, the deleted ones too.
///
/// # Errors
/// [`ManifestError`] when the file is not a manifest this check can read whole, and whatever `each` refuses.
pub fn manifest<E: From<ManifestError>>(
    file: &[u8],
    mut each: impl FnMut(FileEntry) -> Result<(), E>,
) -> Result<(), E> {
    let avro = Container::open(file).map_err(ManifestError::from)?;
    let schema = avro.schema();
    let Node::Record(entry) = schema.root() else {
        return Err(ManifestError::Field(DATA_FILE.0).into());
    };
    let status = need(entry, STATUS)?;
    let data_file = need(entry, DATA_FILE)?;
    let Node::Record(file_fields) = schema.optional(entry[data_file].node) else {
        return Err(ManifestError::Field(DATA_FILE.0).into());
    };
    let path = need(file_fields, FILE_PATH)?;
    let bytes = need(file_fields, FILE_SIZE)?;
    let referenced = find(file_fields, REFERENCED)?;
    let mut refused = None;
    let read = avro.for_each::<ManifestError>(|v| {
        let row = record(&v, STATUS)?;
        let status = match row[status] {
            Value::Long(0) => Status::Existing,
            Value::Long(1) => Status::Added,
            Value::Long(2) => Status::Deleted,
            _ => return Err(ManifestError::Field(STATUS.0)),
        };
        let f = record(&row[data_file], DATA_FILE)?;
        let entry = FileEntry {
            status,
            path: text(&f[path], FILE_PATH)?,
            size: size(&f[bytes], FILE_SIZE)?,
            referenced: match referenced.map(|i| &f[i]) {
                None | Some(Value::Null) => None,
                Some(v) => Some(text(v, REFERENCED)?),
            },
        };
        each(entry).map_err(|e| {
            refused = Some(e);
            ManifestError::Field(DATA_FILE.0)
        })
    });
    match (refused, read) {
        (Some(e), _) => Err(e),
        (None, r) => r.map_err(E::from),
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use super::*;
    use crate::iceberg::commit::avro::MAX_BLOCK;
    use crate::iceberg::commit::tests::{ENTRY, LIST, bytes, entry, file, long};

    fn read(f: &[u8]) -> Result<Vec<FileEntry>, ManifestError> {
        let mut out = Vec::new();
        manifest::<ManifestError>(f, |e| {
            out.push(e);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn a_manifest_list_gives_its_paths_and_lengths() {
        let row = |p: &str, n| {
            [
                bytes(p.as_bytes()),
                long(n),
                long(1),
                long(1),
                vec![1],
                long(0),
            ]
            .concat()
        };
        let rows = [row("s3://b/t/m1.avro", 10), row("s3://b/t/m2.avro", 20)];
        for codec in [None, Some("null"), Some("deflate")] {
            let got = manifest_list(&file(LIST, codec, &rows)).expect("readable");
            assert_eq!(
                got.iter()
                    .map(|m| (m.path.as_str(), m.length))
                    .collect::<Vec<_>>(),
                [("s3://b/t/m1.avro", 10), ("s3://b/t/m2.avro", 20)]
            );
        }
        let negative = [row("s3://b/t/m1.avro", -1)];
        assert_eq!(
            manifest_list(&file(LIST, None, &negative)),
            Err(ManifestError::Field("manifest_length"))
        );
        assert_eq!(
            manifest_list(&file(r#""long""#, None, &[])),
            Err(ManifestError::Field("manifest_path"))
        );
    }

    #[test]
    fn a_manifest_gives_every_entry_with_the_deleted_ones() {
        let rows = [
            entry(0, "a", 1, None),
            entry(1, "b", 2, Some("a")),
            entry(2, "c", 3, None),
        ];
        let got = read(&file(ENTRY, Some("deflate"), &rows)).expect("readable");
        assert_eq!(
            got.iter()
                .map(|e| (e.status, e.path.as_str(), e.size, e.referenced.as_deref()))
                .collect::<Vec<_>>(),
            [
                (Status::Existing, "a", 1, None),
                (Status::Added, "b", 2, Some("a")),
                (Status::Deleted, "c", 3, None)
            ]
        );
        assert_eq!(
            read(&file(ENTRY, None, &[entry(3, "a", 1, None)])),
            Err(ManifestError::Field("status"))
        );
        let refused = manifest::<ManifestError>(&file(ENTRY, None, &rows), |_| {
            Err(ManifestError::Field("mine"))
        });
        assert_eq!(refused, Err(ManifestError::Field("mine")));
    }

    #[test]
    fn a_field_whose_name_and_id_disagree_is_refused() {
        let cases = [
            (
                r#""name":"file_path","type":"string","field-id":100"#,
                r#""name":"file_path","type":"string","field-id":999"#,
                "file_path",
            ),
            (
                r#""name":"file_path","type":"string","field-id":100"#,
                r#""name":"decoy","type":"string","field-id":100"#,
                "file_path",
            ),
            (
                r#""name":"file_path","type":"string","field-id":100"#,
                r#""name":"file_path","type":"string","field-id":100,"aliases":["x"]"#,
                "file_path",
            ),
            (
                r#""name":"file_path","type":"string""#,
                r#""name":"file_path","type":"long""#,
                "file_path",
            ),
            (
                r#""name":"file_size_in_bytes","type":"long""#,
                r#""name":"file_size_in_bytes","type":"string""#,
                "file_size_in_bytes",
            ),
            (r#""name":"status""#, r#""name":"state""#, "status"),
            (
                r#""type":["null","string"],"field-id":143"#,
                r#""type":["null","string"],"field-id":144"#,
                "referenced_data_file",
            ),
        ];
        for (from, to, field) in cases {
            assert!(ENTRY.contains(from), "{from}");
            // Rows of the other types' bytes may not decode: the schema is what is refused where it can be.
            let got = read(&file(
                &ENTRY.replacen(from, to, 1),
                None,
                &[entry(1, "", 0, None)],
            ));
            assert_eq!(got, Err(ManifestError::Field(field)), "{to}");
        }
    }

    #[test]
    fn a_data_file_of_two_record_types_is_refused() {
        let mut two: serde_json::Value = serde_json::from_str(ENTRY).expect("json");
        let record = two["fields"][1]["type"].take();
        two["fields"][1]["type"] =
            serde_json::json!([{"type": "record", "name": "other", "fields": []}, record]);
        let two = two.to_string();
        assert_eq!(
            read(&file(&two, None, &[])),
            Err(ManifestError::Field("data_file"))
        );
    }

    #[test]
    fn a_damaged_file_is_an_error_at_every_length() {
        let whole = file(
            ENTRY,
            Some("deflate"),
            &[entry(1, "s3://b/t/a", 2, Some("x"))],
        );
        let header = whole.len() - 16 - 1;
        for n in 0..whole.len() {
            let got = read(&whole[..n]);
            // A file cut right after its header is a container without blocks.
            assert!(got.is_err() || got == Ok(vec![]), "{n}");
            assert!(n < header || got.is_err(), "{n}");
        }
        for i in 0..whole.len() {
            let mut bad = whole.clone();
            bad[i] ^= 0xff;
            let _ = read(&bad);
        }
    }

    #[test]
    fn the_bounds_hold() {
        let codec = read(&file(ENTRY, Some("zstandard"), &[]));
        assert_eq!(codec, Err(AvroError::Codec("zstandard".to_owned()).into()));
        // An array of 2^40 nulls takes no bytes.
        let nulls = r#"{"type":"record","name":"r","fields":[
            {"name":"manifest_path","type":"string","field-id":500},
            {"name":"manifest_length","type":"long","field-id":501},
            {"name":"n","type":{"type":"array","items":"null"}}]}"#;
        let row = [bytes(b"p"), long(1), long(1 << 40), long(0)].concat();
        assert_eq!(
            manifest_list(&file(nulls, None, &[row])),
            Err(AvroError::TooLarge("values").into())
        );
        // A block that inflates past the limit.
        let bomb = vec![0u8; MAX_BLOCK + 1];
        assert_eq!(
            manifest_list(&file(LIST, Some("deflate"), &[bomb])),
            Err(AvroError::TooLarge("bytes").into())
        );
        // A type that holds itself without an end.
        let deep = r#"{"type":"record","name":"r","fields":[
            {"name":"manifest_path","type":"string","field-id":500},
            {"name":"manifest_length","type":"long","field-id":501},
            {"name":"n","type":"r"}]}"#;
        let row = [bytes(b"p"), long(1)].concat().repeat(40);
        assert_eq!(
            manifest_list(&file(deep, None, &[row])),
            Err(AvroError::TooLarge("nesting").into())
        );
    }

    #[test]
    fn a_malformed_schema_or_block_is_refused() {
        for schema in [
            "[",
            "7",
            r#""nothing""#,
            r#"{"type":"record","name":"r"}"#,
            r#"{"type":"record","fields":[]}"#,
            r#"{"type":"fixed","name":"f"}"#,
            r#"{"type":"record","name":"r","fields":[{"type":"int"}]}"#,
            r#"{"type":"record","name":"r","fields":[{"name":"a","type":"int"},{"name":"a","type":"int"}]}"#,
            r#"["int",{"type":"enum","name":"e","symbols":[]},{"type":"fixed","name":"e","size":1}]"#,
        ] {
            let got = manifest_list(&file(schema, None, &[]));
            assert!(
                matches!(got, Err(ManifestError::Avro(AvroError::Malformed(_)))),
                "{schema}: {got:?}"
            );
        }
        let trailing = [entry(1, "a", 1, None), vec![0]].concat();
        assert_eq!(
            read(&file(ENTRY, None, &[trailing])),
            Err(AvroError::Malformed("bytes after a block's last value").into())
        );
        // Named types with a namespace, and a reference by short name.
        let named = r#"{"type":"record","name":"r","namespace":"a.b","fields":[
            {"name":"manifest_path","type":"string","field-id":500},
            {"name":"manifest_length","type":{"type":"long"},"field-id":501},
            {"name":"e","type":{"type":"enum","name":"e","symbols":["x"]}},
            {"name":"e2","type":"e"},{"name":"e3","type":"a.b.e"},{"name":"f","type":"float"}]}"#;
        let row = [bytes(b"p"), long(1), long(0), long(0), long(0), vec![0; 4]].concat();
        assert_eq!(
            manifest_list(&file(named, None, &[row])).map(|l| l.len()),
            Ok(1)
        );
    }
}
