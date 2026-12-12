// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A writer of Avro object container files (Avro 1.11 "Object Container Files"), for the manifest and manifest list
//! a sample table's first snapshot names (AO1-5). The catalog writes only these two small files, so this is the
//! `null` codec, one block, and the few value kinds a manifest uses; the schema is the caller's JSON, written as is.
//! [`crate::iceberg::commit::avro`] reads what this writes (the round-trip tests).

/// A value to encode, in the order of the writer's schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Datum {
    /// `null`, or a union's `null` branch through [`Datum::Union`].
    Null,
    /// `int` or `long`: both are zig-zag variable-length integers on the wire.
    Long(i64),
    /// `string` or `bytes`.
    Bytes(Vec<u8>),
    /// A union's branch (its index in the union) and its value.
    Union(u32, Box<Datum>),
    /// A record's fields, in the schema's order.
    Record(Vec<Datum>),
}

impl Datum {
    /// A `string`.
    #[must_use]
    pub fn text(s: &str) -> Self {
        Self::Bytes(s.as_bytes().to_vec())
    }

    /// A `["null", "long"]` union holding `v`.
    #[must_use]
    pub fn some_long(v: i64) -> Self {
        Self::Union(1, Box::new(Self::Long(v)))
    }
}

/// Appends `v` as Avro's zig-zag variable-length integer.
pub fn put_long(out: &mut Vec<u8>, v: i64) {
    // The zig-zag map, as Avro defines it: 0, -1, 1, -2 ... to 0, 1, 2, 3 ...
    let mut n = (v.cast_unsigned() << 1) ^ (v >> 63).cast_unsigned();
    loop {
        let low = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_long(out, i64::try_from(b.len()).unwrap_or(i64::MAX));
    out.extend_from_slice(b);
}

/// Appends `d`'s binary encoding.
pub fn put_datum(out: &mut Vec<u8>, d: &Datum) {
    match d {
        Datum::Null => {}
        Datum::Long(v) => put_long(out, *v),
        Datum::Bytes(b) => put_bytes(out, b),
        Datum::Union(branch, v) => {
            put_long(out, i64::from(*branch));
            put_datum(out, v);
        }
        Datum::Record(fields) => {
            for f in fields {
                put_datum(out, f);
            }
        }
    }
}

/// A whole container file: `schema` (Avro schema JSON), the extra file `metadata` (Iceberg's `schema`,
/// `format-version` and the like) and `rows`, in one block of the `null` codec, ending with `sync`.
#[must_use]
pub fn container(
    schema: &str,
    metadata: &[(&str, String)],
    rows: &[Datum],
    sync: [u8; 16],
) -> Vec<u8> {
    let mut out = b"Obj\x01".to_vec();
    let entries = 2 + metadata.len();
    put_long(&mut out, i64::try_from(entries).unwrap_or(i64::MAX));
    put_bytes(&mut out, b"avro.schema");
    put_bytes(&mut out, schema.as_bytes());
    put_bytes(&mut out, b"avro.codec");
    put_bytes(&mut out, b"null");
    for (k, v) in metadata {
        put_bytes(&mut out, k.as_bytes());
        put_bytes(&mut out, v.as_bytes());
    }
    put_long(&mut out, 0);
    out.extend_from_slice(&sync);
    if !rows.is_empty() {
        let mut block = Vec::new();
        for r in rows {
            put_datum(&mut block, r);
        }
        put_long(&mut out, i64::try_from(rows.len()).unwrap_or(i64::MAX));
        put_bytes(&mut out, &block);
        out.extend_from_slice(&sync);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(v: i64) -> Vec<u8> {
        let mut out = Vec::new();
        put_long(&mut out, v);
        out
    }

    #[test]
    fn longs_are_zig_zag_varints() {
        assert_eq!(long(0), [0]);
        assert_eq!(long(-1), [1]);
        assert_eq!(long(1), [2]);
        assert_eq!(long(-64), [0x7f]);
        assert_eq!(long(64), [0x80, 0x01]);
        assert_eq!(long(300), [0xd8, 0x04]);
        assert_eq!(long(i64::MIN).len(), 10);
        assert_eq!(long(i64::MAX).len(), 10);
    }

    #[test]
    fn a_union_writes_its_branch_then_its_value() {
        let mut out = Vec::new();
        put_datum(&mut out, &Datum::some_long(3));
        put_datum(&mut out, &Datum::Union(0, Box::new(Datum::Null)));
        put_datum(&mut out, &Datum::text("ab"));
        assert_eq!(out, [2, 6, 0, 4, b'a', b'b']);
    }
}
