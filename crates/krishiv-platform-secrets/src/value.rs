// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A secret's plain value: zeroed on drop, never printed or serialized.

use std::fmt;

use zeroize::Zeroizing;

/// The largest value the store takes: 64 KiB. Larger is `KRISHIV_SECRET_TOO_LARGE`.
pub const MAX_VALUE_LEN: usize = 64 * 1024;

/// A secret's value. No `Display`, `Clone` or serde; `Debug` shows the length only; [`expose`](Self::expose) is the
/// one accessor.
pub struct SecretValue(Zeroizing<Vec<u8>>);

impl SecretValue {
    /// Takes a value the caller already holds in a zeroizing buffer.
    #[must_use]
    pub fn from_zeroizing(bytes: Zeroizing<Vec<u8>>) -> Self {
        Self(bytes)
    }

    /// The value's bytes.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretValue({} bytes)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_shows_the_length_only() {
        let v = SecretValue::from_zeroizing(Zeroizing::new(b"hunter2".to_vec()));
        assert_eq!(format!("{v:?}"), "SecretValue(7 bytes)");
        assert_eq!(v.expose(), b"hunter2");
    }
}
