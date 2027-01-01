// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The commit path (CT-T4). Part 1 is the in-memory half of steps 1 to 6: the admission gate of step 2 ([`admission`]), the metadata it reads ([`metadata`]), the requirements of step 3 ([`requirements`]) and the location
//! check of step 5 ([`mod@check`], path by path [`location`]) with the reader of manifest lists and manifests it needs ([`manifest`], over [`avro`]), the updates of step 4 ([`updates`]) and the veto hooks of step 6
//! ([`hooks`]). Steps 7 and 8 (the swap transaction, `commit_log`, `refused_commits`) are [`swap`]; [`route`] is `updateTable`, all steps in order, with step 6a (the metadata write) over a port the storage backend fills.

pub mod admission;
pub mod avro;
pub mod check;
pub mod create;
pub mod hooks;
pub mod location;
pub mod manifest;
pub mod metadata;
pub mod requirements;
pub mod route;
pub mod stats;
pub mod streams;
pub mod swap;
pub mod transaction;
pub mod updates;

#[cfg(test)]
mod tests {
    //! Avro files in memory, for the tests of [`super::manifest`] and [`super::check`].
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use std::io::Write as _;

    pub(super) const LIST: &str = r#"{"type":"record","name":"manifest_file","fields":[
        {"name":"manifest_path","type":"string","field-id":500},
        {"name":"manifest_length","type":"long","field-id":501},
        {"name":"partitions","field-id":507,"default":null,"type":["null",{"type":"array","items":
            {"type":"record","name":"r508","fields":[{"name":"contains_null","type":"boolean","field-id":509}]}}]}]}"#;

    pub(super) const ENTRY: &str = r#"{"type":"record","name":"manifest_entry","fields":[
        {"name":"status","type":"int","field-id":0},
        {"name":"data_file","field-id":2,"type":{"type":"record","name":"r2","fields":[
            {"name":"file_path","type":"string","field-id":100},
            {"name":"partition","field-id":102,"type":{"type":"record","name":"r102","fields":[
                {"name":"d","type":["null",{"type":"fixed","name":"u","size":2}],"field-id":1000}]}},
            {"name":"file_size_in_bytes","type":"long","field-id":104},
            {"name":"value_counts","field-id":109,"type":{"type":"map","values":"double"}},
            {"name":"referenced_data_file","type":["null","string"],"field-id":143}]}}]}"#;

    pub(super) fn long(n: i64) -> Vec<u8> {
        let mut z = ((n << 1) ^ (n >> 63)).cast_unsigned();
        let mut out = Vec::new();
        while z >= 0x80 {
            out.push(u8::try_from(z & 0x7f).expect("7 bits") | 0x80);
            z >>= 7;
        }
        out.push(u8::try_from(z).expect("7 bits"));
        out
    }

    pub(super) fn bytes(b: &[u8]) -> Vec<u8> {
        let mut out = long(i64::try_from(b.len()).expect("short"));
        out.extend_from_slice(b);
        out
    }

    pub(super) fn file(schema: &str, codec: Option<&str>, rows: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"Obj\x01".to_vec();
        out.extend(long(1 + i64::from(codec.is_some())));
        out.extend(bytes(b"avro.schema"));
        out.extend(bytes(schema.as_bytes()));
        if let Some(c) = codec {
            out.extend(bytes(b"avro.codec"));
            out.extend(bytes(c.as_bytes()));
        }
        out.extend(long(0));
        out.extend([7; 16]);
        let mut data = rows.concat();
        if codec == Some("deflate") {
            let mut e =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&data).expect("write");
            data = e.finish().expect("finish");
        }
        out.extend(long(i64::try_from(rows.len()).expect("few")));
        out.extend(bytes(&data));
        out.extend([7; 16]);
        out
    }

    pub(super) fn entry(status: i64, path: &str, size: i64, referenced: Option<&str>) -> Vec<u8> {
        let mut out = long(status);
        out.extend(bytes(path.as_bytes()));
        out.extend([long(1), vec![9, 9]].concat());
        out.extend(long(size));
        // A map block with a negative count carries its size: 1 entry of 10 bytes.
        out.extend([long(-1), long(10), bytes(b"k"), vec![0; 8], long(0)].concat());
        match referenced {
            Some(r) => out.extend([long(1), bytes(r.as_bytes())].concat()),
            None => out.extend(long(0)),
        }
        out
    }

    /// A row of a [`LIST`] file, without partition summaries.
    pub(super) fn list_row(path: &str, length: i64) -> Vec<u8> {
        [bytes(path.as_bytes()), long(length), long(0)].concat()
    }
}
