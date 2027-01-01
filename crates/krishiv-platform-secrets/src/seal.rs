// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sealed values: a caller's own small secret (first identity's TOTP seed, a
//! webhook's signing secret), kept as bytes in the caller's table. The associated data names the caller's
//! purpose and row, so a sealed value copied to another row, caller or organization does not open.
//!
//! This file holds the shapes: [`Sealed`] (its on-disk layout, read and checked before any key is loaded) and
//! [`Purpose`] (the closed list of callers). [`crate::Secrets`] seals and opens.

use crate::envelope::{Encrypted, WrappedDataKey};
use crate::error::SecretError;
use crate::value::MAX_VALUE_LEN;

/// The length of an AES-GCM nonce (96 bits).
pub const NONCE_LEN: usize = 12;
/// The length of an AES-GCM tag (128 bits).
pub const TAG_LEN: usize = 16;
/// A wrapped data key: 32 bytes and the tag.
pub const WRAPPED_KEY_LEN: usize = 32 + TAG_LEN;

/// The first byte of [`Sealed`] (an on-disk format: a reader of format N reads N-1).
const FORMAT: u8 = 1;
/// Format byte, key version (i32 big-endian), data key nonce, wrapped data key, value nonce.
const HEADER_LEN: usize = 1 + 4 + NONCE_LEN + WRAPPED_KEY_LEN + NONCE_LEN;

/// Sealed bytes, as a caller stores them: `0x01` ‖ `org_key_version` (i32 big-endian, at least 1) ‖ the data key's
/// nonce ‖ the wrapped data key ‖ the value's nonce ‖ the value's ciphertext and tag.
///
/// Only a well-formed layout is a `Sealed`: [`Sealed::parse`] refuses any other before a key is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed(Vec<u8>);

impl Sealed {
    /// Takes bytes a caller read from its table. An unknown format byte, a key version below 1, or a length outside
    /// one byte of value to [`MAX_VALUE_LEN`] (`seal` refuses an empty value) is
    /// [`SecretError::SealedUnreadable`] (`KRISHIV_SECRET_UNREADABLE`).
    ///
    /// # Errors
    /// [`SecretError::SealedUnreadable`] for bytes of another shape.
    pub fn parse(bytes: Vec<u8>) -> Result<Self, SecretError> {
        if layout_ok(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(SecretError::SealedUnreadable)
        }
    }

    /// The organization key version the bytes name. A caller keeps it in a column beside the bytes; `open` reads it from the bytes, never from that column.
    #[must_use]
    pub fn org_key_version(&self) -> i32 {
        let mut be = [0_u8; 4];
        be.copy_from_slice(&self.0[1..5]);
        i32::from_be_bytes(be)
    }

    pub(crate) fn assemble(version: i32, data_key: &WrappedDataKey, value: &Encrypted) -> Self {
        let mut bytes = Vec::with_capacity(HEADER_LEN + value.ct.len());
        bytes.push(FORMAT);
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&data_key.nonce);
        bytes.extend_from_slice(&data_key.key);
        bytes.extend_from_slice(&value.nonce);
        bytes.extend_from_slice(&value.ct);
        Self(bytes)
    }

    /// The wrapped data key and the encrypted value; `None` only for bytes `parse` refuses.
    pub(crate) fn parts(&self) -> Option<(WrappedDataKey, Encrypted)> {
        let rest = self.0.get(5..)?;
        let (&dk_nonce, rest) = rest.split_first_chunk::<NONCE_LEN>()?;
        let (&key, rest) = rest.split_first_chunk::<WRAPPED_KEY_LEN>()?;
        let (&nonce, ct) = rest.split_first_chunk::<NONCE_LEN>()?;
        let data_key = WrappedDataKey {
            nonce: dk_nonce,
            key,
        };
        let ct = ct.to_vec();
        Some((data_key, Encrypted { nonce, ct }))
    }

    /// The bytes to store.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

fn layout_ok(bytes: &[u8]) -> bool {
    let Some((&format, rest)) = bytes.split_first() else {
        return false;
    };
    let Some((version, _)) = rest.split_first_chunk::<4>() else {
        return false;
    };
    let ct_len = bytes.len().saturating_sub(HEADER_LEN);
    format == FORMAT
        && i32::from_be_bytes(*version) >= 1
        && bytes.len() >= HEADER_LEN
        && (TAG_LEN + 1..=MAX_VALUE_LEN + TAG_LEN).contains(&ct_len)
}

/// What a sealed value is for: a closed list, each with its label in the associated data and its fixed number of
/// fields after the organization, so two callers cannot share a label and a caller's field list cannot change
/// length. A new caller adds a variant here, and a line in the list of seal callers once `platformd` keeps one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Purpose {
    /// An identity's TOTP seed. Fields: the principal, the credential and the credential's kind.
    IdentityTotp,
    /// The value of the header that a workspace's lineage export sends. Fields: the workspace, the address's scheme,
    /// host and port, and the header's name, so a value set for one receiver does not open for another.
    LineageExport,
    /// The password of an organization's mail server. Fields: the host, the port (its decimal text) and the user
    /// name, so a password set for one server does not open for another.
    MailPassword,
    /// A webhook's signing secret. Fields: the workspace, the endpoint and the secret's generation (u64
    /// big-endian), so the previous secret copied into the current slot does not open as the current one.
    WebhookSigning,
}

impl Purpose {
    /// The label bound into the associated data.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IdentityTotp => "identity.totp",
            Self::LineageExport => "lineage.export",
            Self::MailPassword => "mail.password",
            Self::WebhookSigning => "webhook.signing",
        }
    }

    /// How many fields the caller passes after the organization.
    #[must_use]
    pub const fn fields(self) -> usize {
        match self {
            Self::IdentityTotp
            | Self::LineageExport
            | Self::MailPassword
            | Self::WebhookSigning => 3,
        }
    }

    /// `Ok` when `fields` has this purpose's length.
    ///
    /// # Errors
    /// [`SecretError::SealFields`] for another number of fields (a bug in the caller).
    pub fn check(self, fields: &[&[u8]]) -> Result<(), SecretError> {
        if fields.len() == self.fields() {
            Ok(())
        } else {
            Err(SecretError::SealFields {
                purpose: self.label(),
                expected: self.fields(),
                got: fields.len(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(version: i32, ct_len: usize) -> Vec<u8> {
        let mut out = vec![FORMAT];
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&[1; NONCE_LEN]);
        out.extend_from_slice(&[7; WRAPPED_KEY_LEN]);
        out.extend_from_slice(&[2; NONCE_LEN]);
        out.extend(std::iter::repeat_n(9_u8, ct_len));
        out
    }

    #[test]
    fn layout_reads_its_key_version_and_refuses_other_shapes() -> Result<(), SecretError> {
        let sealed = Sealed::parse(layout(3, TAG_LEN + 5))?;
        assert_eq!(sealed.org_key_version(), 3);
        assert_eq!(sealed.as_bytes().len(), HEADER_LEN + TAG_LEN + 5);
        let mut other = layout(3, TAG_LEN + 5);
        other[0] = 2;
        assert!(Sealed::parse(other).is_err(), "another format");
        assert!(Sealed::parse(layout(0, TAG_LEN + 5)).is_err(), "version 0");
        assert!(
            Sealed::parse(layout(-1, TAG_LEN + 5)).is_err(),
            "a negative version"
        );
        Ok(())
    }

    #[test]
    fn bytes_cut_short_at_every_length_and_values_outside_the_bounds_do_not_parse() {
        let smallest = layout(1, TAG_LEN + 1);
        assert!(Sealed::parse(smallest.clone()).is_ok(), "one byte of value");
        for len in 0..smallest.len() {
            assert!(
                Sealed::parse(smallest[..len].to_vec()).is_err(),
                "cut short at {len}"
            );
        }
        assert!(
            Sealed::parse(layout(1, MAX_VALUE_LEN + TAG_LEN)).is_ok(),
            "at the cap"
        );
        assert!(
            Sealed::parse(layout(1, MAX_VALUE_LEN + TAG_LEN + 1)).is_err(),
            "past the cap"
        );
    }

    #[test]
    fn purposes_have_distinct_labels_and_check_their_field_count() {
        let labels: std::collections::HashSet<_> = [
            Purpose::IdentityTotp,
            Purpose::LineageExport,
            Purpose::MailPassword,
            Purpose::WebhookSigning,
        ]
        .map(Purpose::label)
        .into();
        assert_eq!(labels.len(), 4);
        let three: [&[u8]; 3] = [b"w", b"e", &1_u64.to_be_bytes()];
        assert!(Purpose::WebhookSigning.check(&three).is_ok());
        assert!(matches!(
            Purpose::WebhookSigning.check(&three[..2]),
            Err(SecretError::SealFields {
                purpose: "webhook.signing",
                expected: 3,
                got: 2
            })
        ));
    }
}
