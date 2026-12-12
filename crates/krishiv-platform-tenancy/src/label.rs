// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A workspace's `endpoint_label` (`tenancy.md` section 2 points 2 and 3): 26 characters of lower-case base-32
//! (`a` to `z`, `2` to `7`), the first drawn from the 26 letters, a little over 129 random bits; never derived
//! from the id. The same function makes an organization's host label in phase 4.
//!
//! The randomness is the operating system's, read through version 4 UUIDs (`uuid`'s `v4` feature calls
//! `getrandom`), so no new dependency: of a v4 UUID's 128 bits the 6 version and variant bits are fixed, and
//! only the other 122 are taken.

use uuid::Uuid;

/// The label's length.
pub const LABEL_LEN: usize = 26;

/// The label alphabet (RFC 4648 base-32, lower case).
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The random bit ranges of a v4 UUID as a `u128` (low bit 0): below the variant (bits 62, 63), between it and
/// the version (bits 76 to 79), and above the version.
const RANDOM_RANGES: [(u32, u32); 3] = [(0, 62), (64, 76), (80, 128)];

/// Random bits, taken from fresh v4 UUIDs a few at a time.
#[derive(Default)]
struct Bits {
    pool: u128,
    count: u32,
}

impl Bits {
    fn refill(&mut self) {
        let fresh = Uuid::new_v4().as_u128();
        let mut pool = 0u128;
        let mut count = 0u32;
        for (low, high) in RANDOM_RANGES {
            let width = high - low;
            pool |= ((fresh >> low) & ((1u128 << width) - 1)) << count;
            count += width;
        }
        self.pool = pool;
        self.count = count;
    }

    /// `n` (at most 8) random bits.
    fn take(&mut self, n: u32) -> u8 {
        if self.count < n {
            self.refill();
        }
        let value = u8::try_from(self.pool & ((1u128 << n) - 1)).unwrap_or(0);
        self.pool >>= n;
        self.count -= n;
        value
    }
}

/// A new label: a letter, then 25 characters of the lowercase base32 alphabet (`a`-`z`, `2`-`7`).
#[must_use]
pub fn new_label() -> String {
    let mut bits = Bits::default();
    let mut out = String::with_capacity(LABEL_LEN);
    // The first character: 5 bits, a value of 26 or more drawn again, so each letter is as likely.
    let first = loop {
        let v = bits.take(5);
        if v < 26 {
            break v;
        }
    };
    out.push(char::from(ALPHABET[usize::from(first)]));
    for _ in 1..LABEL_LEN {
        out.push(char::from(ALPHABET[usize::from(bits.take(5))]));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn the_random_ranges_are_122_bits() {
        let total: u32 = RANDOM_RANGES.iter().map(|(l, h)| h - l).sum();
        assert_eq!(total, 122);
    }

    #[test]
    fn a_label_is_26_host_name_characters_beginning_with_a_letter() {
        let mut firsts = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for _ in 0..2_000 {
            let label = new_label();
            assert_eq!(label.len(), LABEL_LEN);
            assert!(label.bytes().all(|b| ALPHABET.contains(&b)), "{label}");
            let first = label.as_bytes()[0];
            assert!(first.is_ascii_lowercase(), "{label}");
            firsts.insert(first);
            assert!(seen.insert(label), "a repeat");
        }
        // 2,000 draws reach every letter (a missing one has odds below 1e-30).
        assert_eq!(firsts.len(), 26);
    }

    #[test]
    fn a_label_is_never_an_id_form() {
        for _ in 0..100 {
            assert!(!krishiv_platform_types::has_id_form(&new_label()));
        }
    }
}
