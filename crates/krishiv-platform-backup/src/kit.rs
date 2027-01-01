// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The kit: what an admin keeps off the machine to read a backup and to put the installation back.

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::str::FromStr as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::keys::VerifyingKey;
use crate::{BackupError, Fingerprint};

const FILE: &str = "backup kit";
const FORMAT: u32 = 1;

/// Decrypts and checks backups, and holds the install authority's folder. It cannot sign a backup.
pub struct Kit {
    installation_id: Uuid,
    made_at: Timestamp,
    identity: Zeroizing<String>,
    verifying: VerifyingKey,
    fingerprint: Fingerprint,
    authority: BTreeMap<String, Zeroizing<Vec<u8>>>,
    authority_fingerprint: String,
}

impl std::fmt::Debug for Kit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kit")
            .field("installation_id", &self.installation_id)
            .field("made_at", &self.made_at)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct KitFile {
    format: u32,
    installation_id: Uuid,
    made_at: Timestamp,
    identity: String,
    verifying_key: String,
    authority: BTreeMap<String, String>,
    authority_fingerprint: String,
    /// The root key of the secrets, once there is one to put here. A kit that has it is not for this version.
    root_key: Option<serde::de::IgnoredAny>,
}

#[derive(Serialize)]
struct KitFileRef<'a> {
    format: u32,
    installation_id: Uuid,
    made_at: Timestamp,
    identity: &'a str,
    verifying_key: String,
    authority: BTreeMap<&'a str, &'a str>,
    authority_fingerprint: &'a str,
    root_key: Option<()>,
}

impl Kit {
    pub(crate) fn new(
        installation_id: Uuid,
        made_at: Timestamp,
        identity: Zeroizing<String>,
        verifying: VerifyingKey,
        authority: impl IntoIterator<Item = (String, Vec<u8>)>,
        authority_fingerprint: String,
    ) -> Result<Self, BackupError> {
        let key =
            age::pq::Identity::from_str(&identity).map_err(|_| unusable("bad decryption key"))?;
        let fingerprint = Fingerprint::of(&key.to_public(), &verifying);
        let authority: BTreeMap<_, _> = authority
            .into_iter()
            .map(|(name, bytes)| (name, Zeroizing::new(bytes)))
            .collect();
        // A restore writes these names into a folder.
        if !authority.keys().all(|name| is_file_name(name)) {
            return Err(unusable("a file name of the install authority is a path"));
        }
        Ok(Self {
            installation_id,
            made_at,
            identity,
            verifying,
            fingerprint,
            authority,
            authority_fingerprint,
        })
    }

    /// Reads a kit.
    ///
    /// # Errors
    /// [`BackupError::Io`] or [`BackupError::KeyFile`]; neither quotes the file.
    pub fn read(path: &Path) -> Result<Self, BackupError> {
        let text = Zeroizing::new(std::fs::read(path).map_err(|source| BackupError::Io {
            what: "reading the backup kit",
            source,
        })?);
        Self::parse(&text)
    }

    /// Reads the text of a kit.
    ///
    /// # Errors
    /// [`BackupError::KeyFile`], which does not quote the text.
    pub fn parse(text: &[u8]) -> Result<Self, BackupError> {
        let file: KitFile = serde_json::from_slice(text).map_err(|_| unusable("not its JSON"))?;
        let identity = Zeroizing::new(file.identity);
        let folder: Vec<(String, Zeroizing<String>)> = file
            .authority
            .into_iter()
            .map(|(name, text)| (name, Zeroizing::new(text)))
            .collect();
        if file.format != FORMAT || file.root_key.is_some() {
            return Err(unusable("made by a newer version"));
        }
        let verifying = VerifyingKey::from_text(&file.verifying_key)
            .ok_or_else(|| unusable("bad signature key"))?;
        let mut authority = Vec::with_capacity(folder.len());
        for (name, text) in folder {
            let bytes = STANDARD
                .decode(text.as_bytes())
                .map_err(|_| unusable("bad file of the install authority"))?;
            authority.push((name, bytes));
        }
        Self::new(
            file.installation_id,
            file.made_at,
            identity,
            verifying,
            authority,
            file.authority_fingerprint,
        )
    }

    /// The same keys with the install authority as it is now.
    ///
    /// # Errors
    /// [`BackupError::KeyFile`] when a file name of `authority` is a path.
    pub fn with_authority(
        self,
        made_at: Timestamp,
        authority: impl IntoIterator<Item = (String, Vec<u8>)>,
        authority_fingerprint: String,
    ) -> Result<Self, BackupError> {
        Self::new(
            self.installation_id,
            made_at,
            self.identity,
            self.verifying,
            authority,
            authority_fingerprint,
        )
    }

    /// The kit's text, for a file only its admin can read. It holds the private keys.
    ///
    /// # Errors
    /// [`BackupError::KeyFile`] when it cannot be written as JSON.
    pub fn to_text(&self) -> Result<Zeroizing<Vec<u8>>, BackupError> {
        let authority: BTreeMap<&str, Zeroizing<String>> = self
            .authority
            .iter()
            .map(|(name, bytes)| (name.as_str(), Zeroizing::new(STANDARD.encode(bytes))))
            .collect();
        let mut text = Zeroizing::new(
            serde_json::to_vec_pretty(&KitFileRef {
                format: FORMAT,
                installation_id: self.installation_id,
                made_at: self.made_at,
                identity: &self.identity,
                verifying_key: self.verifying.to_text(),
                authority: authority.iter().map(|(n, t)| (*n, t.as_str())).collect(),
                authority_fingerprint: &self.authority_fingerprint,
                root_key: None,
            })
            .map_err(|_| unusable("not written as JSON"))?,
        );
        text.push(b'\n');
        Ok(text)
    }

    /// The installation the kit is for.
    #[must_use]
    pub fn installation_id(&self) -> Uuid {
        self.installation_id
    }

    /// When it was made.
    #[must_use]
    pub fn made_at(&self) -> Timestamp {
        self.made_at
    }

    /// Names the kit's keys: the same as [`WorkerKeys::fingerprint`](crate::WorkerKeys::fingerprint) of its worker.
    #[must_use]
    pub fn fingerprint(&self) -> &Fingerprint {
        &self.fingerprint
    }

    /// The fingerprint of the install authority the kit holds.
    #[must_use]
    pub fn authority_fingerprint(&self) -> &str {
        &self.authority_fingerprint
    }

    /// The install authority's files: a plain file name and its bytes.
    pub fn authority(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.authority
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
    }

    pub(crate) fn verifying(&self) -> &VerifyingKey {
        &self.verifying
    }

    pub(crate) fn identity(&self) -> Result<age::pq::Identity, BackupError> {
        age::pq::Identity::from_str(&self.identity).map_err(|_| unusable("bad decryption key"))
    }
}

fn is_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(only)), None) if only == name
    )
}

fn unusable(reason: &'static str) -> BackupError {
    BackupError::KeyFile { file: FILE, reason }
}
