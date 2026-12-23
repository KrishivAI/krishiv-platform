// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The two key pairs: `age`'s hybrid of ML-KEM-768 and X25519 to encrypt, Ed25519 to sign.

use std::path::Path;
use std::str::FromStr as _;

use age::secrecy::ExposeSecret as _;
use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{BackupError, Kit};

const FILE: &str = "backup key file";
const FORMAT: u32 = 1;
/// An Ed25519 public key's length.
const PUBLIC_KEY_BYTES: usize = 32;

/// Names a set of backup keys: the SHA-256 of both public halves, in hexadecimal. Not a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fingerprint(String);

impl Fingerprint {
    pub(crate) fn of(recipient: &age::pq::Recipient, verifying: &VerifyingKey) -> Self {
        let mut sum = Sha256::new();
        sum.update(recipient.to_string().as_bytes());
        sum.update(b"\n");
        sum.update(verifying.0);
        Self(hex(&sum.finalize()))
    }

    /// Its text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The public half of the signing pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifyingKey([u8; PUBLIC_KEY_BYTES]);

impl VerifyingKey {
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        STANDARD.decode(text).ok()?.try_into().ok().map(Self)
    }

    pub(crate) fn to_text(&self) -> String {
        STANDARD.encode(self.0)
    }

    pub(crate) fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        UnparsedPublicKey::new(&ED25519, &self.0)
            .verify(message, signature)
            .is_ok()
    }
}

/// What the worker holds: it encrypts and signs, and can read no backup.
pub struct WorkerKeys {
    recipient: age::pq::Recipient,
    signing: Ed25519KeyPair,
    verifying: VerifyingKey,
}

impl std::fmt::Debug for WorkerKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerKeys")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct KeyFile {
    format: u32,
    recipient: String,
    signing_key: String,
}

#[derive(Serialize)]
struct KeyFileRef<'a> {
    format: u32,
    recipient: &'a str,
    signing_key: &'a str,
}

impl WorkerKeys {
    fn new(recipient: age::pq::Recipient, pkcs8: &[u8]) -> Result<Self, BackupError> {
        let signing = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| unusable("bad signing key"))?;
        let verifying = signing
            .public_key()
            .as_ref()
            .try_into()
            .map(VerifyingKey)
            .map_err(|_| unusable("bad signing key"))?;
        Ok(Self {
            recipient,
            signing,
            verifying,
        })
    }

    /// Reads the worker's key file.
    ///
    /// # Errors
    /// [`BackupError::Io`] or [`BackupError::KeyFile`]; neither quotes the file.
    pub fn read(path: &Path) -> Result<Self, BackupError> {
        let text = Zeroizing::new(std::fs::read(path).map_err(|source| BackupError::Io {
            what: "reading the backup key file",
            source,
        })?);
        Self::parse(&text)
    }

    /// Reads the text of the worker's key file.
    ///
    /// # Errors
    /// [`BackupError::KeyFile`], which does not quote the text.
    pub fn parse(text: &[u8]) -> Result<Self, BackupError> {
        let file: KeyFile = serde_json::from_slice(text).map_err(|_| unusable("not its JSON"))?;
        let signing_key = Zeroizing::new(file.signing_key);
        if file.format != FORMAT {
            return Err(unusable("unknown format"));
        }
        let recipient = age::pq::Recipient::from_str(&file.recipient)
            .map_err(|_| unusable("bad encryption key"))?;
        let pkcs8 = Zeroizing::new(
            STANDARD
                .decode(signing_key.as_bytes())
                .map_err(|_| unusable("bad signing key"))?,
        );
        Self::new(recipient, &pkcs8)
    }

    /// Names these keys.
    #[must_use]
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.recipient, &self.verifying)
    }

    pub(crate) fn recipient(&self) -> &age::pq::Recipient {
        &self.recipient
    }

    pub(crate) fn verifying(&self) -> &VerifyingKey {
        &self.verifying
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.signing.sign(message).as_ref().to_vec()
    }
}

/// Makes both pairs: the text of the worker's key file, one line without its end, and the [`Kit`]. The private
/// encryption key is only in the kit, which the caller hands to the admin once ([`Kit::to_text`]) and drops.
///
/// `authority` is the install authority's folder (file name and contents), `authority_fingerprint` the fingerprint the
/// database has for it.
///
/// # Errors
/// [`BackupError::KeyFile`] when a file name of `authority` is a path, or there are no random bytes.
pub fn new_keys(
    installation_id: Uuid,
    made_at: Timestamp,
    authority: impl IntoIterator<Item = (String, Vec<u8>)>,
    authority_fingerprint: String,
) -> Result<(Zeroizing<Vec<u8>>, Kit), BackupError> {
    let identity = age::pq::Identity::generate();
    let recipient = identity.to_public();
    let signing = Ed25519KeyPair::generate().map_err(|_| unusable("no random bytes"))?;
    let pkcs8 = signing
        .to_pkcs8()
        .map_err(|_| unusable("bad signing key"))?;
    let keys = WorkerKeys::new(recipient, pkcs8.as_ref())?;
    let kit = Kit::new(
        installation_id,
        made_at,
        Zeroizing::new(identity.to_string().expose_secret().to_owned()),
        keys.verifying.clone(),
        authority,
        authority_fingerprint,
    )?;
    let signing_key = Zeroizing::new(STANDARD.encode(pkcs8.as_ref()));
    let text = Zeroizing::new(
        serde_json::to_vec(&KeyFileRef {
            format: FORMAT,
            recipient: &keys.recipient.to_string(),
            signing_key: &signing_key,
        })
        .map_err(|_| unusable("not written as JSON"))?,
    );
    Ok((text, kit))
}

fn unusable(reason: &'static str) -> BackupError {
    BackupError::KeyFile { file: FILE, reason }
}
