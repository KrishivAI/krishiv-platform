// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Encrypting a backup into its parts, with at most one part in memory.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use age::stream::StreamWriter;
use krishiv_platform_ext::storage::StorageError;
use sha2::{Digest as _, Sha256};
use tokio::runtime::Handle;

use crate::keys::hex;
use crate::vault::put_sure;
use crate::{BackupError, Part, Place, Vault, WorkerKeys};

/// The size of every part but the last.
pub const PART_BYTES: usize = 64 * 1024 * 1024;
/// A part's number has five digits in its name.
const MAX_PARTS: usize = 99_999;
/// The encrypted stream starts with this line, then the length of the [`Facts`] and the facts, then the dump.
pub(crate) const MAGIC: &[u8] = b"KRISHIV-BACKUP-1\n";
/// The most bytes of facts written or read.
pub(crate) const MAX_FACTS: usize = 16 * 1024 * 1024;

/// Rows per table at the moment of the dump, by `schema.table`.
pub type RowCounts = BTreeMap<String, u64>;

/// What a backup holds beside the dump. Inside the encrypted stream: it tells an installation's size and hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Facts {
    /// Rows per table at the moment of the dump.
    pub rows: RowCounts,
    /// The text of the host's settings file, when it has one. It names credentials files and holds none.
    pub settings_file: Option<String>,
}

/// Collects a part, stores it when full, starts the next.
struct PartWriter<'a, V> {
    vault: &'a V,
    place: Place,
    runtime: Handle,
    part_bytes: usize,
    buffer: Vec<u8>,
    parts: Vec<Part>,
}

impl<V: Vault> PartWriter<'_, V> {
    fn store(&mut self) -> Result<(), BackupError> {
        let number = self.parts.len() + 1;
        if number > MAX_PARTS {
            return Err(BackupError::TooManyParts { max: MAX_PARTS });
        }
        let key = self.place.part(number)?;
        let body = std::mem::take(&mut self.buffer);
        let part = Part {
            size: u64::try_from(body.len()).unwrap_or(u64::MAX),
            sha256: hex(&Sha256::digest(&body)),
        };
        self.runtime.block_on(put_sure(self.vault, &key, body))?;
        self.parts.push(part);
        Ok(())
    }
}

impl<V: Vault> Write for PartWriter<'_, V> {
    /// Takes all of `data`, over as many parts as it needs: `age` writes its header with single calls and takes a
    /// short write for a full disk.
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut rest = data;
        while !rest.is_empty() {
            if self.buffer.len() >= self.part_bytes {
                self.store().map_err(std::io::Error::other)?;
            }
            let room = self.part_bytes - self.buffer.len();
            let (taken, left) = rest.split_at_checked(room).unwrap_or((rest, &[]));
            self.buffer.extend_from_slice(taken);
            rest = left;
        }
        Ok(data.len())
    }

    /// A part is stored when it is full or last, not on a flush.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Encrypts one backup into the store. Its calls block: use it in `spawn_blocking`.
///
/// Dropped without [`Sealer::finish`], it leaves parts and no backup; the caller removes them
/// ([`remove`](crate::remove)) or a later sweep does ([`abandoned`](crate::abandoned)).
pub struct Sealer<'a, V: Vault> {
    stream: StreamWriter<PartWriter<'a, V>>,
}

impl<V: Vault> std::fmt::Debug for Sealer<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealer").finish_non_exhaustive()
    }
}

impl<'a, V: Vault> Sealer<'a, V> {
    /// Starts the backup at `place` with its facts. `part_bytes` is [`PART_BYTES`] outside tests.
    ///
    /// # Errors
    /// [`BackupError::Encrypt`], [`BackupError::BadContents`] for facts that are too long, or the store's.
    pub fn new(
        vault: &'a V,
        place: Place,
        runtime: Handle,
        keys: &WorkerKeys,
        facts: &Facts,
        part_bytes: usize,
    ) -> Result<Self, BackupError> {
        let facts = serde_json::to_vec(facts).map_err(|_| BackupError::BadContents {
            reason: "its facts are not written as JSON",
        })?;
        let length = u32::try_from(facts.len())
            .ok()
            .filter(|_| facts.len() <= MAX_FACTS)
            .ok_or(BackupError::BadContents {
                reason: "its facts are too long",
            })?;
        let recipient: &dyn age::Recipient = keys.recipient();
        let writer = PartWriter {
            vault,
            place,
            runtime,
            part_bytes: part_bytes.max(1),
            buffer: Vec::new(),
            parts: Vec::new(),
        };
        let mut stream = age::Encryptor::with_recipients(std::iter::once(recipient))
            .map_err(BackupError::Encrypt)?
            .wrap_output(writer)
            .map_err(failed)?;
        for bytes in [MAGIC, &length.to_be_bytes(), &facts] {
            stream.write_all(bytes).map_err(failed)?;
        }
        Ok(Self { stream })
    }

    /// Copies the dump to its end and returns its length. The caller then checks that the program that wrote it
    /// ended well, and only then calls [`Sealer::finish`].
    ///
    /// # Errors
    /// [`BackupError::Io`] when the dump cannot be read; the store's.
    pub fn copy(&mut self, dump: &mut impl Read) -> Result<u64, BackupError> {
        std::io::copy(dump, &mut self.stream).map_err(failed)
    }

    /// Ends the encrypted stream and stores the last part.
    ///
    /// # Errors
    /// The store's.
    pub fn finish(self) -> Result<Vec<Part>, BackupError> {
        let mut writer = self.stream.finish().map_err(failed)?;
        if !writer.buffer.is_empty() {
            writer.store()?;
        }
        Ok(writer.parts)
    }
}

fn failed(error: std::io::Error) -> BackupError {
    BackupError::from_stream("writing the backup", error)
}

/// Reads every part back from the store and compares it with what was sent, before the manifest is written.
///
/// # Errors
/// [`BackupError::BadPart`] or the store's.
pub async fn read_back<V: Vault>(
    vault: &V,
    place: Place,
    parts: &[Part],
) -> Result<(), BackupError> {
    for (index, part) in parts.iter().enumerate() {
        let number = index + 1;
        match vault.sha256(&place.part(number)?, part.size).await {
            Ok(sum) if hex(&sum) == part.sha256 => {}
            Ok(_) | Err(StorageError::NotFound { .. } | StorageError::TooLargeToRead { .. }) => {
                return Err(BackupError::BadPart { number });
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
