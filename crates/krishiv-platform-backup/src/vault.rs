// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The five calls a backup makes of an object store.

use krishiv_platform_ext::storage::{ObjectEntry, Prefix, S3Store, S3Transport, StorageError};
use sha2::{Digest as _, Sha256};

use crate::Place;

/// An object store for backups. [`S3Store`] is one; tests have one in memory.
pub trait Vault: Sync {
    /// Writes a new object; never replaces one.
    fn put_new(
        &self,
        key: &Prefix,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<(), StorageError>> + Send;
    /// The SHA-256 of an object of at most `max` bytes, read back from the store.
    fn sha256(
        &self,
        key: &Prefix,
        max: u64,
    ) -> impl Future<Output = Result<[u8; 32], StorageError>> + Send;
    /// An object of at most `max` bytes.
    fn read(
        &self,
        key: &Prefix,
        max: u64,
    ) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;
    /// Every object under a folder.
    fn list(
        &self,
        folder: &Prefix,
    ) -> impl Future<Output = Result<Vec<ObjectEntry>, StorageError>> + Send;
    /// Deletes one object.
    fn delete(&self, key: &Prefix) -> impl Future<Output = Result<(), StorageError>> + Send;
}

impl<T: S3Transport> Vault for S3Store<T> {
    async fn put_new(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        self.put_if_absent(key, body).await
    }

    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        S3Store::sha256(self, key, max).await
    }

    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        S3Store::read(self, key, max).await
    }

    async fn list(&self, folder: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        S3Store::list(self, folder).await
    }

    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        S3Store::delete(self, key).await
    }
}

/// A new object whose write may have been answered by silence: it counts as written only when the store has these
/// bytes.
pub(crate) async fn put_sure<V: Vault>(
    vault: &V,
    key: &Prefix,
    body: Vec<u8>,
) -> Result<(), StorageError> {
    let size = u64::try_from(body.len()).unwrap_or(u64::MAX);
    let sum: [u8; 32] = Sha256::digest(&body).into();
    match vault.put_new(key, body).await {
        Err(unknown @ StorageError::WriteUnknown { .. }) => match vault.sha256(key, size).await {
            Ok(found) if found == sum => Ok(()),
            _ => Err(unknown),
        },
        done => done,
    }
}

/// Deletes a backup's files, the manifest first: what is left of a deletion that was cut short is not a backup.
///
/// # Errors
/// The store's.
pub async fn remove<V: Vault>(vault: &V, place: Place) -> Result<(), StorageError> {
    let files = vault.list(&place.folder()?).await?;
    let manifest = place.manifest()?;
    vault.delete(&manifest).await?;
    for file in files {
        if file.key != manifest.as_str() {
            vault.delete(&Prefix::key(&file.key)?).await?;
        }
    }
    Ok(())
}
