// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Names of the objects made for one member.
//!
//! Kubernetes names must be DNS labels and TA4.11's ids hold `_`, so a name is never the id: it is `m-` and the
//! member UUID's 16 bytes in lower-case base32 (RFC 4648 alphabet, no padding), 28 characters. The Pod and the
//! Service take the object's name; the ConfigMap and the Secrets add a suffix. Labels keep the ids (TA2.14).

use krishiv_platform_compute_backend::MemberId;

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The 26 characters of an id's 16 bytes: another text for every id.
pub(crate) fn base32(id: &[u8; 16]) -> String {
    let mut out = String::with_capacity(26);
    let mut acc: u32 = 0;
    let mut bits = 0_u32;
    for b in id {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((acc >> bits) & 31) as usize]));
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((acc << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The `KrishivCluster` object's name, also its Pod's and its Service's.
#[must_use]
pub fn object(member: &MemberId) -> String {
    format!("m-{}", base32(member.0.as_bytes()))
}

/// The engine configuration's ConfigMap.
#[must_use]
pub fn config(member: &MemberId) -> String {
    format!("{}-cfg", object(member))
}

/// The Secret with the TLS certificate, key, verification keys and client trust anchor.
#[must_use]
pub fn trust_material(member: &MemberId) -> String {
    format!("{}-trust", object(member))
}

/// The Secret with the member's compute-internal token.
#[must_use]
pub fn member_token(member: &MemberId) -> String {
    format!("{}-tok", object(member))
}

/// The Secret with the collector's compute-internal token, which members of the platform's own operator have.
#[must_use]
pub fn collector_token(member: &MemberId) -> String {
    format!("{}-coltok", object(member))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn is_dns_label(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 63
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && !s.ends_with('-')
    }

    #[test]
    fn names_are_dns_labels_of_fixed_length() {
        for u in [
            Uuid::nil(),
            Uuid::max(),
            Uuid::from_u128(0x0193_b8a2_7c41_7d2e_8f00_1234_5678_9abc),
        ] {
            let m = MemberId(u);
            assert_eq!(object(&m).len(), 28);
            for n in [
                object(&m),
                config(&m),
                trust_material(&m),
                member_token(&m),
                collector_token(&m),
            ] {
                assert!(is_dns_label(&n), "{n}");
            }
        }
    }

    #[test]
    fn the_encoding_is_rfc_4648_base32_lower_case() {
        // RFC 4648 test vector "foobar" = "MZXW6YTBOI======"; the zero bytes after it keep the tenth symbol.
        let mut b = [0_u8; 16];
        b[..6].copy_from_slice(b"foobar");
        let n = object(&MemberId(Uuid::from_bytes(b)));
        assert!(n.starts_with("m-mzxw6ytboi"), "{n}");
        assert_eq!(
            object(&MemberId(Uuid::nil())),
            format!("m-{}", "a".repeat(26))
        );
    }

    #[test]
    fn two_members_never_share_a_name() {
        let a = MemberId(Uuid::from_u128(1));
        let b = MemberId(Uuid::from_u128(2));
        assert_ne!(object(&a), object(&b));
    }
}
