// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's sandbox control key: what the sandbox manager derives the control credential of every sandbox from.
//!
//! 32 random bytes in [`SANDBOX_KEY_FILE`] beside the install authority's keys, used for nothing else, made and read
//! as the signer's file is (`signer.rs`): owner-only, put in place without replacing, and a file that is open to
//! others, another version or not a key stops the start. Like the other install keys it is not wrapped until the
//! install's root key exists; it then gets a label of its own.
//!
//! **Its id** is a random uuid in the file, kept in the row of each sandbox made under it: a manager with another key
//! sees that it cannot control the sandbox, and asks its backend about it instead. Every replica needs the same file,
//! as it needs the same authority directory; a replica with an empty directory would make a key of its own.

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::authority::{
    AuthorityError, owner_only, remove_stale_temps, rename_noreplace, write_new_key,
};

/// The key's file in the authority directory.
pub const SANDBOX_KEY_FILE: &str = "sandbox-control-key.json";
/// The version of [`SANDBOX_KEY_FILE`] this binary writes and reads.
pub const SANDBOX_KEY_VERSION: u32 = 1;

const TEMP_PREFIX: &str = ".sandbox-control-key.json.";

#[derive(Serialize, Deserialize)]
struct KeyFile<K> {
    version: u32,
    id: Uuid,
    /// The 32 bytes, base64url.
    key: K,
}

/// The sandbox control key and its id (see the module doc). The key is never in `Debug`.
pub struct SandboxControlKey {
    id: Uuid,
    key: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for SandboxControlKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxControlKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl SandboxControlKey {
    /// The key in `dir` (the authority directory, which must be there and owner-only), made when there is none;
    /// `true` with a key this call made.
    ///
    /// # Errors
    /// [`AuthorityError`] when the file cannot be made or read, is open to others, is another version, or is not a
    /// key's. Never replaces a file that is there.
    pub fn load_or_create(dir: &Path, now: SystemTime) -> Result<(Self, bool), AuthorityError> {
        let meta = fs::metadata(dir).map_err(|source| AuthorityError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        owner_only(dir, &meta)?;
        let file = dir.join(SANDBOX_KEY_FILE);
        match Self::load(&file) {
            Err(AuthorityError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
            other => return other.map(|k| (k, false)),
        }
        remove_stale_temps(dir, TEMP_PREFIX, now);
        let build = |e: &dyn std::fmt::Display| AuthorityError::Build(e.to_string());
        let mut key = Zeroizing::new([0_u8; 32]);
        getrandom::fill(key.as_mut()).map_err(|e| build(&e))?;
        let made = Self {
            id: Uuid::new_v4(),
            key,
        };
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(made.key.as_ref()));
        let text = serde_json::to_vec_pretty(&KeyFile {
            version: SANDBOX_KEY_VERSION,
            id: made.id,
            key: encoded.as_str(),
        });
        let text = Zeroizing::new(text.map_err(|e| build(&e))?);
        if write_new_key(dir, SANDBOX_KEY_FILE, TEMP_PREFIX, &text, &rename_noreplace)? {
            return Ok((made, true));
        }
        // Another start made it first: theirs is the key.
        Self::load(&file).map(|k| (k, false))
    }

    fn load(file: &Path) -> Result<Self, AuthorityError> {
        let corrupt = |reason: &str| AuthorityError::Corrupt {
            path: file.to_path_buf(),
            reason: reason.to_owned(),
        };
        let io_err = |source| AuthorityError::Io {
            path: file.to_path_buf(),
            source,
        };
        owner_only(file, &fs::metadata(file).map_err(io_err)?)?;
        let text = Zeroizing::new(fs::read(file).map_err(io_err)?);
        let read: KeyFile<String> =
            serde_json::from_slice(&text).map_err(|_| corrupt("not a sandbox key file"))?;
        let encoded = Zeroizing::new(read.key);
        if read.version != SANDBOX_KEY_VERSION {
            return Err(corrupt(&format!(
                "version {} (this binary reads {SANDBOX_KEY_VERSION})",
                read.version
            )));
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map(Zeroizing::new);
        let bytes = bytes.map_err(|_| corrupt("sandbox key"))?;
        let mut key = Zeroizing::new([0_u8; 32]);
        if bytes.len() != key.len() {
            return Err(corrupt("sandbox key"));
        }
        key.copy_from_slice(&bytes);
        Ok(Self { id: read.id, key })
    }

    /// The key's id, kept with each sandbox made under it.
    #[must_use]
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The key itself.
    #[must_use]
    pub fn key(&self) -> &Zeroizing<[u8; 32]> {
        &self.key
    }
}
