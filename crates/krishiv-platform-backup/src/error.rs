// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What can go wrong with a backup, each case with a message an admin can act on.

use krishiv_platform_ext::storage::StorageError;

/// A backup could not be made, checked or read.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The object store failed or refused.
    #[error(transparent)]
    Store(#[from] StorageError),
    /// A stream or a local file failed.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The worker's key file or the kit cannot be used.
    #[error("the {file} cannot be used: {reason}")]
    KeyFile {
        /// `"backup key file"` or `"backup kit"`.
        file: &'static str,
        /// Why.
        reason: &'static str,
    },
    /// The backup is of another installation than the kit.
    #[error("the kit is for installation {kit}, and this backup is of installation {backup}")]
    OtherInstallation {
        /// The kit's installation.
        kit: uuid::Uuid,
        /// The backup's.
        backup: uuid::Uuid,
    },
    /// The backup names other keys than the kit's.
    #[error(
        "the backup was made with the keys {backup}, and this kit has the keys {kit}: use the kit of that time"
    )]
    OtherKeys {
        /// The kit's keys.
        kit: String,
        /// The keys the backup names.
        backup: String,
    },
    /// The manifest's signature is not the installation's.
    #[error("the backup's manifest was changed or was not signed by this installation")]
    BadSignature,
    /// The manifest is signed but does not say what it must.
    #[error("the backup's manifest cannot be used: {reason}")]
    BadManifest {
        /// Why.
        reason: &'static str,
    },
    /// The manifest is of a newer format.
    #[error("the backup's manifest has format {found}, and this version reads format {known}")]
    NewerFormat {
        /// The manifest's format.
        found: u32,
        /// The newest one known here.
        known: u32,
    },
    /// There is no backup: no manifest.
    #[error("there is no finished backup {backup}: its manifest is not in the store")]
    NoManifest {
        /// The backup.
        backup: uuid::Uuid,
    },
    /// A part is missing, or its bytes are not the ones the manifest names.
    #[error("part {number} of the backup is missing or was changed")]
    BadPart {
        /// The part's number, from 1.
        number: usize,
    },
    /// The backup has more parts than names for them.
    #[error("the backup is larger than {max} parts")]
    TooManyParts {
        /// The limit.
        max: usize,
    },
    /// Encryption failed.
    #[error("the backup could not be encrypted")]
    Encrypt(#[source] age::EncryptError),
    /// The parts are as signed, but the kit does not decrypt them.
    #[error("the backup could not be decrypted with this kit")]
    Decrypt(#[source] age::DecryptError),
    /// The decrypted stream does not start as a backup does.
    #[error("the decrypted backup cannot be read: {reason}")]
    BadContents {
        /// Why.
        reason: &'static str,
    },
}

impl BackupError {
    /// An I/O error of the backup's stream: this crate's own error where one is inside, else [`BackupError::Io`].
    #[must_use]
    pub fn from_stream(what: &'static str, error: std::io::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(own) => own,
            Err(source) => Self::Io { what, source },
        }
    }
}
