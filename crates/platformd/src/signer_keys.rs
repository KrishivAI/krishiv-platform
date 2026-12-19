// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` signer's keys in this process: the compute loop makes or reads the signer, then asks every
//! [`PASS_EVERY`] whether a step of its rotation ([`krishiv_platform_identity::signer::rotate`]) is due.
//!
//! One [`SignerKeys::pass`] holds the lock of the authority directory from its read of the signer's file until the
//! database has the same set, so of two processes the later reader is also the later writer and neither retires a key
//! the other has just made. Token routes and members get the signer once the key it signs with is in the database,
//! which verifiers read.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::rotate::{
    KeyRotation, KeySet, KeyStep, PASS_EVERY, PublicKey,
};
use krishiv_platform_identity::signer::{PLATFORM_ISSUER, Signer};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_store::{Store, StoreError};

use crate::log_text::log_error;
use crate::serve::{ServeError, log};

/// Whether a pass may make the signer's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    /// A start makes a key when there is none.
    Make,
    /// A running process does not: the file may have been taken away because its key was stolen.
    Refuse,
}

/// The signer of one authority directory, and what this process knows the database to hold of it.
pub(crate) struct SignerKeys<'a> {
    store: &'a Store,
    dir: PathBuf,
    slot: &'a SignerSlot,
    verifier: Option<&'a PlatformKeys>,
    stored: Option<KeySet>,
}

/// Runs `work` off the runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AuthorityError> + Send + 'static,
) -> Result<T, ServeError> {
    let done = tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| ServeError::Serve(std::io::Error::other(e)))?;
    Ok(done?)
}

impl<'a> SignerKeys<'a> {
    /// The keys in `dir`. The signer goes to `slot`; `verifier` is asked to load the set again after a change.
    pub(crate) fn new(
        store: &'a Store,
        dir: PathBuf,
        slot: &'a SignerSlot,
        verifier: Option<&'a PlatformKeys>,
    ) -> Self {
        Self {
            store,
            dir,
            slot,
            verifier,
            stored: None,
        }
    }

    /// Takes every step due at `now` and brings the file, the database and the slot to the same set. A pass that
    /// failed part way is finished by the next one.
    pub(crate) async fn pass(
        &mut self,
        now: SystemTime,
        missing: Missing,
    ) -> Result<(), ServeError> {
        let started = Instant::now();
        let dir = self.dir.clone();
        let (rotation, made, signer, steps) = blocking(move || {
            let rotation = KeyRotation::take(&dir)?;
            let made = missing == Missing::Make && Signer::load_or_create(&dir, now)?.1;
            let (signer, steps) = rotation.advance(now)?;
            Ok((rotation, made, signer, steps))
        })
        .await?;
        if made {
            log("platform_signer", &format!("made key {}", signer.kid()));
        }
        for step in &steps {
            log(
                "platform_signer",
                &match step {
                    KeyStep::Made(kid) => format!("made key {kid}, to sign after the current one"),
                    KeyStep::Signs(kid) => format!("key {kid} signs from now on"),
                    KeyStep::Ended(kid) => format!("key {kid} is accepted no more"),
                },
            );
        }
        let set = signer.key_set();
        // The database already has the key that now signs, so the last token of the one before is minted now, however
        // long the database takes.
        if self
            .stored
            .as_ref()
            .is_some_and(|had| had.has(signer.kid()))
        {
            self.slot.put(Arc::new(signer.clone()));
        }
        if self.stored.as_ref() != Some(&set) {
            for kid in put(self.store, &set).await.map_err(ServeError::Store)? {
                log(
                    "platform_signer",
                    &format!(
                        "retired key {kid}: this install signs with {}",
                        signer.kid()
                    ),
                );
            }
            self.stored = Some(set);
            if let Some(verifier) = self.verifier {
                verifier.reload_soon();
            }
        }
        let signer = match signer.unpublished().map(str::to_owned) {
            Some(kid) => {
                // The wait counts from now, when the database is seen to hold the key, not from the start of the pass.
                let seen = now + started.elapsed();
                blocking(move || rotation.mark_published(&kid, seen)).await?
            }
            None => signer,
        };
        self.slot.put(Arc::new(signer));
        Ok(())
    }

    /// A pass every [`PASS_EVERY`]. Never returns: the caller drops it with its loop. A failed pass is logged.
    pub(crate) async fn run(mut self) {
        loop {
            tokio::time::sleep(PASS_EVERY).await;
            if let Err(e) = self.pass(SystemTime::now(), Missing::Refuse).await {
                log_error("platform_signer_failed", None, &e);
            }
        }
    }
}

/// Seconds since the epoch, as `to_timestamp` takes them.
fn seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Makes `set` the `platform` issuer's keys in the database, in one statement, and returns the keys this retired. A
/// repeat changes nothing.
async fn put(store: &Store, set: &KeySet) -> Result<Vec<String>, StoreError> {
    let next = set.next.as_ref();
    let mut tx = store.cross_organization().await?;
    let retired: Vec<String> = sqlx::query_scalar(
        "SELECT signing_keys_put_set($1, $2, $3, to_timestamp($4::double precision), \
         $5, $6, to_timestamp($7::double precision), $8)",
    )
    .bind(PLATFORM_ISSUER)
    .bind(&set.current.kid)
    .bind(&set.current.public_key)
    .bind(seconds(set.current.not_before))
    .bind(next.map(|key: &PublicKey| &key.kid))
    .bind(next.map(|key| &key.public_key))
    .bind(next.map(|key| seconds(key.not_before)))
    .bind(&set.previous)
    .fetch_all(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(retired)
}
