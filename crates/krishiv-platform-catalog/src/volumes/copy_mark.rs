// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The copy worker's mark and the own-copy rule.
//!
//! - [`CopyKeys`]: the region's `platformd` keys, the current one and the previous one (both accepted);
//!   [`CopyKeys::mark`] makes the `krishiv-copy` value, an HMAC-SHA256 over (file id, `version_seq`,
//!   `staged_etag`), and [`CopyKeys::matches`] checks one in constant time.
//! - [`own_copy_test`]: which comparison proves the target holds the staging object's bytes, per case. The mark
//!   is not proof alone (anyone who can read the path can copy it onto other bytes), so the sizes and the bytes
//!   are compared as well, and a missing checksum on either side never matches another missing one.

use std::fmt;

use hmac::{Hmac, KeyInit as _, Mac as _};
use krishiv_platform_ext::storage::ObjectStat;
use krishiv_platform_ext::storage::checksum::{base64, full_sha256, one_part_composite};
use sha2::Sha256;
use uuid::Uuid;

/// The metadata name of the mark (`x-amz-meta-krishiv-copy`).
pub const COPY_MARK: &str = "krishiv-copy";

/// What a mark's MAC starts with, so a value made for another purpose under the same key never matches.
const DOMAIN: &[u8] = b"krishiv-copy/v1\0";

/// One `platformd` key of the region, keyed once (its bytes are never printed).
#[derive(Clone)]
struct CopyKey(Hmac<Sha256>);

impl CopyKey {
    fn new(bytes: &[u8]) -> Result<Self, EmptyCopyKey> {
        if bytes.is_empty() {
            return Err(EmptyCopyKey);
        }
        Hmac::<Sha256>::new_from_slice(bytes)
            .map(Self)
            .map_err(|_| EmptyCopyKey)
    }
}

impl fmt::Debug for CopyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CopyKey(..)")
    }
}

/// A key that cannot sign: empty.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("a copy mark key is empty")]
pub struct EmptyCopyKey;

/// The region's copy mark keys: the current one marks, the current and the previous one are accepted.
#[derive(Clone, Debug)]
pub struct CopyKeys {
    current: CopyKey,
    previous: Option<CopyKey>,
}

/// The version a mark names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkedVersion<'a> {
    /// The file's id.
    pub file_id: Uuid,
    /// The version's `version_seq`.
    pub version_seq: i64,
    /// The staging object's `ETag` the copy is conditional on.
    pub staged_etag: &'a str,
}

impl CopyKeys {
    /// The keys, `previous` being the one rotated out.
    ///
    /// # Errors
    /// [`EmptyCopyKey`] when either key is empty.
    pub fn new(current: Vec<u8>, previous: Option<Vec<u8>>) -> Result<Self, EmptyCopyKey> {
        Ok(Self {
            current: CopyKey::new(&current)?,
            previous: previous.as_deref().map(CopyKey::new).transpose()?,
        })
    }

    /// The `krishiv-copy` value for `version`, under the current key.
    #[must_use]
    pub fn mark(&self, version: &MarkedVersion<'_>) -> String {
        base64(&mac(&self.current, version))
    }

    /// Whether `value` is the mark of `version` under the current or the previous key (constant time).
    #[must_use]
    pub fn matches(&self, version: &MarkedVersion<'_>, value: &str) -> bool {
        let current = same(
            base64(&mac(&self.current, version)).as_bytes(),
            value.as_bytes(),
        );
        let previous = self
            .previous
            .as_ref()
            .is_some_and(|key| same(base64(&mac(key, version)).as_bytes(), value.as_bytes()));
        current | previous
    }
}

/// The MAC over the domain, the file id (16 bytes), `version_seq` (8 bytes, big-endian) and then `staged_etag`:
/// every part before the last has a fixed length, so no two versions give one message.
fn mac(key: &CopyKey, version: &MarkedVersion<'_>) -> [u8; 32] {
    let mut mac = key.0.clone();
    mac.update(DOMAIN);
    mac.update(version.file_id.as_bytes());
    mac.update(&version.version_seq.to_be_bytes());
    mac.update(version.staged_etag.as_bytes());
    mac.finalize().into_bytes().into()
}

/// Equal bytes, without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The `krishiv-copy` value among an object's metadata, if any.
#[must_use]
pub fn mark_of(metadata: &[(String, String)]) -> Option<&str> {
    metadata
        .iter()
        .find(|(name, _)| name == COPY_MARK)
        .map(|(_, value)| value.as_str())
}

/// How the bytes of a marked target of the staging object's size are compared with the staging object's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnCopyTest {
    /// The target's checksum must be this value (case 1, an empty object: the full SHA-256 of no bytes).
    TargetChecksum(String),
    /// Read the staging bytes once and hash them; the target's checksum must be their one-part composite (case 2,
    /// [`staged_digest_matches`]).
    StagingDigest,
    /// Read and hash both objects and compare the two SHA-256s (case 3: no SHA-256 on one side).
    HashBoth,
}

/// The first part of the own-copy rule: the target carries `version`'s mark and has the staging object's size.
/// `false` is an outside write; `true` goes on to [`own_copy_test`].
#[must_use]
pub fn marked_and_sized(
    keys: &CopyKeys,
    version: &MarkedVersion<'_>,
    target: &ObjectStat,
    staged_size: u64,
) -> bool {
    target.size == staged_size
        && mark_of(&target.metadata).is_some_and(|v| keys.matches(version, v))
}

/// Which comparison of the bytes decides the own-copy rule, from the staging object's size and SHA-256 (the
/// row's `checksum`) and the target's checksum.
#[must_use]
pub fn own_copy_test(
    staged_size: u64,
    staged_checksum: Option<&str>,
    target_checksum: Option<&str>,
) -> OwnCopyTest {
    match (staged_size, staged_checksum, target_checksum) {
        (_, _, None) => OwnCopyTest::HashBoth,
        (0, _, Some(_)) => OwnCopyTest::TargetChecksum(full_sha256(b"")),
        (_, Some(_), Some(_)) => OwnCopyTest::StagingDigest,
        (_, None, Some(_)) => OwnCopyTest::HashBoth,
    }
}

/// Whether `target_checksum` is what a copy of bytes whose full SHA-256 is `staged_digest` gets: the one-part
/// composite on an S3 `sha256` store, or the full SHA-256 where the store hashes the whole target (a folder store).
#[must_use]
pub fn staged_digest_matches(staged_digest: &[u8; 32], target_checksum: &str) -> bool {
    let composite = one_part_composite(staged_digest);
    let full = base64(staged_digest);
    same(composite.as_bytes(), target_checksum.as_bytes())
        | same(full.as_bytes(), target_checksum.as_bytes())
}

#[cfg(test)]
mod tests {
    use sha2::Digest as _;

    use super::*;

    fn version(etag: &str) -> MarkedVersion<'_> {
        MarkedVersion {
            file_id: Uuid::from_u128(7),
            version_seq: 3,
            staged_etag: etag,
        }
    }

    fn stat(size: u64, metadata: Vec<(String, String)>) -> ObjectStat {
        ObjectStat {
            etag: "\"e\"".to_owned(),
            size,
            checksum_sha256: None,
            version_id: None,
            metadata,
        }
    }

    #[test]
    fn a_mark_names_one_version_under_one_key() -> Result<(), EmptyCopyKey> {
        let keys = CopyKeys::new(b"k1".to_vec(), None)?;
        let mark = keys.mark(&version("\"a\""));
        assert!(keys.matches(&version("\"a\""), &mark));
        assert!(!keys.matches(&version("\"b\""), &mark));
        let other_seq = MarkedVersion {
            version_seq: 4,
            ..version("\"a\"")
        };
        assert!(!keys.matches(&other_seq, &mark));
        let other_file = MarkedVersion {
            file_id: Uuid::from_u128(8),
            ..version("\"a\"")
        };
        assert!(!keys.matches(&other_file, &mark));
        assert!(!keys.matches(&version("\"a\""), ""));
        assert!(!keys.matches(&version("\"a\""), &mark[1..]));
        let other_key = CopyKeys::new(b"k2".to_vec(), None)?;
        assert!(!other_key.matches(&version("\"a\""), &mark));
        Ok(())
    }

    #[test]
    fn the_previous_key_is_accepted_and_the_current_one_marks() -> Result<(), EmptyCopyKey> {
        let old = CopyKeys::new(b"old".to_vec(), None)?;
        let rotated = CopyKeys::new(b"new".to_vec(), Some(b"old".to_vec()))?;
        let v = version("\"a\"");
        assert!(rotated.matches(&v, &old.mark(&v)));
        assert_ne!(rotated.mark(&v), old.mark(&v));
        let next = CopyKeys::new(b"next".to_vec(), Some(b"new".to_vec()))?;
        assert!(!next.matches(&v, &old.mark(&v)));
        Ok(())
    }

    #[test]
    fn the_mark_is_the_hmac_of_the_fixed_layout() -> Result<(), EmptyCopyKey> {
        let keys = CopyKeys::new(b"key".to_vec(), None)?;
        let v = version("\"etag\"");
        let mut want = Hmac::<Sha256>::new_from_slice(b"key").map_err(|_| EmptyCopyKey)?;
        want.update(b"krishiv-copy/v1\0");
        want.update(&7u128.to_be_bytes());
        want.update(&3i64.to_be_bytes());
        want.update(b"\"etag\"");
        assert_eq!(keys.mark(&v), base64(&want.finalize().into_bytes()));
        Ok(())
    }

    #[test]
    fn empty_keys_are_refused_and_never_printed() -> Result<(), EmptyCopyKey> {
        assert_eq!(CopyKeys::new(Vec::new(), None).err(), Some(EmptyCopyKey));
        assert_eq!(
            CopyKeys::new(b"k".to_vec(), Some(Vec::new())).err(),
            Some(EmptyCopyKey)
        );
        let keys = CopyKeys::new(b"secret-bytes".to_vec(), Some(b"older".to_vec()))?;
        let shown = format!("{keys:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("older"),
            "{shown}"
        );
        Ok(())
    }

    #[test]
    fn marked_and_sized_needs_the_mark_and_the_size() -> Result<(), EmptyCopyKey> {
        let keys = CopyKeys::new(b"k".to_vec(), None)?;
        let v = version("\"a\"");
        let good = vec![(COPY_MARK.to_owned(), keys.mark(&v))];
        assert!(marked_and_sized(&keys, &v, &stat(5, good.clone()), 5));
        assert!(!marked_and_sized(&keys, &v, &stat(6, good), 5));
        assert!(!marked_and_sized(&keys, &v, &stat(5, Vec::new()), 5));
        let forged = vec![(COPY_MARK.to_owned(), "bWFyaw==".to_owned())];
        assert!(!marked_and_sized(&keys, &v, &stat(5, forged), 5));
        let other_name = vec![("other".to_owned(), keys.mark(&v))];
        assert!(!marked_and_sized(&keys, &v, &stat(5, other_name), 5));
        Ok(())
    }

    #[test]
    fn the_test_per_case_never_matches_null_to_null() {
        let empty = full_sha256(b"");
        assert_eq!(
            own_copy_test(0, Some("x"), Some("y")),
            OwnCopyTest::TargetChecksum(empty.clone())
        );
        assert_eq!(
            own_copy_test(0, None, Some("y")),
            OwnCopyTest::TargetChecksum(empty)
        );
        assert_eq!(own_copy_test(0, None, None), OwnCopyTest::HashBoth);
        assert_eq!(
            own_copy_test(9, Some("x"), Some("y-1")),
            OwnCopyTest::StagingDigest
        );
        assert_eq!(own_copy_test(9, Some("x"), None), OwnCopyTest::HashBoth);
        assert_eq!(own_copy_test(9, None, Some("y-1")), OwnCopyTest::HashBoth);
        assert_eq!(own_copy_test(9, None, None), OwnCopyTest::HashBoth);
    }

    #[test]
    fn a_staged_digest_matches_its_composite_or_its_full_sha256_only() {
        let digest: [u8; 32] = Sha256::digest(b"bytes").into();
        assert!(staged_digest_matches(&digest, &one_part_composite(&digest)));
        assert!(staged_digest_matches(&digest, &base64(&digest)));
        let other: [u8; 32] = Sha256::digest(b"other").into();
        assert!(!staged_digest_matches(&digest, &one_part_composite(&other)));
        assert!(!staged_digest_matches(
            &digest,
            &format!("{}-2", base64(&Sha256::digest(digest)))
        ));
        assert!(!staged_digest_matches(&digest, ""));
    }
}
