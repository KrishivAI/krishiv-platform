// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store's failures. No variant holds a byte of a key or a value.

use std::fmt;

use krishiv_platform_ext::RootKeyError;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

/// The level of the envelope that did not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The organization key, under the root.
    OrganizationKey,
    /// The data key, under the organization key.
    DataKey,
    /// The value, under its data key.
    Value,
}

impl Level {
    /// The level's name, for messages and the log.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::OrganizationKey => "organization key",
            Self::DataKey => "data key",
            Self::Value => "value",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What a root key's error is in the log: its kind and the ref, and of a provider's own words the length only.
pub(crate) fn root_cause(error: &RootKeyError) -> Cause {
    match error {
        RootKeyError::Unavailable { key_ref, reason } => Cause::new("root key ")
            .plain(key_ref)
            .words(" is unavailable: ")
            .length_of(reason),
        RootKeyError::Refused { key_ref } => Cause::new("root key ")
            .plain(key_ref)
            .words(" refused the request"),
        RootKeyError::NotOpened { key_ref } => Cause::new("root key ")
            .plain(key_ref)
            .words(" did not open the key"),
    }
}

/// Why a secret could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// No such secret in this workspace.
    #[error("no secret {0}")]
    NotFound(Uuid),
    /// The current version's kind is not the expected one (`KRISHIV_SECRET_KIND_MISMATCH`, 409).
    #[error("KRISHIV_SECRET_KIND_MISMATCH: secret {0} is of another kind")]
    KindMismatch(Uuid),
    /// The current version's host is not the expected one (`KRISHIV_GIT_CREDENTIAL_HOST`, 409).
    #[error("KRISHIV_GIT_CREDENTIAL_HOST: secret {0} is bound to another host")]
    HostMismatch(Uuid),
    /// The value is over [`crate::MAX_VALUE_LEN`] (`KRISHIV_SECRET_TOO_LARGE`, 413).
    #[error("KRISHIV_SECRET_TOO_LARGE: {len} bytes, at most {max}", max = crate::MAX_VALUE_LEN)]
    TooLarge {
        /// The value's length.
        len: usize,
    },
    /// An empty value: there is nothing to keep.
    #[error("a secret's value is empty")]
    EmptyValue,
    /// A tag did not verify (`KRISHIV_SECRET_UNREADABLE`, 500; an alert): a wrong root, a tampered row or a bug.
    #[error("KRISHIV_SECRET_UNREADABLE: the {level} of {subject} version {version} did not open")]
    Unreadable {
        /// The secret, or the organization for an organization key.
        subject: Uuid,
        /// The secret's version, or the organization key's.
        version: u64,
        /// What did not open.
        level: Level,
    },
    /// The organization's root refused (`KRISHIV_SECRET_KEY_REFUSED`, 423).
    #[error("KRISHIV_SECRET_KEY_REFUSED: the root key of organization {0} refused")]
    KeyRefused(Uuid),
    /// The root's service is down (`KRISHIV_SECRET_KEY_UNAVAILABLE`, 503).
    #[error("KRISHIV_SECRET_KEY_UNAVAILABLE: the root key of organization {0} is unavailable")]
    KeyUnavailable(Uuid),
    /// An install-level root does not open its check (`KRISHIV_ROOT_KEY_MISMATCH`): the start is refused.
    #[error("KRISHIV_ROOT_KEY_MISMATCH: the configured root key is not the one of {0}")]
    RootKeyMismatch(String),
    /// An install-level root refused or did not answer the start check.
    #[error("the root key {0} did not answer its check")]
    RootKeyUnavailable(String),
    /// A stored row does not have the shape the schema promises (a missing key, a bad ref).
    #[error("secrets store row: {0}")]
    BadRow(&'static str),
    /// The active organization key kept changing under the write.
    #[error("the organization key of {0} changed too often during one write")]
    KeyContention(Uuid),
    /// A rewrap batch changed another number of rows than it read: a row was deleted or rewrapped meanwhile. The
    /// caller rolls the batch's transaction back and reads again.
    #[error("a rewrap batch of organization {organization} read {read} rows and changed {changed}")]
    RewrapMismatch {
        /// The organization.
        organization: Uuid,
        /// The rows the batch read and wrapped again.
        read: usize,
        /// The rows the update changed.
        changed: u64,
    },
    /// A caller passed another number of fields than its sealed value's purpose names (a bug in the caller).
    #[error("a sealed value for {purpose} takes {expected} fields, not {got}")]
    SealFields {
        /// The purpose's label.
        purpose: &'static str,
        /// The fields it takes.
        expected: usize,
        /// The fields passed.
        got: usize,
    },
    /// Sealed bytes of another layout (`KRISHIV_SECRET_UNREADABLE`, 500): an unknown format byte, a key version
    /// below 1 or a length out of bounds, decided before any key is loaded.
    #[error("KRISHIV_SECRET_UNREADABLE: sealed bytes of another layout")]
    SealedUnreadable,
    /// The operating system's random source failed.
    #[error("the operating system's random source failed")]
    Random,
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for SecretError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::from(e))
    }
}
