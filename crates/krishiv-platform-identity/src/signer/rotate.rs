// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How one key of the [`Signer`] follows another, on a schedule, without a token refused.
//!
//! **The steps.** A key that has signed for [`ROTATE_AFTER`] gets a `next` one, made [`PUBLISH_AHEAD`] before. The
//! next key signs nothing until every verifier has had [`PUBLISH_AHEAD`] to read it, counted from when the database
//! was seen to hold it ([`KeyRotation::mark_published`]), not from when it was made. Then it signs, and the one before
//! is `previous`: its private half is dropped at once, its public half stays for [`OVERLAP`], which is longer than any
//! token it signed lives. After that it is in no set, and the database has it `retired`.
//!
//! **Who does it.** Several `platformd` processes may share the authority directory. The file there is the one record
//! of where a rotation stands, and a [`KeyRotation`] holds the directory's lock. Its holder keeps it until the
//! database has the set the file names: else a process that read the file earlier could retire there a key that
//! another had just made. While the database is slow, other work that needs the directory's lock, such as a renewal of
//! the install's certificate, can give up after [`LOCK_WAIT`]; it tries again at its next pass.
//!
//! **The clock.** A step is taken by this host's clock. One that goes back loses no key: a time in the future is
//! counted again from now. One that jumps ahead can end the wait of a next key early, and then a verifier that has not
//! seen the key reads the set again, as for any unknown `kid`.
//!
//! **A stolen key** is not rotated away: that would leave it good for [`OVERLAP`]. Its file is removed, and the key the
//! next start makes has no previous one.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{
    HeldKey, NextKey, PreviousKey, SIGNER_FILE, Signer, TEMP_PREFIX, WORKSPACE_TOKEN_LIFE,
    write_temp,
};
use crate::authority::{
    AuthorityError, DirLock, LOCK_WAIT, remove_stale_temps, sync_dir_and_parent,
};
use crate::verifier::SKEW;

/// How long a key signs.
pub const ROTATE_AFTER: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// How long the next key is published before it signs. A verifier reads the set again every few minutes.
pub const PUBLISH_AHEAD: Duration = Duration::from_secs(60 * 60);
/// How long a key that signs no more is still accepted: past the life of a statement assertion, the longest-lived
/// thing the key signs (C-6: an old key stays in the set at least a day after it last signed).
pub const OVERLAP: Duration = Duration::from_secs(25 * 60 * 60);
/// How often a process looks whether a step is due, so also how long one may go on signing with the key before.
pub const PASS_EVERY: Duration = Duration::from_secs(5 * 60);

// The last token under the old key: minted a whole pass after the new key took over, good for the longest life, read by
// a clock that is behind.
const _: () = assert!(
    OVERLAP.as_secs() > PASS_EVERY.as_secs() + WORKSPACE_TOKEN_LIFE.as_secs() + SKEW.as_secs()
);
const _: () = assert!(
    OVERLAP.as_secs()
        > PASS_EVERY.as_secs() + super::statement::ASSERTION_LIFE.as_secs() + SKEW.as_secs()
);

/// One step [`KeyRotation::advance`] took, by the key's `kid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStep {
    /// The next key was made.
    Made(String),
    /// The next key signs now.
    Signs(String),
    /// The previous key is accepted no more.
    Ended(String),
}

/// The public half of a key, as `signing_keys` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// Its id.
    pub kid: String,
    /// SEC1 uncompressed.
    pub public_key: Vec<u8>,
    /// When it was made.
    pub not_before: SystemTime,
}

/// The set a [`Signer`] wants in the database: every other key of its issuer is to be retired there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySet {
    /// The key that signs.
    pub current: PublicKey,
    /// The key that signs after it, once one is made.
    pub next: Option<PublicKey>,
    /// The ids of the keys that sign no more and are still accepted.
    pub previous: Vec<String>,
}

impl KeySet {
    /// Whether the key `kid` is in the set.
    #[must_use]
    pub fn has(&self, kid: &str) -> bool {
        self.current.kid == kid
            || self.next.as_ref().is_some_and(|next| next.kid == kid)
            || self.previous.iter().any(|old| old == kid)
    }
}

impl HeldKey {
    fn public(&self) -> PublicKey {
        PublicKey {
            kid: self.kid.clone(),
            public_key: self.public_key(),
            not_before: self.not_before,
        }
    }
}

impl Signer {
    /// The set this signer wants in the database.
    #[must_use]
    pub fn key_set(&self) -> KeySet {
        KeySet {
            current: self.current.public(),
            next: self.next.as_ref().map(|next| next.held.public()),
            previous: self.previous.iter().map(|old| old.kid.clone()).collect(),
        }
    }

    /// The next key's id, while the database is not known to hold it.
    #[must_use]
    pub fn unpublished(&self) -> Option<&str> {
        self.next
            .as_ref()
            .filter(|next| next.published_at.is_none())
            .map(|next| next.held.kid.as_str())
    }

    /// Takes every step that is due at `now`; whether anything changed is the second answer, since a time put right is
    /// no step.
    fn advance(&mut self, now: SystemTime) -> Result<(Vec<KeyStep>, bool), AuthorityError> {
        let mut steps = Vec::new();
        let mut changed = false;
        let latest = now + OVERLAP;
        self.previous.retain_mut(|old| {
            if old.until > latest {
                old.until = latest;
                changed = true;
            }
            let stays = old.until > now;
            if !stays {
                steps.push(KeyStep::Ended(old.kid.clone()));
            }
            stays
        });
        if let Some(next) = &mut self.next
            && next.published_at.is_some_and(|at| at > now)
        {
            next.published_at = None;
            changed = true;
        }
        let waited = |next: &mut NextKey| {
            next.published_at
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|waited| waited >= PUBLISH_AHEAD)
        };
        if let Some(next) = self.next.take_if(waited) {
            steps.push(KeyStep::Signs(next.held.kid.clone()));
            let old = std::mem::replace(&mut self.current, next.held);
            self.previous.push(PreviousKey {
                public_key: old.public_key(),
                kid: old.kid,
                until: latest,
            });
        }
        let due = now
            .duration_since(self.current.not_before)
            .is_ok_and(|age| age >= ROTATE_AFTER - PUBLISH_AHEAD);
        if due && self.next.is_none() {
            let held = HeldKey::new(now)?;
            steps.push(KeyStep::Made(held.kid.clone()));
            self.next = Some(NextKey {
                held,
                published_at: None,
            });
        }
        changed |= !steps.is_empty();
        Ok((steps, changed))
    }
}

/// The right to change the signer's file, held until dropped (see the module doc).
#[derive(Debug)]
pub struct KeyRotation {
    dir: PathBuf,
    _lock: DirLock,
}

impl KeyRotation {
    /// Takes the lock of `dir`, the authority directory, waiting a short while for another holder. Blocks.
    ///
    /// # Errors
    /// [`AuthorityError::Io`] when the lock cannot be made or another process holds it all that time.
    pub fn take(dir: &Path) -> Result<Self, AuthorityError> {
        Ok(Self {
            dir: dir.to_path_buf(),
            _lock: DirLock::take(dir, LOCK_WAIT)?,
        })
    }

    /// Takes every step that is due at `now` and returns the signer the file then holds. With nothing due the file is
    /// not written.
    ///
    /// # Errors
    /// As [`Signer::load_or_create`], but a missing file is an error too: it may have been taken away because its key
    /// was stolen, and only a start makes another.
    pub fn advance(&self, now: SystemTime) -> Result<(Signer, Vec<KeyStep>), AuthorityError> {
        let mut signer = self.load()?;
        let (steps, changed) = signer.advance(now)?;
        if changed {
            self.replace(&signer, now)?;
        }
        Ok((signer, steps))
    }

    /// Records that at `now` the database holds the next key `kid`, so its wait begins, and returns the signer the
    /// file then holds. Another `kid`, or one already recorded, changes nothing.
    ///
    /// # Errors
    /// As [`Self::advance`].
    pub fn mark_published(&self, kid: &str, now: SystemTime) -> Result<Signer, AuthorityError> {
        let mut signer = self.load()?;
        if signer.unpublished() == Some(kid)
            && let Some(next) = &mut signer.next
        {
            next.published_at = Some(now);
            self.replace(&signer, now)?;
        }
        Ok(signer)
    }

    fn load(&self) -> Result<Signer, AuthorityError> {
        Signer::load(&self.dir.join(SIGNER_FILE))
    }

    /// Puts `signer` over the file, whole or not at all.
    fn replace(&self, signer: &Signer, now: SystemTime) -> Result<(), AuthorityError> {
        remove_stale_temps(&self.dir, TEMP_PREFIX, now);
        let temp = write_temp(&self.dir, &signer.to_file()?)?;
        let file = self.dir.join(SIGNER_FILE);
        if let Err(source) = fs::rename(&temp, &file) {
            let _removed = fs::remove_file(&temp);
            return Err(AuthorityError::Io { path: file, source });
        }
        sync_dir_and_parent(&self.dir)
    }
}
