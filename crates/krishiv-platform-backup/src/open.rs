// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Reading a backup: every part is checked against the signed manifest before a byte of it is decrypted.

use std::io::{BufReader, Read};

use age::stream::StreamReader;
use krishiv_platform_ext::storage::StorageError;
use sha2::{Digest as _, Sha256};
use tokio::runtime::Handle;

use crate::keys::hex;
use crate::seal::{MAGIC, MAX_FACTS, PART_BYTES};
use crate::{BackupError, Facts, Kit, Manifest, Part, Place, Vault};

/// The parts one after another, one in memory.
struct PartReader<'a, V> {
    vault: &'a V,
    place: Place,
    runtime: Handle,
    parts: &'a [Part],
    next: usize,
    current: Vec<u8>,
    read: usize,
}

impl<V: Vault> PartReader<'_, V> {
    /// Loads the next part; `false` after the last.
    fn load(&mut self) -> Result<bool, BackupError> {
        let Some(part) = self.parts.get(self.next) else {
            return Ok(false);
        };
        let number = self.next + 1;
        self.current = Vec::new();
        self.read = 0;
        // No part is written larger, and each is held in memory whole.
        if usize::try_from(part.size).map_or(true, |size| size > PART_BYTES) {
            return Err(BackupError::BadPart { number });
        }
        let key = self.place.part(number)?;
        let bytes = match self.runtime.block_on(self.vault.read(&key, part.size)) {
            Err(StorageError::NotFound { .. } | StorageError::TooLargeToRead { .. }) => {
                return Err(BackupError::BadPart { number });
            }
            read => read?,
        };
        if hex(&Sha256::digest(&bytes)) != part.sha256 {
            return Err(BackupError::BadPart { number });
        }
        self.current = bytes;
        self.next = number;
        Ok(true)
    }
}

impl<V: Vault> Read for PartReader<'_, V> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.read >= self.current.len() {
            if !self.load().map_err(std::io::Error::other)? {
                return Ok(0);
            }
        }
        let mut rest = self.current.get(self.read..).unwrap_or_default();
        let taken = rest.read(out)?;
        self.read += taken;
        Ok(taken)
    }
}

/// An opened backup: its facts, and the dump as a stream for `pg_restore`.
///
/// The dump is whole only when it was read to its end without an error: an error of the last part comes last.
pub struct Opened<'a, V: Vault> {
    /// What it holds beside the dump.
    pub facts: Facts,
    stream: StreamReader<BufReader<PartReader<'a, V>>>,
}

impl<V: Vault> std::fmt::Debug for Opened<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened").finish_non_exhaustive()
    }
}

/// A failed read may be one of this crate's own: [`BackupError::from_stream`] gives it back.
impl<V: Vault> Read for Opened<'_, V> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(out)
    }
}

/// Opens the backup `manifest` describes (from [`fetch_manifest`](crate::fetch_manifest)). It and the reads of what it
/// returns block: use them in `spawn_blocking`.
///
/// # Errors
/// [`BackupError::BadPart`], [`BackupError::Decrypt`], [`BackupError::BadContents`] or the store's.
pub fn open<'a, V: Vault>(
    vault: &'a V,
    runtime: Handle,
    kit: &Kit,
    manifest: &'a Manifest,
) -> Result<Opened<'a, V>, BackupError> {
    let parts = PartReader {
        vault,
        place: Place {
            installation_id: manifest.installation_id,
            backup_id: manifest.backup_id,
        },
        runtime,
        parts: &manifest.parts,
        next: 0,
        current: Vec::new(),
        read: 0,
    };
    let identity = kit.identity()?;
    let identity: &dyn age::Identity = &identity;
    let mut stream = age::Decryptor::new_buffered(BufReader::new(parts))
        .and_then(|decryptor| decryptor.decrypt(std::iter::once(identity)))
        .map_err(|error| match error {
            age::DecryptError::Io(source) => failed(source),
            other => BackupError::Decrypt(other),
        })?;
    let mut magic = [0_u8; MAGIC.len()];
    stream.read_exact(&mut magic).map_err(failed)?;
    if magic != MAGIC {
        return Err(BackupError::BadContents {
            reason: "it is of another format",
        });
    }
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length).map_err(failed)?;
    let length = usize::try_from(u32::from_be_bytes(length))
        .ok()
        .filter(|length| *length <= MAX_FACTS)
        .ok_or(BackupError::BadContents {
            reason: "its facts are too long",
        })?;
    let mut facts = vec![0_u8; length];
    stream.read_exact(&mut facts).map_err(failed)?;
    let facts = serde_json::from_slice(&facts).map_err(|_| BackupError::BadContents {
        reason: "its facts are not JSON",
    })?;
    Ok(Opened { facts, stream })
}

fn failed(error: std::io::Error) -> BackupError {
    BackupError::from_stream("reading the backup", error)
}
