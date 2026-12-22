// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start check of the install's roots: a wrong key file must stop the start, not split the store.
//!
//! Each install-level root has one row, a wrap of a fixed label. A root that does not open its row is not the one
//! the organization keys were wrapped by. Roots of single organizations have no row: their failure is that
//! organization's error at its next read, never the install's.

use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};

use crate::aad;
use crate::error::{SecretError, root_cause};
use crate::keys::Secrets;

/// What a check row wraps. No secret: only that it opens, and to this, says anything.
const LABEL: [u8; 32] = *b"krishiv root key check, format 1";

impl<R: RootKey> Secrets<R> {
    /// Opens every stored check, then writes one for each of `roots` (the install-level refs configured now) that
    /// has none. Nothing is written when a stored one fails.
    ///
    /// # Errors
    /// [`SecretError::RootKeyMismatch`] when a root does not open its check (the start is refused),
    /// [`SecretError::RootKeyUnavailable`] when it did not answer, or the database.
    pub async fn check_roots(&self, roots: &[RootKeyRef]) -> Result<(), SecretError> {
        let mut tx = self.store.cross_organization().await?;
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT root_key_ref, wrapped FROM root_key_checks ORDER BY root_key_ref",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for (key_ref, wrapped) in &rows {
            self.open_check(key_ref, wrapped.clone()).await?;
        }
        for root in roots {
            if rows.iter().any(|(known, _)| known == root.as_str()) {
                continue;
            }
            self.write_check(root).await?;
        }
        Ok(())
    }

    async fn open_check(&self, key_ref: &str, wrapped: Vec<u8>) -> Result<(), SecretError> {
        let root = RootKeyRef::parse(key_ref).ok_or(SecretError::BadRow("root key ref"))?;
        let bound = aad::root_check(self.install, key_ref);
        let opened = self
            .root
            .unwrap(&root, &bound, &Wrapped::new(wrapped))
            .await
            .map_err(|e| check_error(key_ref, &e))?;
        if opened.expose() == &LABEL {
            Ok(())
        } else {
            Err(SecretError::RootKeyMismatch(key_ref.to_owned()))
        }
    }

    async fn write_check(&self, root: &RootKeyRef) -> Result<(), SecretError> {
        let key_ref = root.as_str();
        let bound = aad::root_check(self.install, key_ref);
        let wrapped = self
            .root
            .wrap(root, &bound, &Key32::from_bytes(LABEL))
            .await
            .map_err(|e| check_error(key_ref, &e))?;
        let mut tx = self.store.cross_organization().await?;
        let written = sqlx::query(
            "INSERT INTO root_key_checks (root_key_ref, wrapped) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(key_ref)
        .bind(wrapped.as_bytes())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let theirs: Option<Vec<u8>> = if written == 0 {
            sqlx::query_scalar("SELECT wrapped FROM root_key_checks WHERE root_key_ref = $1")
                .bind(key_ref)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };
        tx.commit().await?;
        // Another process started at the same time, perhaps with another file: its row has to open here too.
        match theirs {
            Some(wrapped) => self.open_check(key_ref, wrapped).await,
            None => Ok(()),
        }
    }
}

fn check_error(key_ref: &str, error: &RootKeyError) -> SecretError {
    tracing::error!(cause = %root_cause(error), "a root key failed its check");
    match error {
        RootKeyError::NotOpened { .. } => SecretError::RootKeyMismatch(key_ref.to_owned()),
        RootKeyError::Unavailable { .. } | RootKeyError::Refused { .. } => {
            SecretError::RootKeyUnavailable(key_ref.to_owned())
        }
    }
}
