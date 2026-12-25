// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a backup's files are: `_krishiv_backups/<installation id>/<backup id>/`.

use krishiv_platform_ext::storage::{BACKUPS_FOLDER, Prefix, StorageError};
use uuid::Uuid;

/// The manifest's file name.
pub(crate) const MANIFEST: &str = "manifest.json";

/// One backup of one installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The installation.
    pub installation_id: Uuid,
    /// The backup, a version 7 UUID.
    pub backup_id: Uuid,
}

impl Place {
    /// The folder of all backups of an installation.
    ///
    /// # Errors
    /// Never for these names; the store's own check of them.
    pub fn installation_folder(installation_id: Uuid) -> Result<Prefix, StorageError> {
        Prefix::folder(&format!("{BACKUPS_FOLDER}/{installation_id}/"))
    }

    /// The backup's folder.
    ///
    /// # Errors
    /// Never for these names; the store's own check of them.
    pub fn folder(&self) -> Result<Prefix, StorageError> {
        Prefix::folder(&format!(
            "{BACKUPS_FOLDER}/{}/{}/",
            self.installation_id, self.backup_id
        ))
    }

    pub(crate) fn manifest(&self) -> Result<Prefix, StorageError> {
        self.file(MANIFEST)
    }

    /// Whether `name` is one this crate gives a file of a backup.
    pub(crate) fn writes(name: &str) -> bool {
        name == MANIFEST
            || name.strip_prefix("part-").is_some_and(|number| {
                number.len() >= 5 && number.bytes().all(|b| b.is_ascii_digit())
            })
    }

    /// Part `number`, from 1.
    pub(crate) fn part(&self, number: usize) -> Result<Prefix, StorageError> {
        self.file(&format!("part-{number:05}"))
    }

    fn file(&self, name: &str) -> Result<Prefix, StorageError> {
        Prefix::key(&format!(
            "{BACKUPS_FOLDER}/{}/{}/{name}",
            self.installation_id, self.backup_id
        ))
    }
}
