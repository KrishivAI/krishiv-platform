// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The root key: what wraps organization keys, outside the database.
//!
//! The root wraps organization keys only, never a data key or a value. Implementations: the file root of the
//! secrets module (the core's default), and one crate per key service (TA1.14). Every implementation passes the
//! suite of `krishiv-platform-ext-tests`.

use std::fmt;
use std::future::Future;

use uuid::Uuid;
use zeroize::Zeroizing;

/// Which root wrapped a key: `<provider>:<id>`, e.g. `file:rk_7Q2xT9pLmA` or `aws-kms:arn:aws:kms:...`.
///
/// Stored in `org_keys.root_key_ref` and bound into the organization key's associated data.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RootKeyRef(String);

impl RootKeyRef {
    /// A ref from its stored text. `None` unless it is `<provider>:<id>` with a provider of lowercase ASCII
    /// letters, digits and `-`, and an id that is not empty and holds no whitespace or control character.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (provider, id) = text.split_once(':')?;
        let provider_ok = !provider.is_empty()
            && provider
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let id_ok = !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control());
        (provider_ok && id_ok).then(|| Self(text.to_owned()))
    }

    /// The provider part, before the first `:` (`file`, `aws-kms`, ...).
    #[must_use]
    pub fn provider(&self) -> &str {
        self.0.split_once(':').map_or("", |(p, _)| p)
    }

    /// The whole ref, as stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RootKeyRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A 32-byte key (an organization key or a data key), zeroed on drop.
///
/// Deliberately not `Debug`, `Display`, `Clone` or serde: a key is never printed, copied or sent.
#[expect(missing_debug_implementations, reason = "a key is never printed")]
pub struct Key32(Zeroizing<[u8; 32]>);

impl Key32 {
    /// Takes ownership of the bytes; the caller zeroes its own copy (pass a temporary).
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// A key read from a slice; `None` unless it is exactly 32 bytes.
    #[must_use]
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut key = Zeroizing::new([0_u8; 32]);
        if bytes.len() != key.len() {
            return None;
        }
        key.copy_from_slice(bytes);
        Some(Self(key))
    }

    /// The key's bytes, for the cipher only.
    #[must_use]
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

/// A root's output for one key: opaque bytes of any length, each implementation's own versioned encoding.
///
/// The store keeps it as one `bytea` and never reads inside it. `Debug` shows the length only.
#[derive(Clone, PartialEq, Eq)]
pub struct Wrapped(Vec<u8>);

impl Wrapped {
    /// Wraps the stored bytes.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes, as stored.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The bytes, by value.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl fmt::Debug for Wrapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Wrapped({} bytes)", self.0.len())
    }
}

/// The three cases a caller of a root acts on. Messages never hold key or wrapped bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RootKeyError {
    /// The key service is down or timed out: retry later (`KRISHIV_SECRET_KEY_UNAVAILABLE`, 503).
    #[error("root key {key_ref} is unavailable: {reason}")]
    Unavailable {
        /// The ref that was asked.
        key_ref: String,
        /// What the provider said, without key material.
        reason: String,
    },
    /// The key is disabled or our grant was removed, e.g. Enterprise's switch-off (`KRISHIV_SECRET_KEY_REFUSED`, 423).
    #[error("root key {key_ref} refused the request")]
    Refused {
        /// The ref that was asked.
        key_ref: String,
    },
    /// Wrong key, unknown ref or format, changed associated data or tampered bytes (`KRISHIV_SECRET_UNREADABLE`).
    #[error("root key {key_ref} did not open the key")]
    NotOpened {
        /// The ref that was asked.
        key_ref: String,
    },
}

/// The root key interface. Futures are `Send`; callers are generic over the implementation (no `dyn`).
///
/// `aad` is the caller's associated data, bound byte for byte: a provider whose associated data is bytes takes
/// it as is; a provider whose associated data is a map takes exactly one entry, [`MAP_AAD_KEY`] =
/// [`map_aad_value`]`(aad)`, on both calls. A provider with no associated data is not a `RootKey`.
pub trait RootKey: Send + Sync {
    /// The ref new organization keys of `organization` are wrapped under.
    fn current(&self, organization: Uuid) -> RootKeyRef;

    /// Wraps a 32-byte key under `key_ref`, binding `aad`.
    fn wrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        key: &Key32,
    ) -> impl Future<Output = Result<Wrapped, RootKeyError>> + Send;

    /// Opens what [`wrap`](Self::wrap) made under the same ref and `aad`; anything else is
    /// [`RootKeyError::NotOpened`].
    fn unwrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        wrapped: &Wrapped,
    ) -> impl Future<Output = Result<Key32, RootKeyError>> + Send;
}

/// The one map key a map-AAD key service (AWS KMS `EncryptionContext`) gets.
pub const MAP_AAD_KEY: &str = "krishiv-aad";

/// The value of the [`MAP_AAD_KEY`] entry: `aad` in base64url without padding (RFC 4648 §5).
#[must_use]
pub fn map_aad_value(aad: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(aad.len().div_ceil(3) * 4);
    for chunk in aad.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = chunk.len() + 1;
        for i in 0..chars {
            let index = (n >> (18 - 6 * i)) & 0x3f;
            out.push(char::from(ALPHABET[index as usize]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_parses_provider_and_id() {
        let r = RootKeyRef::parse("file:rk_7Q2xT9pLmA");
        assert_eq!(r.as_ref().map(RootKeyRef::provider), Some("file"));
        assert_eq!(
            r.as_ref().map(RootKeyRef::as_str),
            Some("file:rk_7Q2xT9pLmA")
        );
        assert_eq!(
            r.map(|r| r.to_string()).as_deref(),
            Some("file:rk_7Q2xT9pLmA")
        );
        let arn = RootKeyRef::parse("aws-kms:arn:aws:kms:eu-west-1:1:key/a");
        assert_eq!(
            arn.as_ref().map(RootKeyRef::provider),
            Some("aws-kms"),
            "an id may hold ':'"
        );
    }

    #[test]
    fn ref_refuses_malformed_text() {
        for bad in [
            "",
            "file",
            ":id",
            "file:",
            "File:id",
            "fi le:id",
            "file:a b",
            "file:a\nb",
            "fi_le:id",
        ] {
            assert!(RootKeyRef::parse(bad).is_none(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn key32_from_slice_takes_exactly_32_bytes() {
        assert!(Key32::from_slice(&[7; 31]).is_none());
        assert!(Key32::from_slice(&[7; 33]).is_none());
        let k = Key32::from_slice(&[7; 32]);
        assert_eq!(k.as_ref().map(Key32::expose), Some(&[7; 32]));
        assert_eq!(Key32::from_bytes([9; 32]).expose(), &[9; 32]);
    }

    #[test]
    fn wrapped_is_opaque_and_debug_shows_only_length() {
        let w = Wrapped::new(vec![0xAB; 200]);
        assert_eq!(w.as_bytes().len(), 200);
        assert_eq!(format!("{w:?}"), "Wrapped(200 bytes)");
        assert_eq!(w.clone().into_bytes(), vec![0xAB; 200]);
    }

    #[test]
    fn errors_name_the_ref_and_nothing_else() {
        let e = RootKeyError::Refused {
            key_ref: "file:rk_1".into(),
        };
        assert_eq!(e.to_string(), "root key file:rk_1 refused the request");
        let e = RootKeyError::NotOpened {
            key_ref: "file:rk_1".into(),
        };
        assert_eq!(e.to_string(), "root key file:rk_1 did not open the key");
        let e = RootKeyError::Unavailable {
            key_ref: "aws-kms:k".into(),
            reason: "timeout".into(),
        };
        assert_eq!(e.to_string(), "root key aws-kms:k is unavailable: timeout");
    }

    #[test]
    fn map_aad_value_is_base64url_without_padding() {
        // RFC 4648 §10 vectors, in the URL alphabet and unpadded.
        let cases: [(&[u8], &str); 7] = [
            (b"", ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg"),
            (b"fooba", "Zm9vYmE"),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (input, want) in cases {
            assert_eq!(map_aad_value(input), want);
        }
        assert_eq!(map_aad_value(&[0xfb, 0xff]), "-_8");
    }
}
