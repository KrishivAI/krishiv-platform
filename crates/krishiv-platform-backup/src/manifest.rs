// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The signed list of a backup's parts. No names, hosts or counts of tenants: the store's owner can read it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use krishiv_platform_ext::storage::StorageError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::keys::VerifyingKey;
use crate::vault::put_sure;
use crate::{BackupError, Fingerprint, Kit, Place, Vault, Why, WorkerKeys};

/// The manifest format written here.
pub const MANIFEST_FORMAT: u32 = 1;
/// Signed before the payload, so the signature is of a backup's manifest and nothing else.
const CONTEXT: &[u8] = b"krishiv-platform-backup-manifest-v1\n";
/// Far above the manifest of the most parts there can be.
const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// One part of the encrypted stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-256 in hexadecimal.
    pub sha256: String,
}

/// What a backup is and which files it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// [`MANIFEST_FORMAT`].
    pub format: u32,
    /// The installation.
    pub installation_id: Uuid,
    /// The backup.
    pub backup_id: Uuid,
    /// Why it was made: signed, because it decides how long the backup is kept.
    pub why: Why,
    /// The version of `platformd` that made it.
    pub platform_version: String,
    /// The release of the database's schema.
    pub schema_release: String,
    /// The newest migration in the database.
    pub newest_migration: i64,
    /// The database server's version.
    pub postgres_version: String,
    /// When it was started.
    pub started_at: Timestamp,
    /// When its last part was written.
    pub finished_at: Timestamp,
    /// The keys it was made with.
    pub keys: Fingerprint,
    /// The install authority of the time.
    pub authority_fingerprint: String,
    /// Its parts, in order.
    pub parts: Vec<Part>,
}

impl Manifest {
    /// The bytes of all parts together, `None` past `u64`.
    #[must_use]
    pub fn size_bytes(&self) -> Option<u64> {
        self.parts
            .iter()
            .try_fold(0_u64, |sum, part| sum.checked_add(part.size))
    }
}

/// The file: the payload is JSON in a string, so what is signed is these bytes and not a reading of them.
#[derive(Serialize, Deserialize)]
struct SignedFile {
    payload: String,
    signature: String,
}

/// The one field read before the others.
#[derive(Deserialize)]
struct FormatOnly {
    format: u32,
}

/// The one field read of a manifest that is not signed by the expected keys, to say which ones are needed.
#[derive(Deserialize)]
struct KeysOnly {
    keys: Fingerprint,
}

fn message(payload: &str) -> Vec<u8> {
    [CONTEXT, payload.as_bytes()].concat()
}

/// Signs `manifest` and writes it, as the last file of its backup.
///
/// # Errors
/// [`BackupError::BadManifest`] when its keys are not `keys`; [`BackupError::Store`].
pub async fn put_manifest<V: Vault>(
    vault: &V,
    keys: &WorkerKeys,
    manifest: &Manifest,
) -> Result<(), BackupError> {
    if manifest.keys != keys.fingerprint() || manifest.format != MANIFEST_FORMAT {
        return Err(bad("it names other keys or another format"));
    }
    let payload = serde_json::to_string(manifest).map_err(|_| bad("it is not written as JSON"))?;
    let signature = STANDARD.encode(keys.sign(&message(&payload)));
    let file = serde_json::to_vec(&SignedFile { payload, signature })
        .map_err(|_| bad("it is not written as JSON"))?;
    let place = Place {
        installation_id: manifest.installation_id,
        backup_id: manifest.backup_id,
    };
    Ok(put_sure(vault, &place.manifest()?, file).await?)
}

/// Reads the manifest of the backup at `place` and checks its signature before anything it says is used.
///
/// # Errors
/// [`BackupError::OtherInstallation`], [`BackupError::NoManifest`], [`BackupError::OtherKeys`],
/// [`BackupError::BadSignature`], [`BackupError::NewerFormat`], [`BackupError::BadManifest`] or
/// [`BackupError::Store`].
pub async fn fetch_manifest<V: Vault>(
    vault: &V,
    kit: &Kit,
    place: Place,
) -> Result<Manifest, BackupError> {
    if place.installation_id != kit.installation_id() {
        return Err(BackupError::OtherInstallation {
            kit: kit.installation_id(),
            backup: place.installation_id,
        });
    }
    fetch(vault, kit.verifying(), kit.fingerprint(), place).await
}

/// [`fetch_manifest`] for the worker, which has no kit: `Ok` only for a backup these very keys signed.
///
/// # Errors
/// As [`fetch_manifest`], without [`BackupError::OtherInstallation`].
pub async fn own_manifest<V: Vault>(
    vault: &V,
    keys: &WorkerKeys,
    place: Place,
) -> Result<Manifest, BackupError> {
    fetch(vault, keys.verifying(), &keys.fingerprint(), place).await
}

async fn fetch<V: Vault>(
    vault: &V,
    verifying: &VerifyingKey,
    fingerprint: &Fingerprint,
    place: Place,
) -> Result<Manifest, BackupError> {
    let bytes = match vault.read(&place.manifest()?, MAX_BYTES).await {
        Err(StorageError::NotFound { .. }) => {
            return Err(BackupError::NoManifest {
                backup: place.backup_id,
            });
        }
        read => read?,
    };
    // Not JSON, no signature: changed.
    let file: SignedFile = serde_json::from_slice(&bytes).map_err(|_| BackupError::BadSignature)?;
    let signature = STANDARD
        .decode(&file.signature)
        .map_err(|_| BackupError::BadSignature)?;
    if !verifying.verify(&message(&file.payload), &signature) {
        // Only a hint for the message: nothing here is signed by a known key.
        return Err(match serde_json::from_str::<KeysOnly>(&file.payload) {
            Ok(named) if is_sum(named.keys.as_str()) && named.keys != *fingerprint => {
                BackupError::OtherKeys {
                    kit: fingerprint.to_string(),
                    backup: named.keys.to_string(),
                }
            }
            _ => BackupError::BadSignature,
        });
    }
    let FormatOnly { format } =
        serde_json::from_str(&file.payload).map_err(|_| bad("it has no format"))?;
    if format != MANIFEST_FORMAT {
        return Err(BackupError::NewerFormat {
            found: format,
            known: MANIFEST_FORMAT,
        });
    }
    let manifest: Manifest =
        serde_json::from_str(&file.payload).map_err(|_| bad("a field is missing or wrong"))?;
    // A signed manifest copied to another backup's folder.
    if manifest.installation_id != place.installation_id || manifest.backup_id != place.backup_id {
        return Err(bad("it is of another backup"));
    }
    if manifest.keys != *fingerprint {
        return Err(bad("it names other keys than it is signed with"));
    }
    if manifest.parts.is_empty() || manifest.size_bytes().is_none() {
        return Err(bad("it has no parts, or too large ones"));
    }
    Ok(manifest)
}

/// Whether `text` is a SHA-256 in hexadecimal, so an unsigned value can be shown.
fn is_sum(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn bad(reason: &'static str) -> BackupError {
    BackupError::BadManifest { reason }
}
