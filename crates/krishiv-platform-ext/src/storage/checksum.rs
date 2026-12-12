// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! S3's SHA-256 checksum shapes: standard base64, an object's full SHA-256 and the one-part composite a
//! one-part multipart copy gets.

use sha2::{Digest as _, Sha256};

/// Standard base64 with padding, as S3 gives `x-amz-checksum-sha256`.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(
                    ALPHABET[usize::try_from((n >> shift) & 63).unwrap_or(0)],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The digest a full SHA-256 checksum (`x-amz-checksum-sha256` of one request: 44 base64 characters, no
/// `-<parts>` end) names; `None` for a composite or anything that is not that exact shape.
#[must_use]
pub fn full_sha256_digest(checksum: &str) -> Option<[u8; 32]> {
    fn value(c: u8) -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    }
    let body = checksum.strip_suffix('=')?;
    if body.len() != 43 {
        return None;
    }
    let mut bytes = Vec::with_capacity(33);
    for chunk in body.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= value(*c)? << (18 - 6 * i);
        }
        let [_, b0, b1, b2] = n.to_be_bytes();
        bytes.extend_from_slice(&[b0, b1, b2][..chunk.len() - 1]);
    }
    let digest: [u8; 32] = bytes.try_into().ok()?;
    // A non-canonical spelling (stray low bits) is not the store's.
    (base64(&digest) == checksum).then_some(digest)
}

/// The full SHA-256 of `bytes`, as S3 writes it (`x-amz-checksum-sha256` of a one-request `PutObject`).
#[must_use]
pub fn full_sha256(bytes: &[u8]) -> String {
    base64(&Sha256::digest(bytes))
}

/// The checksum S3 gives a one-part multipart object whose part's SHA-256 is `digest`: base64 of the SHA-256 of
/// the raw digest, then `-1` (a one-part copy of a source with that full SHA-256).
#[must_use]
pub fn one_part_composite(digest: &[u8; 32]) -> String {
    format!("{}-1", base64(&Sha256::digest(digest)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_checksum_gives_its_digest_and_a_composite_none() {
        let digest: [u8; 32] = Sha256::digest(b"abc").into();
        assert_eq!(full_sha256_digest(&base64(&digest)), Some(digest));
        assert_eq!(full_sha256_digest(&one_part_composite(&digest)), None);
        assert_eq!(full_sha256_digest(""), None);
        assert_eq!(full_sha256_digest(&"A".repeat(44)), None);
        let canonical = base64(&digest);
        // The last character before `=` carries two unused bits: one set is not the canonical spelling.
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut stray = canonical.clone().into_bytes();
        let at = ALPHABET.iter().position(|c| *c == stray[42]).unwrap_or(0);
        stray[42] = ALPHABET[at ^ 1];
        assert_eq!(
            full_sha256_digest(&String::from_utf8(stray).unwrap_or_default()),
            None
        );
        assert_eq!(full_sha256_digest(&canonical.replace('=', "*")), None);
    }

    #[test]
    fn base64_matches_rfc_4648_and_s3() {
        for (bytes, want) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (&b"foo"[..2], "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff], "+/8="),
        ] {
            assert_eq!(base64(bytes), want);
        }
        assert_eq!(
            full_sha256(b""),
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
        );
    }

    #[test]
    fn one_part_composite_hashes_the_raw_digest() {
        let digest: [u8; 32] = Sha256::digest(b"hello").into();
        let want = format!("{}-1", base64(&Sha256::digest(digest)));
        assert_eq!(one_part_composite(&digest), want);
        assert!(one_part_composite(&digest).ends_with("-1"));
        assert_ne!(
            one_part_composite(&digest),
            format!("{}-1", base64(&digest))
        );
    }
}
