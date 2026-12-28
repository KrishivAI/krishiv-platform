// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Associated data: what each ciphertext is bound to. Every field is written as its length (u32 big-endian) and its
//! bytes, so no two field lists encode the same; uuids are their 16 bytes, integers are u64 big-endian. Each level
//! has its own label, so a wrapped organization key never opens as a data key or a value.

use uuid::Uuid;

use crate::seal::Purpose;

/// Builds one associated-data string.
struct Aad(Vec<u8>);

impl Aad {
    fn new(label: &str) -> Self {
        Self(Vec::with_capacity(192)).bytes(label.as_bytes())
    }

    fn bytes(mut self, field: &[u8]) -> Self {
        // Fields are ids, labels, host names and key refs, far below 4 GiB. A longer one saturates its length and
        // so fails to open; it cannot pass as another field list.
        let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(field);
        self
    }

    fn uuid(self, id: Uuid) -> Self {
        self.bytes(id.as_bytes())
    }

    fn int(self, n: u64) -> Self {
        self.bytes(&n.to_be_bytes())
    }

    /// A key version. Versions start at 1 (a `CHECK` of the schema), so the conversion never meets a negative one.
    fn key_version(self, version: i32) -> Self {
        self.int(u64::from(version.unsigned_abs()))
    }
}

/// One version of one secret: where its row belongs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SecretRow {
    pub(crate) organization: Uuid,
    pub(crate) workspace: Uuid,
    pub(crate) secret: Uuid,
    pub(crate) version: u64,
}

/// An organization key under its root.
pub(crate) fn org_key(
    install: Uuid,
    organization: Uuid,
    version: i32,
    root_key_ref: &str,
) -> Vec<u8> {
    Aad::new("krishiv.orgkey.v1")
        .uuid(install)
        .uuid(organization)
        .key_version(version)
        .bytes(root_key_ref.as_bytes())
        .0
}

/// The start check's fixed label under an install-level root.
pub(crate) fn root_check(install: Uuid, root_key_ref: &str) -> Vec<u8> {
    Aad::new("krishiv.rootcheck.v1")
        .uuid(install)
        .bytes(root_key_ref.as_bytes())
        .0
}

/// A secret version's data key under the organization key.
pub(crate) fn data_key(row: &SecretRow, org_key_version: i32) -> Vec<u8> {
    Aad::new("krishiv.datakey.v1")
        .uuid(row.organization)
        .uuid(row.workspace)
        .uuid(row.secret)
        .int(row.version)
        .key_version(org_key_version)
        .0
}

/// A secret version's value under its data key. The host carries a presence byte, so no host and an empty one
/// differ.
pub(crate) fn value(row: &SecretRow, kind: &str, host: Option<&str>) -> Vec<u8> {
    let mut host_field = vec![u8::from(host.is_some())];
    host_field.extend_from_slice(host.unwrap_or_default().as_bytes());
    Aad::new("krishiv.secret.v1")
        .uuid(row.organization)
        .uuid(row.workspace)
        .uuid(row.secret)
        .int(row.version)
        .bytes(kind.as_bytes())
        .bytes(&host_field)
        .0
}

fn sealed(label: &str, organization: Uuid, purpose: Purpose, fields: &[&[u8]]) -> Aad {
    let start = Aad::new(label)
        .uuid(organization)
        .bytes(purpose.label().as_bytes());
    fields.iter().fold(start, |aad, field| aad.bytes(field))
}

/// A sealed value's data key under the organization key.
pub(crate) fn sealed_data_key(
    organization: Uuid,
    purpose: Purpose,
    fields: &[&[u8]],
    org_key_version: i32,
) -> Vec<u8> {
    sealed("krishiv.sealkey.v1", organization, purpose, fields)
        .key_version(org_key_version)
        .0
}

/// A sealed value under its data key.
pub(crate) fn sealed_value(organization: Uuid, purpose: Purpose, fields: &[&[u8]]) -> Vec<u8> {
    sealed("krishiv.sealed.v1", organization, purpose, fields).0
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: SecretRow = SecretRow {
        organization: Uuid::from_u128(1),
        workspace: Uuid::from_u128(2),
        secret: Uuid::from_u128(3),
        version: 4,
    };

    /// The bytes are an on-disk format: a change here makes every stored value unreadable.
    #[test]
    fn the_encoding_is_fixed() {
        let mut want = Vec::new();
        want.extend_from_slice(b"\0\0\0\x12krishiv.datakey.v1");
        for id in 1..=3_u128 {
            want.extend_from_slice(b"\0\0\0\x10");
            want.extend_from_slice(&id.to_be_bytes());
        }
        for n in [4_u64, 5] {
            want.extend_from_slice(b"\0\0\0\x08");
            want.extend_from_slice(&n.to_be_bytes());
        }
        assert_eq!(data_key(&ROW, 5), want);
    }

    #[test]
    fn fields_cannot_shift_into_each_other() {
        let org = Uuid::from_u128(1);
        let p = Purpose::IdentityTotp;
        assert_ne!(
            sealed_value(org, p, &[b"ab", b"c", b""]),
            sealed_value(org, p, &[b"a", b"bc", b""])
        );
        assert_ne!(
            value(&ROW, "generic", None),
            value(&ROW, "generic", Some(""))
        );
        assert_ne!(
            sealed_value(org, p, &[b"a", b"b", b"c"]),
            sealed_value(org, Purpose::WebhookSigning, &[b"a", b"b", b"c"])
        );
    }
}
